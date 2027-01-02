use crate::trie::{FastMap as HashMap, FastSet as HashSet};

use super::normalize_identifiers::{normalize_identifier, normalize_identifiers};
use super::qualify_columns::QualifiedScopes;
use super::scope::{Dict, ScopeId, ScopeType, Scopes, Source, expr_error, traverse_scope};
use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::errors::{ErrorLevel, SqlglotError};
use crate::helper::name_sequence;
use crate::parser::ParserOptions;

type Res<T> = Result<T, SqlglotError>;

/// A callback which gets each qualified table.
pub type OnQualify = dyn FnMut(&mut Ast, NodeId);

/// The arguments of `qualify_tables` beside the tree and the dialect.
#[derive(Default)]
pub struct Options<'a> {
    /// The database of tables which name none.
    pub db: Option<&'a str>,
    /// The catalog of tables which have a database.
    pub catalog: Option<&'a str>,
    /// Alias every source `_0`, `_1` and so on.
    pub canonicalize_table_aliases: bool,
    /// Called with each table after it is qualified.
    pub on_qualify: Option<&'a mut OnQualify>,
}

/// A column name of a table alias: new, or an identifier or definition to copy.
#[derive(Clone)]
enum Column {
    Name(String),
    Node(NodeId),
}

struct Aliases<'d, F> {
    dialect: &'d Dialect,
    canonicalize: bool,
    next: F,
    canonical: HashMap<String, String>,
}

impl<F: FnMut() -> String> Aliases<'_, F> {
    /// Gives `expression` an alias unless it has one. Returns the new name.
    // py: optimizer/qualify_tables.py::qualify_tables._set_alias
    fn set(
        &mut self,
        ast: &mut Ast,
        expression: NodeId,
        target: Option<&str>,
        normalize: bool,
        columns: &[Column],
    ) -> Res<Option<String>> {
        let existing = ast.child(expression, "alias");
        let alias = existing.unwrap_or_else(|| make!(ast, Kind::TableAlias));
        let target = target.filter(|target| !target.is_empty());
        let name = ast.name(alias).to_owned();
        let new_name = if self.canonicalize {
            let new_name = (self.next)();
            let old = if name.is_empty() {
                target.unwrap_or("").to_owned()
            } else {
                name
            };
            self.canonical.insert(old, new_name.clone());
            new_name
        } else if name.is_empty() {
            let new_name = match target {
                Some(target) => target.to_owned(),
                None => (self.next)(),
            };
            match normalize && target.is_some() {
                true => normalized_name(ast, &new_name, self.dialect)?,
                false => new_name,
            }
        } else {
            return Ok(None);
        };

        let identifier = ast.identifier(&new_name, None);
        ast.set(alias, "this", identifier);
        if !columns.is_empty() {
            let columns: Vec<NodeId> = columns
                .iter()
                .map(|column| match column {
                    Column::Name(name) => ast.identifier(name, None),
                    Column::Node(node) => ast.copy(*node),
                })
                .collect();
            ast.set(alias, "columns", Value::from(columns));
        }
        ast.set(expression, "alias", alias);
        Ok(Some(new_name))
    }
}

/// DuckDB's `FROM a JOIN b SELECT` parses with the joins on the table, and a ClickHouse setting's
/// name parses as a column; one walk finds both so ordinary queries scan the tree once.
fn prepare_tree(ast: &mut Ast, expression: NodeId) {
    let has_joins = ast.may_hold(Kind::Join);
    let mut from_first = Vec::new();
    let mut settings = Vec::new();
    for node in ast.walk(expression, true) {
        match ast[node].kind {
            Kind::Select if has_joins => {
                if ast
                    .child(node, "from_")
                    .and_then(|from| ast.child(from, "this"))
                    .is_some_and(|table| {
                        ast.is(table, Kind::Table) && ast.get(table, "joins").truthy()
                    })
                {
                    from_first.push(node);
                }
            }
            Kind::Column
                if ast.text(node, "table").is_empty()
                    && ast[node].parent.is_some_and(|eq| {
                        ast.is(eq, Kind::EQ)
                            && ast[eq].arg_key.as_deref() == Some("settings")
                            && ast[node].arg_key.as_deref() == Some("this")
                    }) =>
            {
                settings.push(node);
            }
            _ => {}
        }
    }
    for select in from_first {
        let Some(table) = ast
            .child(select, "from_")
            .and_then(|from| ast.child(from, "this"))
        else {
            continue;
        };
        let mut joins = ast.get(table, "joins").items().to_vec();
        joins.extend_from_slice(ast.get(select, "joins").items());
        ast.set(table, "joins", Value::None);
        ast.set(select, "joins", joins);
    }
    for column in settings {
        let name = ast.name(column).to_owned();
        let var = make!(ast, Kind::Var, this = name);
        ast.replace(column, var);
    }
}

fn is_plain_ascii_ident(name: &str) -> bool {
    let bytes = name.as_bytes();
    matches!(bytes.first(), Some(b'A'..=b'Z' | b'a'..=b'z' | b'_'))
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

// py: expressions/builders.py::parse_identifier
/// Parses `name` as an identifier, in `ast`.
fn parse_identifier(ast: &mut Ast, name: &str, dialect: &Dialect) -> Res<NodeId> {
    if is_plain_ascii_ident(name) {
        return Ok(ast.identifier(name, None));
    }
    let options = ParserOptions {
        error_level: ErrorLevel::Immediate,
        ..Default::default()
    };
    Ok(match dialect.parse_into(Kind::Identifier, name, options) {
        Ok((parsed, statements)) => match statements[..] {
            // A name like `$t` parses as a parameter: the identifier is the name itself.
            [Some(only)] if parsed.is(only, Kind::Identifier) => ast.copy_from(&parsed, only),
            _ => ast.identifier(name, None),
        },
        Err(_) => ast.identifier(name, None),
    })
}

/// The name as the dialect's identifier normalization folds it.
fn normalized_name(ast: &mut Ast, name: &str, dialect: &Dialect) -> Res<String> {
    let identifier = parse_identifier(ast, name, dialect)?;
    normalize_identifier(ast, identifier, dialect);
    Ok(ast.name(identifier).to_owned())
}

/// Rewrites `expression` so that tables are qualified and aliased.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::qualify_tables::{Options, qualify_tables};
///
/// let dialect = Dialect::get_or_raise("")?;
/// let (mut ast, root) = dialect.parse_one("SELECT 1 FROM tbl", Default::default())?;
/// let options = Options { db: Some("db"), ..Options::default() };
/// qualify_tables(&mut ast, root, &dialect, options)?;
/// let sql = dialect.generate(&mut ast, root, Default::default())?;
/// assert_eq!(sql, "SELECT 1 FROM db.tbl AS tbl");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/qualify_tables.py::qualify_tables
pub fn qualify_tables(
    ast: &mut Ast,
    expression: NodeId,
    dialect: &Dialect,
    options: Options<'_>,
) -> Res<NodeId> {
    Ok(qualify_tables_with_scopes(ast, expression, dialect, options)?.0)
}

pub(crate) fn qualify_tables_with_scopes(
    ast: &mut Ast,
    expression: NodeId,
    dialect: &Dialect,
    mut options: Options<'_>,
) -> Res<(NodeId, Option<QualifiedScopes>)> {
    let qualifier = |ast: &mut Ast, name: Option<&str>| -> Res<Option<NodeId>> {
        let Some(name) = name.filter(|name| !name.is_empty()) else {
            return Ok(None);
        };
        let identifier = parse_identifier(ast, name, dialect)?;
        ast[identifier].meta.insert("is_table".into(), true);
        normalize_identifiers(ast, identifier, dialect, false);
        Ok(Some(identifier))
    };
    let db = qualifier(ast, options.db)?;
    let catalog = qualifier(ast, options.catalog)?;
    let qualify = |ast: &mut Ast, table: NodeId| {
        if !ast
            .child(table, "this")
            .is_some_and(|this| ast.is(this, Kind::Identifier))
        {
            return;
        }
        if let Some(db) = db
            && !ast.get(table, "db").truthy()
        {
            let copy = ast.copy(db);
            ast.set(table, "db", copy);
        }
        if let Some(catalog) = catalog
            && !ast.get(table, "catalog").truthy()
            && ast.get(table, "db").truthy()
        {
            let copy = ast.copy(catalog);
            ast.set(table, "catalog", copy);
        }
    };

    let mut reusable = !options.canonicalize_table_aliases
        && options.on_qualify.is_none()
        && !((db.is_some() || catalog.is_some()) && !ast.is(expression, Kind::Query));
    if (db.is_some() || catalog.is_some()) && !ast.is(expression, Kind::Query) {
        let ctes: Vec<String> = match ast.child(expression, "with_") {
            Some(with) => ast
                .expressions(with)
                .iter()
                .filter_map(Value::as_node)
                .map(|cte| ast.alias_or_name(cte).to_owned())
                .collect(),
            None => Vec::new(),
        };
        let tables: Vec<NodeId> = ast
            .walk_pruned(expression, true, |node| ast.is(node, Kind::Query))
            .filter(|&node| ast.is(node, Kind::Table))
            .collect();
        for table in tables {
            if !ctes.iter().any(|cte| cte == ast.name(table)) {
                qualify(ast, table);
            }
        }
    }

    prepare_tree(ast, expression);

    // Expanding join constructs exposes new sources, so the scopes are rebuilt until done
    let (mut scopes, mut order) = traverse_scope(ast, expression)?;
    loop {
        let mut expanded = false;
        let mut moved = HashSet::default();
        for &scope in &order {
            for derived in scopes.collected(ast, scope).derived_tables.clone() {
                // Python copies the source, so it expands neither what an outer expansion has
                // dropped nor, before the scopes are rebuilt, what it has moved
                let above = std::iter::successors(Some(derived), |&at| ast[at].parent);
                let (mut attached, mut fresh) = (false, true);
                for at in above {
                    attached |= at == expression;
                    fresh &= !moved.contains(&at);
                }
                if attached
                    && fresh
                    && let Some(source) = expand_join_construct(ast, derived)?
                {
                    moved.insert(source);
                    expanded = true;
                }
            }
        }
        if !expanded {
            break;
        }
        (scopes, order) = traverse_scope(ast, expression)?;
    }

    let next = name_sequence("_");
    let mut aliases = Aliases {
        dialect,
        canonicalize: options.canonicalize_table_aliases,
        next,
        canonical: HashMap::default(),
    };
    for &scope in &order {
        let parent = scopes[scope].parent;
        let needs_local_columns = aliases.canonicalize
            || scopes[scope].sources.0.iter().any(|(_, source)| {
                matches!(
                    source,
                    Source::Table(t)
                        if ast.child(*t, "db").is_some()
                            || ast.child(*t, "catalog").is_some()
                            || ast.name(*t).contains('.')
                )
            });
        let local_columns = if needs_local_columns {
            reusable = false;
            scopes.local_columns(ast, scope)?
        } else {
            Vec::new()
        };
        aliases.canonical.clear();

        if unwrap_queries(ast, &mut scopes, scope) {
            reusable = false;
        }

        for derived in scopes.collected(ast, scope).derived_tables.clone() {
            if let Some(name) = aliases.set(ast, derived, None, false, &[])? {
                // py: optimizer/scope.py::Scope.rename_source
                scopes[scope].rename_source("", &name);
                reusable = false;
            }
            if let Some(pivot) = last_pivot(ast, derived) {
                aliases.set(ast, pivot, None, false, &[])?;
                reusable = false;
            }
        }

        let mut table_aliases: Dict<NodeId> = Dict::default();
        // Hash only large parent source lists; small lists scan faster than allocating a map.
        let inherited: Option<HashMap<String, Source>> = parent
            .filter(|&p| scopes[p].sources.0.len() > 16)
            .map(|p| scopes[p].sources.0.iter().cloned().collect());
        for (mut name, source) in scopes[scope].sources.0.clone() {
            // A source can be in many scopes: the outermost one handles it
            let is_inherited = match (&inherited, parent) {
                (Some(map), _) => map.get(&name) == Some(&source),
                (None, Some(p)) => scopes[p].sources.get(&name) == Some(&source),
                (None, None) => false,
            };
            if is_inherited {
                continue;
            }
            match source {
                Source::Table(table) => {
                    // An empty name is a non table source, e.g. a pivoted CTE
                    let real = !name.is_empty();
                    let pivot = last_pivot(ast, table);
                    if pivot.is_some() {
                        name = ast.name(table).to_owned();
                        reusable = false;
                    }
                    let table_alias = ast.child(table, "alias");
                    let had_name = table_alias.is_some_and(|a| !ast.name(a).is_empty());
                    let mut columns = Vec::new();
                    if let Some(this) = ast
                        .child(table, "this")
                        .filter(|this| ast.is(*this, Kind::Func))
                    {
                        reusable = false;
                        let defaults = default_function_columns(dialect, ast[this].kind);
                        match table_alias {
                            None => {
                                let names = defaults.into_iter().flatten();
                                columns = names.map(|&n| Column::Name(n.to_owned())).collect();
                                // DuckDB names `range(3) AS _0`'s only column `_0`: a `*`
                                // over it would change its name
                                let query = scopes[scope].expression;
                                if columns.is_empty()
                                    && dialect.data.name == "duckdb"
                                    && ast.is(this, Kind::GenerateSeries)
                                    && ast.is(query, Kind::Select)
                                    && ast.is_star(query)
                                {
                                    let name = match ast.get(this, "is_end_exclusive").truthy() {
                                        true => "range",
                                        false => "generate_series",
                                    };
                                    columns = vec![Column::Name(name.to_owned())];
                                }
                            }
                            Some(alias) if ast.get(alias, "columns").truthy() => {
                                let found = ast.get(alias, "columns").items();
                                columns = found
                                    .iter()
                                    .filter_map(Value::as_node)
                                    .map(Column::Node)
                                    .collect();
                            }
                            Some(_) if defaults.is_some() => {
                                let found = ast.alias_or_name(table).to_owned();
                                columns = vec![Column::Name(found)];
                                ast.set(table, "alias", Value::None);
                                name = String::new();
                            }
                            Some(_) => {}
                        }
                    }

                    let orig_empty = name.is_empty();
                    let target = match orig_empty {
                        true => ast.name(table).to_owned(),
                        false => name,
                    };
                    let table_name_matches = ast.name(table) == target;
                    if let Some(new_name) =
                        aliases.set(ast, table, Some(&target), true, &columns)?
                        && (orig_empty
                            || !columns.is_empty()
                            || !table_name_matches
                            || new_name != target)
                    {
                        reusable = false;
                    }

                    if ast.child(table, "db").is_some()
                        || ast.child(table, "catalog").is_some()
                        || ast.name(table).contains('.')
                    {
                        let parts = ast.parts(table).map_err(expr_error)?;
                        let parts: Vec<&str> = parts.iter().map(|&p| ast.name(p)).collect();
                        let fqn = parts.join(".");
                        if (!had_name || !table_aliases.contains(&fqn))
                            && let Some(alias) = ast.child(table, "alias")
                            && let Some(this) = ast.child(alias, "this")
                        {
                            let copy = ast.copy(this);
                            table_aliases.set(&fqn, copy);
                        }
                    }

                    if let Some(pivot) = pivot {
                        let target = ast.unpivot(pivot).then(|| ast.alias(table).to_owned());
                        aliases.set(ast, pivot, target.as_deref(), true, &[])?;
                        // A pivoted CTE is not qualified
                        let found = scopes[scope].sources.get(ast.alias_or_name(table));
                        if matches!(found, Some(Source::Scope(_))) {
                            continue;
                        }
                    }

                    if real {
                        if db.is_some() || catalog.is_some() {
                            reusable = false;
                        }
                        qualify(ast, table);
                        if let Some(on_qualify) = options.on_qualify.as_mut() {
                            on_qualify(ast, table);
                        }
                    }
                }
                Source::Scope(child) if scopes[child].scope_type == ScopeType::Udtf => {
                    reusable = false;
                    let udtf = udtf_source(ast, scopes[child].expression);
                    aliases.set(ast, udtf, None, false, &[])?;
                    set_udtf_columns(ast, udtf, dialect)?;
                }
                Source::Scope(_) => {}
            }
        }

        // A later unaliased source can shadow the search under the empty key
        for udtf in scopes[scope].udtf_scopes.clone() {
            let expression = scopes[udtf].expression;
            if ast.is(expression, Kind::VectorSearch) {
                reusable = false;
                let search = udtf_source(ast, expression);
                if ast.alias(search).is_empty() {
                    aliases.set(ast, search, None, false, &[])?;
                }
                if let Some(pivot) = last_pivot(ast, search) {
                    aliases.set(ast, pivot, None, false, &[])?;
                }
            }
        }

        for table in scopes.collected(ast, scope).tables.clone() {
            if ast.alias(table).is_empty()
                && ast[table]
                    .parent
                    .is_some_and(|p| ast.is_any(p, &[Kind::From, Kind::Join]))
            {
                let target = ast.name(table).to_owned();
                if let Some(new_name) = aliases.set(ast, table, Some(&target), false, &[])?
                    && new_name != target
                {
                    reusable = false;
                }
            }
        }

        if !local_columns.is_empty()
            && (!table_aliases.0.is_empty() || !aliases.canonical.is_empty())
        {
            for column in local_columns {
                if !ast.text(column, "db").is_empty() {
                    let parts = ast.parts(column).map_err(expr_error)?;
                    let parts: Vec<&str> = parts[..parts.len().saturating_sub(1)]
                        .iter()
                        .map(|&p| ast.name(p))
                        .collect();
                    if let Some(&table_alias) = table_aliases.get(&parts.join(".")) {
                        reusable = false;
                        for key in ["table", "db", "catalog"] {
                            ast.set(column, key, Value::None);
                        }
                        let copy = ast.copy(table_alias);
                        ast.set(column, "table", copy);
                    }
                } else {
                    // e.g. t.c becomes _0.c when t is aliased to _0
                    let table = ast.text(column, "table");
                    if let Some(canonical) = aliases.canonical.get(table)
                        && !table.is_empty()
                        && canonical != table
                    {
                        reusable = false;
                        let identifier = ast.identifier(canonical, None);
                        ast.set(column, "table", identifier);
                    }
                }
            }
        }
    }
    Ok((expression, reusable.then_some((scopes, order))))
}

/// Drops the parentheses around subqueries which are not derived tables.
fn unwrap_queries(ast: &mut Ast, scopes: &mut Scopes, scope: ScopeId) -> bool {
    let mut changed = false;
    let mut queries = scopes.collected(ast, scope).subqueries.clone();
    let expression = scopes[scope].expression;
    // Wrappers around a query fragment of DML or DDL belong to no scope
    match scopes[scope].scope_type {
        ScopeType::Root if ast.is(expression, Kind::Subquery) => {
            queries.push(ast.unnest(expression));
        }
        ScopeType::Subquery => queries.push(expression),
        _ => {}
    }
    for query in queries {
        let Some(subquery) = ast[query].parent.filter(|p| ast.is(*p, Kind::Subquery)) else {
            continue;
        };
        let unwrapped = ast.unwrap_subquery(subquery);
        let parent = ast[unwrapped].parent;
        if parent.is_some_and(|p| ast.is_any(p, &[Kind::From, Kind::Join])) {
            continue;
        }
        if parent.is_some_and(|p| ast.is(p, Kind::Create)) && unwrapped != subquery {
            // A function body may need its parentheses, e.g. `... AS ((SELECT 1))`
            ast.set(unwrapped, "this", subquery);
            changed = true;
        } else if unwrapped != subquery {
            ast.replace(unwrapped, subquery);
            changed = true;
        }
    }
    changed
}

fn last_pivot(ast: &Ast, id: NodeId) -> Option<NodeId> {
    ast.get(id, "pivots")
        .items()
        .last()
        .and_then(Value::as_node)
}

fn default_function_columns(dialect: &Dialect, kind: Kind) -> Option<&'static [&'static str]> {
    let names = dialect.default_functions_column_names;
    names.iter().find(|(k, _)| *k == kind).map(|&(_, v)| v)
}

/// Names the columns of a table function or VALUES alias which has none.
fn set_udtf_columns(ast: &mut Ast, udtf: NodeId, dialect: &Dialect) -> Res<()> {
    let Some(alias) = ast.child(udtf, "alias") else {
        return Ok(());
    };
    if ast.get(alias, "columns").truthy() {
        return Ok(());
    }
    let this = ast.child(udtf, "this");
    let columns = if ast.is(udtf, Kind::Values) {
        generate_values_aliases(ast, udtf, dialect)
    } else if ast.is(udtf, Kind::TableFromRows)
        || (ast.is(udtf, Kind::Lateral) && this.is_some_and(|this| ast.is(this, Kind::UDTF)))
    {
        let defaults = this.and_then(|this| default_function_columns(dialect, ast[this].kind));
        let names = defaults.into_iter().flatten();
        names.map(|&name| ast.identifier(name, None)).collect()
    } else {
        return Ok(());
    };
    for &column in &columns {
        normalize_identifier(ast, column, dialect);
    }
    if !columns.is_empty() || ast.is(udtf, Kind::Values) {
        ast.set(alias, "columns", Value::from(columns));
    }
    Ok(())
}

// py: dialects/dialect.py::Dialect.generate_values_aliases
// py: dialects/clickhouse.py::ClickHouse.generate_values_aliases
fn generate_values_aliases(ast: &mut Ast, values: NodeId, dialect: &Dialect) -> Vec<NodeId> {
    let first = ast.expressions(values).first().and_then(Value::as_node);
    let row: Vec<NodeId> = first.map_or(Vec::new(), |row| {
        ast.expressions(row)
            .iter()
            .filter_map(Value::as_node)
            .collect()
    });
    if dialect.data.class_name != "ClickHouse" {
        return (0..row.len())
            .map(|i| ast.identifier(&format!("_col_{i}"), None))
            .collect();
    }
    // `VALUES('person String, place String', ('Noah', 'Paris'))` names its columns
    if row.len() > 1 && ast.is_string(row[0]) && ast.is(row[1], Kind::Tuple) {
        let structure = ast.name(row[0]).to_owned();
        return structure
            .split(',')
            .map(|definition| {
                let name = definition.trim().split(' ').next().unwrap_or_default();
                ast.identifier(name, None)
            })
            .collect();
    }
    let count = row.first().map_or(0, |&first| ast.expressions(first).len());
    (1..=count)
        .map(|i| ast.identifier(&format!("c{i}"), None))
        .collect()
}

// py: optimizer/qualify_tables.py::_udtf_source
fn udtf_source(ast: &Ast, expression: NodeId) -> NodeId {
    ast[expression]
        .parent
        .filter(|parent| ast.is(expression, Kind::VectorSearch) && ast.is(*parent, Kind::Table))
        .unwrap_or(expression)
}

/// Turns e.g. `((a JOIN b) JOIN c) AS j` into a `SELECT *` with the joins of every unaliased
/// wrapper.
// py: optimizer/qualify_tables.py::_expand_join_construct
fn expand_join_construct(ast: &mut Ast, derived: NodeId) -> Res<Option<NodeId>> {
    let Some(mut source) = ast.child(derived, "this") else {
        return Ok(None);
    };
    let mut joins: Vec<NodeId> = Vec::new();
    while ast.is_any(source, &[Kind::Subquery, Kind::Table]) {
        let found = ast.get(source, "joins").items().iter();
        let found: Vec<NodeId> = found.filter_map(Value::as_node).collect();
        joins.splice(0..0, found);
        let this = ast.child(source, "this");
        let wrapper = this.filter(|this| ast.is_any(*this, &[Kind::Subquery, Kind::Table]));
        match wrapper {
            Some(this) if !ast.is(source, Kind::Table) && ast.alias(source).is_empty() => {
                source = this;
            }
            _ => break,
        }
    }
    if !ast.is(source, Kind::Table) && joins.is_empty() {
        return Ok(None);
    }
    ast.set(source, "joins", Value::None);
    let Some(this) = ast.child(derived, "this") else {
        return Ok(None);
    };
    let star = make!(ast, Kind::Star);
    let select = make!(ast, Kind::Select, expressions = vec![star]);
    // Moved, not copied: what was noted about a table by its node stays true
    ast.replace(this, select);
    ast.from_(select, source, false);
    if !joins.is_empty() {
        ast.set(select, "joins", Value::from(joins));
    }
    Ok(Some(source))
}
