use crate::optimizer::helpers::is_implicit_group_by_all;
use std::cell::RefCell;
use std::sync::Arc;

use crate::trie::{FastMap as HashMap, FastSet as HashSet};
use std::collections::{BTreeMap, BTreeSet};

use super::annotate_types::{Memory, TypeAnnotator};
use super::resolver::{Context, Resolver, SourceColumns, node_sql};
use super::schema::MappingSchema;
use super::scope::{
    Dict, ScopeId, ScopeType, Scopes, Source, build_scope, find_all_in_scope, find_in_scope,
    traverse_scope, walk_in_scope, walk_in_scope_pruned,
};
use super::simplify::unwrap_parens;
use crate::ast::{Ast, DType, Kind, NodeId, Value, Walk, str_repr};
use crate::dialects::{AliasPrecedence, Dialect, Identify, UsingColumnOrder};
use crate::errors::{ErrorDetail, ParseError, SqlglotError, highlight_sql};
use crate::expressions::{Convert, Name};
use crate::helper::tsort;

type Res<T> = Result<T, SqlglotError>;

const GROUPING_CONTAINERS: [Kind; 6] = [
    Kind::Group,
    Kind::GroupingSets,
    Kind::Cube,
    Kind::Rollup,
    Kind::Tuple,
    Kind::Paren,
];

/// The arguments of `qualify_columns` beside the tree and the schema.
#[derive(Debug, Clone, Copy)]
pub struct Options<'a> {
    pub expand_alias_refs: bool,
    /// Expand star projections. Most other rules need this.
    pub expand_stars: bool,
    pub allow_partial_qualification: bool,
    /// The largest tree alias expansion may make.
    pub max_nodes: Option<usize>,
    /// What the type annotator remembers, for a caller that wants to see it.
    pub memory: Option<&'a RefCell<Memory>>,
    /// Replaces the dialect's alias flags, as a patched dialect instance does.
    pub alias_flags: Option<(bool, bool)>,
}

impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            expand_alias_refs: true,
            expand_stars: true,
            allow_partial_qualification: false,
            max_nodes: None,
            memory: None,
            alias_flags: None,
        }
    }
}

/// The nodes alias expansion may add to a scope of a small query: 350 chained `CASE` aliases take 1.5M.
// ponytail: many scopes each near the limit add up; cap the total if that is ever a problem
const MAX_ALIAS_NODES: usize = 3_000_000;

/// Columns of the USING joins: the sources of each name, and the names to list first.
struct Using {
    tables: Dict<Vec<String>>,
    first: Vec<String>,
}

/// Rewrites `expression` so that every column names its source.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::qualify_columns::{Options, qualify_columns};
/// use ferrosql_core::optimizer::schema::{Mapping, MappingSchema};
///
/// let tables = Mapping::from_iter([("tbl", Mapping::from_iter([("col", "INT".into())]))]);
/// let dialect = Dialect::get_or_raise("")?;
/// let mut schema = MappingSchema::from_mapping(tables, dialect.clone(), true)?;
/// let (mut ast, root) = dialect.parse_one("SELECT col FROM tbl", Default::default())?;
/// let root = qualify_columns(&mut ast, root, &mut schema, Options::default())?;
/// let sql = dialect.generate(&mut ast, root, Default::default())?;
/// assert_eq!(sql, "SELECT tbl.col AS col FROM tbl");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/qualify_columns.py::qualify_columns
pub fn qualify_columns(
    ast: &mut Ast,
    expression: NodeId,
    schema: &mut MappingSchema,
    options: Options<'_>,
) -> Res<NodeId> {
    Ok(qualify_columns_with_scopes(ast, expression, schema, options)?.0)
}

pub(crate) type QualifiedScopes = (Scopes, Vec<ScopeId>);

pub(crate) fn qualify_columns_with_scopes(
    ast: &mut Ast,
    expression: NodeId,
    schema: &mut MappingSchema,
    options: Options<'_>,
) -> Res<(NodeId, Option<QualifiedScopes>)> {
    qualify_columns_with_prebuilt(ast, expression, schema, options, None)
}

pub(crate) fn qualify_columns_with_prebuilt(
    ast: &mut Ast,
    expression: NodeId,
    schema: &mut MappingSchema,
    options: Options<'_>,
    prebuilt: Option<QualifiedScopes>,
) -> Res<(NodeId, Option<QualifiedScopes>)> {
    let dialect = schema.dialect.clone();
    let dialect_flags = dialect.data.flags;
    let (scopes, order) = match prebuilt {
        Some(pair) => pair,
        None => traverse_scope(ast, expression)?,
    };
    let mut c = Context {
        ast,
        schema,
        scopes,
        dialect,
    };
    let own = RefCell::new(Memory::default());
    let mut annotator = options
        .memory
        .unwrap_or(&own)
        .try_borrow_mut()
        .map_err(|_| SqlglotError::Value("the type annotator is in use".to_owned()))?;
    let (forward, dotted) = options.alias_flags.unwrap_or((
        dialect_flags.supports_forward_alias_refs,
        dialect_flags.prefer_projection_aliases_in_dot_paths,
    ));
    let expand = options.expand_alias_refs;
    let convert_dots_early = expand && dotted;
    let expand_forward = expand && forward;
    // `x AS a, a + a AS b, b + b AS c, ...` doubles with each alias: stop before memory is gone
    let budget = c.ast.node_count() * 4 + MAX_ALIAS_NODES;
    // Qualified scopes that still lack types, sources before dependents
    let mut unannotated: Vec<ScopeId> = Vec::new();
    let mut topology_changed = false;
    let initial_expr = expression;

    for &scope in &order {
        check_limit(c.ast)?;
        let scope_before_nodes = c.ast.node_count();
        let scope_expr_before = c.scopes[scope].expression;
        let mut copies = budget;
        if c.dialect.prefer_cte_alias_column {
            let ctes = &c.scopes.collected(c.ast, scope).ctes;
            pushdown_cte_alias_columns(c.ast, ctes)?;
        }
        let scope_expression = c.scopes[scope].expression;
        let is_select = c.ast.is(scope_expression, Kind::Select);

        separate_pseudocolumns(&mut c, scope)?;

        let mut resolver = Resolver::new(scope);

        qualify_comprehensions(&mut c, &mut resolver)?;

        let found = c.scopes.collected(c.ast, scope);
        topology_changed |= pop_table_column_aliases(c.ast, &found.ctes)
            | pop_table_column_aliases(c.ast, &found.derived_tables);

        let using = expand_using(&mut c, &mut resolver)?;

        if convert_dots_early {
            convert_columns_to_dots(&mut c, &mut resolver, true)?;
        }
        if expand_forward {
            bounded(&mut c, &mut copies, |c| {
                expand_forward_alias_refs(c, &mut resolver, options.max_nodes)
            })?;
        }
        if c.dialect.force_early_alias_ref_expansion && expand {
            let only_group = c.dialect.expand_only_group_alias_ref;
            bounded(&mut c, &mut copies, |c| {
                expand_alias_refs(c, &mut resolver, only_group, options.max_nodes)
            })?;
        }
        if !convert_dots_early {
            convert_columns_to_dots(&mut c, &mut resolver, false)?;
        }

        qualify_scope_columns(&mut c, &mut resolver, options.allow_partial_qualification)?;

        // A column qualified in place may have been cached as external
        c.scopes[scope].clear_column_cache();

        if is_select && options.expand_stars {
            expand_stars(
                &mut c,
                &mut resolver,
                &using,
                &mut annotator,
                &mut unannotated,
            )?;
        }
        // HAVING precedence can depend on positional GROUP BY targets within a star
        if expand {
            bounded(&mut c, &mut copies, |c| {
                expand_alias_refs(c, &mut resolver, false, options.max_nodes)
            })?;
        }
        if is_select {
            qualify_scope_outputs(&mut c, scope)?;
        }
        expand_group_by(&mut c, scope)?;
        // DISTINCT ON and ORDER BY follow the same rules
        expand_order_by_and_distinct_on(&mut c, &mut resolver, &using)?;

        if c.dialect.annotate_all_scopes {
            annotate(&mut c, &mut annotator, |a| a.annotate_scope(scope))?;
        } else if c.dialect.supports_struct_star_expansion {
            unannotated.push(scope);
        }

        if c.scopes[scope].expression != scope_expr_before || !using.tables.0.is_empty() {
            topology_changed = true;
        }
        if !topology_changed {
            let mut added_column = false;
            for idx in scope_before_nodes..c.ast.node_count() {
                let kind = c.ast.kind_at(idx);
                if kind.is_subclass(Kind::Query)
                    || kind.is_subclass(Kind::Subquery)
                    || kind.is_subclass(Kind::Table)
                    || kind.is_subclass(Kind::UDTF)
                    || kind.is_subclass(Kind::Pivot)
                    || kind.is_subclass(Kind::CTE)
                    || kind.is_subclass(Kind::Join)
                    || kind.is_subclass(Kind::SetOperation)
                    || kind.is_subclass(Kind::Lateral)
                    || kind.is_subclass(Kind::TableColumn)
                    || kind.is_subclass(Kind::Values)
                    || kind.is_subclass(Kind::Unnest)
                {
                    topology_changed = true;
                    break;
                }
                if kind.is_subclass(Kind::Column) || kind.is_subclass(Kind::Dot) {
                    added_column = true;
                }
            }
            if added_column {
                c.scopes[scope].clear_cache();
                for i in 0..c.scopes[scope].udtf_scopes.len() {
                    let udtf = c.scopes[scope].udtf_scopes[i];
                    c.scopes[udtf].clear_cache();
                }
            }
        }
    }
    let reused = (!topology_changed && expression == initial_expr).then_some((c.scopes, order));
    Ok((expression, reused))
}

/// Runs `expand`, which may add `left` more nodes to the arena and takes what it added from it.
fn bounded<'a>(
    c: &mut Context<'a>,
    left: &mut usize,
    expand: impl FnOnce(&mut Context<'a>) -> Res<()>,
) -> Res<()> {
    let before = c.ast.node_count();
    let outer = c.ast.set_limit(before + *left);
    if outer > 0 {
        c.ast.set_limit(outer.min(before + *left));
    }
    let expanded = expand(c);
    c.ast.set_limit(outer);
    *left = left.saturating_sub(c.ast.node_count() - before);
    expanded
}

/// Runs the annotator, which keeps what it knows between calls.
fn annotate(
    c: &mut Context<'_>,
    memory: &mut Memory,
    call: impl FnOnce(&mut TypeAnnotator<'_>) -> Res<()>,
) -> Res<()> {
    let mut annotator = TypeAnnotator::new(c.ast, c.schema, true);
    annotator.swap_memory(memory, &mut c.scopes);
    let result = call(&mut annotator);
    annotator.swap_memory(memory, &mut c.scopes);
    result
}

/// Fails if any column is not qualified. `sql` is the source, to highlight the column in.
// py: optimizer/qualify_columns.py::validate_qualify_columns
pub fn validate_qualify_columns(
    ast: &mut Ast,
    expression: NodeId,
    sql: Option<&str>,
) -> Res<NodeId> {
    let (mut scopes, order) = traverse_scope(ast, expression)?;
    validate_qualify_columns_with_scopes(ast, expression, &mut scopes, &order, sql)
}

pub(crate) fn validate_qualify_columns_with_scopes(
    ast: &mut Ast,
    expression: NodeId,
    scopes: &mut Scopes,
    order: &[ScopeId],
    sql: Option<&str>,
) -> Res<NodeId> {
    let mut all_unqualified = Vec::new();
    for &scope in order {
        if !ast.is(scopes[scope].expression, Kind::Select) {
            continue;
        }
        let external_first = scopes.ensure_external_columns(ast, scope)?.first().copied();
        if let Some(column) = external_first
            && !scopes.is_correlated_subquery(ast, scope)?
            && scopes.ensure_pivots(ast, scope).is_empty()
        {
            let table = ast.text(column, "table");
            let for_table = match table.is_empty() {
                true => String::new(),
                false => format!(" for table: '{table}'"),
            };
            let mut message = format!(
                "Column '{}' could not be resolved{for_table}.",
                ast.name(column)
            );
            if let Some((line, col)) = position(ast, column) {
                message += &format!(" Line: {line}, Col: {col}");
            }
            highlight(ast, column, sql, &mut message)?;
            return Err(SqlglotError::Optimize(message));
        }
        for &column in scopes.ensure_columns(ast, scope)? {
            if ast.text(column, "table").is_empty() {
                all_unqualified.push(column);
            }
        }
    }
    if let Some(&first) = all_unqualified.first() {
        let mut message = format!("Ambiguous column '{}'", ast.name(first));
        if let Some((line, col)) = position(ast, first) {
            message += &format!(" (Line: {line}, Col: {col})");
        }
        highlight(ast, first, sql, &mut message)?;
        return Err(SqlglotError::Optimize(message));
    }
    Ok(expression)
}

/// Whether an outer query would take a column that two sources of this subquery have. sqlglot lets
/// it (`docs/fixes.md`). Only where every source is visible: ON, UNNEST, LATERAL and nested
/// subqueries see fewer of them, and a false error is worse than sqlglot's answer.
fn binds_past_ambiguity(c: &mut Context<'_>, resolver: &mut Resolver, column: NodeId) -> Res<bool> {
    let scope_expression = c.scopes[resolver.scope].expression;
    // An UNNEST or LATERAL is a scope of its own, inside the query which merges the columns.
    if !c.ast.is(scope_expression, Kind::Select) {
        return Ok(false);
    }
    let mut clause = column;
    while let Some(parent) = c.ast[clause].parent.filter(|&p| p != scope_expression) {
        if c.ast
            .is_any(parent, &[Kind::Query, Kind::Unnest, Kind::Lateral])
        {
            return Ok(false);
        }
        clause = parent;
    }
    let after_from = [
        "expressions",
        "where",
        "group",
        "having",
        "qualify",
        "order",
    ];
    if !c.ast[clause]
        .arg_key
        .as_deref()
        .is_some_and(|key| after_from.contains(&key))
    {
        return Ok(false);
    }
    let name = c.ast.name(column).to_owned();
    let columns = &resolver.all_source_columns(c)?.0;
    let sources = columns.iter().filter(|(_, found)| found.contains(&name));
    if sources.count() < 2 {
        return Ok(false);
    }
    // A projection alias of the same name is expanded later
    let aliased = c
        .nodes(scope_expression, "expressions")
        .iter()
        .any(|&item| c.ast.is(item, Kind::Alias) && c.ast.alias(item) == name);
    if aliased {
        return Ok(false);
    }
    for outer in resolver.outer_resolvers(c) {
        let found = outer.all_columns(c)?;
        if found.contains(&name) || found.contains("*") {
            return Ok(true);
        }
    }
    Ok(false)
}

fn meta_int(ast: &Ast, column: NodeId, key: &str) -> Option<i64> {
    let this = ast.child(column, "this")?;
    ast[this].meta.get(key).as_int()
}

/// The truthy line and column of a column.
fn position(ast: &Ast, column: NodeId) -> Option<(i64, i64)> {
    let line = meta_int(ast, column, "line").filter(|line| *line != 0)?;
    let col = meta_int(ast, column, "col").filter(|col| *col != 0)?;
    Some((line, col))
}

fn highlight(ast: &Ast, column: NodeId, sql: Option<&str>, message: &mut String) -> Res<()> {
    if let Some(sql) = sql.filter(|sql| !sql.is_empty())
        && let Some(start) = meta_int(ast, column, "start")
        && let Some(end) = meta_int(ast, column, "end")
    {
        let found = highlight_sql(sql, &[(start, end)], 100)
            .map_err(|error| SqlglotError::Value(error.to_string()))?;
        *message += &format!("\n  {}", found.formatted_sql);
    }
    Ok(())
}

// py: dialects/snowflake.py::Snowflake.pseudocolumn_in_scope
// py: dialects/oracle.py::Oracle.pseudocolumn_in_scope
fn pseudocolumn_in_scope(c: &Context<'_>, name: &str, column: NodeId, query: NodeId) -> bool {
    let connect = c.ast.get(query, "connect").truthy();
    match c.dialect.data.name {
        "snowflake" => name != "LEVEL" || connect,
        "oracle" => {
            let Some(identifier) = c
                .ast
                .child(column, "this")
                .filter(|this| c.ast.is(*this, Kind::Identifier))
            else {
                return false;
            };
            let quoted = c.ast.get(identifier, "quoted").truthy();
            let connect_by = c.dialect.connect_by_pseudocolumns;
            if connect_by.is_some_and(|names| names.contains(&name)) {
                return connect && c.ast.text(column, "table").is_empty() && !quoted;
            }
            !quoted || c.ast.name(identifier) == name
        }
        _ => true,
    }
}

fn pseudocolumn(ast: &mut Ast, column: NodeId) -> NodeId {
    let args = ast[column].args.entries().to_vec();
    let pseudocolumn = ast.push(Kind::Pseudocolumn);
    ast.init(pseudocolumn, args);
    pseudocolumn
}

// py: optimizer/qualify_columns.py::_separate_pseudocolumns
fn separate_pseudocolumns(c: &mut Context<'_>, scope: ScopeId) -> Res<()> {
    let pseudocolumns = c.dialect.pseudocolumns;
    if pseudocolumns.is_empty() {
        return Ok(());
    }
    let mut found = false;
    let query = c.scopes[scope].expression;
    for column in c.scopes.columns(c.ast, scope)? {
        let name = c.ast.name(column).to_uppercase();
        if pseudocolumns.contains(&name.as_str()) && pseudocolumn_in_scope(c, &name, column, query)
        {
            let replacement = pseudocolumn(c.ast, column);
            c.ast.replace(column, replacement);
            found = true;
        }
    }
    if found {
        c.scopes[scope].clear_cache();
    }
    Ok(())
}

/// Drops the column aliases of `AS foo(col1, col2)`.
// py: optimizer/qualify_columns.py::_pop_table_column_aliases
fn pop_table_column_aliases(ast: &mut Ast, derived_tables: &[NodeId]) -> bool {
    let mut changed = false;
    for &derived in derived_tables {
        if ast[derived]
            .parent
            .is_some_and(|with| ast.is(with, Kind::With) && ast.recursive(with))
        {
            continue;
        }
        if let Some(alias) = ast.child(derived, "alias")
            && !ast.get(alias, "columns").items().is_empty()
        {
            ast.set(alias, "columns", Value::None);
            changed = true;
        }
    }
    changed
}

// py: optimizer/qualify_columns.py::_expand_using
fn expand_using(c: &mut Context<'_>, resolver: &mut Resolver) -> Res<Using> {
    let mut using = Using {
        tables: Dict::default(),
        first: Vec::new(),
    };
    let scope = resolver.scope;
    let expression = c.scopes[scope].expression;
    if c.ast.is(expression, Kind::Select)
        && c.ast.get(expression, "joins").items().is_empty()
        && c.ast
            .child(expression, "from_")
            .and_then(|f| c.ast.child(f, "this"))
            .is_none_or(|t| c.ast.is(t, Kind::Table) && c.ast.get(t, "joins").items().is_empty())
    {
        return Ok(using);
    }
    let joins = find_all_in_scope(c.ast, expression, Kind::Join);
    if joins.is_empty() {
        return Ok(using);
    }
    let has_using_or_natural = joins.iter().any(|&join| {
        c.ast.get(join, "using").truthy()
            || c.ast.text(join, "method").eq_ignore_ascii_case("NATURAL")
    });
    if !has_using_or_natural {
        let selected = c.scopes.ensure_selected_sources(c.ast, scope)?;
        let has_source = selected.0.iter().any(|(name, _)| {
            !joins
                .iter()
                .any(|&join| c.ast.alias_or_name(join) == name.as_str())
        });
        if !has_source {
            let names: Vec<String> = joins
                .iter()
                .map(|&join| str_repr(c.ast.alias_or_name(join)))
                .collect();
            let sql = node_sql(c, expression)?;
            return Err(SqlglotError::Optimize(format!(
                "Joins {{{}}} missing source table {sql}",
                names.join(", ")
            )));
        }
        return Ok(using);
    }
    let names: Vec<String> = joins
        .iter()
        .map(|&join| c.ast.alias_or_name(join).to_owned())
        .collect();
    let selected = c.scopes.ensure_selected_sources(c.ast, scope)?;
    let mut ordered: Vec<String> = selected
        .0
        .iter()
        .map(|(name, _)| name.clone())
        .filter(|name| !names.contains(name))
        .collect();
    if ordered.is_empty() {
        let names: Vec<String> = names.iter().map(|name| str_repr(name)).collect();
        let sql = node_sql(c, expression)?;
        return Err(SqlglotError::Optimize(format!(
            "Joins {{{}}} missing source table {sql}",
            names.join(", ")
        )));
    }

    // Column name to the first source which has it
    let mut columns: Dict<String> = Dict::default();
    let update = |c: &mut Context<'_>,
                  resolver: &mut Resolver,
                  columns: &mut Dict<String>,
                  source: &str|
     -> Res<()> {
        for name in resolver.get_source_columns(c, source, false)? {
            if !columns.contains(&name) {
                columns.set(&name, source.to_owned());
            }
        }
        Ok(())
    };
    for source in &ordered {
        update(c, resolver, &mut columns, source)?;
    }

    let order = c.dialect.using_column_order;
    let mut move_using = !matches!(order, UsingColumnOrder::InPlace);
    // Column name to the sources it joins, in order
    let mut column_tables: Dict<Vec<String>> = Dict::default();

    for (i, &join) in joins.iter().enumerate() {
        // The columns of a `SEMI` or `ANTI` join's table end with its own condition
        if i > 0 && c.ast.is_semi_or_anti_join(joins[i - 1]) {
            ordered.pop();
        }
        let source_table = ordered.last().cloned().unwrap_or_default();
        if !source_table.is_empty() {
            update(c, resolver, &mut columns, &source_table)?;
        }
        let join_table = c.ast.alias_or_name(join).to_owned();
        ordered.push(join_table.clone());
        let join_columns = resolver.shared_source_columns(c, &join_table, false)?;

        let mut identifiers = c.nodes(join, "using");
        let is_natural = c.ast.join_method(join) == "NATURAL";
        if identifiers.is_empty()
            && !["on", "method", "side", "kind"]
                .iter()
                .any(|key| c.ast.get(join, key).truthy())
        {
            // `a, b JOIN c USING (k)` is `a, (b JOIN c USING (k))`: the keys are not moved, and
            // a later `USING` sees the tables after the comma only
            move_using = false;
            // Without the table's columns the keys bind as before
            if !join_columns.is_empty() && !join_columns.iter().any(|name| name == "*") {
                ordered = vec![join_table.clone()];
                columns = Dict::default();
            }
        }

        // The order in which the left side outputs its columns
        let seen = |name: &&String| columns.contains(name);
        let mut left: Vec<String> = using.first.iter().filter(seen).cloned().collect();
        left.extend(
            columns
                .0
                .iter()
                .map(|(name, _)| name)
                .filter(|name| !using.first.contains(name))
                .cloned(),
        );

        if c.ast.get(join, "using").is_none() && is_natural {
            // NATURAL JOIN is a USING join over the common columns, where they are known
            if !columns.0.is_empty()
                && !columns.contains("*")
                && !join_columns.is_empty()
                && !join_columns.iter().any(|name| name == "*")
            {
                identifiers = left
                    .iter()
                    .filter(|name| join_columns.contains(name))
                    .map(|name| c.ast.identifier(name, None))
                    .collect();
                if !identifiers.is_empty() {
                    c.ast.set(join, "method", Value::None);
                }
            }
        }
        if identifiers.is_empty() {
            continue;
        }

        let mut conditions = Vec::new();
        let count = identifiers.len();
        let semi_or_anti = c.ast.is_semi_or_anti_join(join);

        if move_using {
            let mut keys: Vec<String> = identifiers
                .iter()
                .map(|&identifier| c.ast.name(identifier).to_owned())
                .collect();
            if matches!(order, UsingColumnOrder::LeftTable) {
                keys = left
                    .iter()
                    .filter(|name| keys.contains(name))
                    .cloned()
                    .collect();
            }
            let rest = using.first.iter().filter(|name| !keys.contains(name));
            let rest: Vec<String> = rest.cloned().collect();
            keys.extend(rest);
            using.first = keys;
        }

        // Without `MATCH_CONDITION`, the last USING column of an ASOF join is its inequality
        let asof =
            c.ast.join_method(join) == "ASOF" && !c.ast.get(join, "match_condition").truthy();
        let keys = identifiers.len();
        for (key, identifier) in identifiers.into_iter().enumerate() {
            check_limit(c.ast)?;
            let name = c.ast.name(identifier).to_owned();
            let table = columns.get(&name).filter(|t| !t.is_empty()).cloned();
            if (table.is_none() || !join_columns.contains(&name))
                && !columns.0.is_empty()
                && !columns.contains("*")
                && !join_columns.is_empty()
            {
                return Err(SqlglotError::Optimize(format!(
                    "Cannot automatically join: {name}"
                )));
            }
            let table = table.unwrap_or_else(|| source_table.clone());

            let known = column_tables.get(&name).map(|tables| {
                let visible = tables.iter().filter(|&t| ordered.contains(t));
                visible.cloned().collect::<Vec<_>>()
            });
            let lhs = match known.filter(|tables| !tables.is_empty()) {
                Some(tables) => coalesce_columns(c, &name, &tables)?,
                None if i == 0 || count == 1 => c.column(&name, Some(Name::Str(&table)))?,
                None => {
                    let mut tables = Vec::new();
                    for t in &ordered[..ordered.len() - 1] {
                        if resolver.shared_source_columns(c, t, false)?.contains(&name) {
                            tables.push(t.clone());
                        }
                    }
                    match tables.len() > 1 {
                        true => coalesce_columns(c, &name, &tables)?,
                        false => c.column(&name, Some(Name::Str(&table)))?,
                    }
                }
            };
            let rhs = c.column(&name, Some(Name::Str(&join_table)))?;
            let operator = match asof && key + 1 == keys {
                true => Kind::GTE,
                false => Kind::EQ,
            };
            conditions.push(c.ast.binop(lhs, operator, &Convert::Node(rhs), false));

            // SEMI/ANTI joins add no COALESCE
            if !semi_or_anti {
                let mut tables = column_tables.get(&name).cloned().unwrap_or_default();
                for t in [&table, &join_table] {
                    if !tables.contains(t) {
                        tables.push(t.clone());
                    }
                }
                column_tables.set(&name, tables);
            }
        }

        c.ast.set(join, "using", Value::None);
        let on = c
            .ast
            .and_(&conditions, false, true)
            .map_err(super::scope::expr_error)?;
        c.ast.set(join, "on", on);
    }

    if !column_tables.0.is_empty() {
        for column in c.scopes.columns(c.ast, scope)? {
            check_limit(c.ast)?;
            if !c.ast.text(column, "table").is_empty() {
                continue;
            }
            let name = c.ast.name(column).to_owned();
            let Some(tables) = column_tables.get(&name) else {
                continue;
            };
            let mut replacement = coalesce_columns(c, &name, tables)?;
            let parent = c.ast[column].parent;
            let parent_is = |ast: &Ast, kind| parent.is_some_and(|parent| ast.is(parent, kind));
            if parent_is(c.ast, Kind::Select) {
                // A projected USING column keeps its name
                replacement = alias(c.ast, replacement, Name::Str(&name), false)?;
            } else if parent_is(c.ast, Kind::Struct) {
                let identifier = c.ast.identifier(&name, None);
                replacement = make!(
                    c.ast,
                    Kind::PropertyEQ,
                    this = identifier,
                    expression = replacement
                );
            }
            c.scopes.replace(c.ast, scope, column, replacement);
        }
    }

    using.tables = column_tables;
    Ok(using)
}

fn coalesce_columns(c: &mut Context<'_>, name: &str, tables: &[String]) -> Res<NodeId> {
    let mut columns = Vec::with_capacity(tables.len());
    for table in tables {
        columns.push(c.column(name, Some(Name::Str(table)))?);
    }
    let rest = columns.split_off(1.min(columns.len()));
    let mut args = Vec::new();
    args.extend(columns.first().map(|&first| ("this", Value::Node(first))));
    args.push(("expressions", Value::from(rest)));
    Ok(c.ast.create(Kind::Coalesce, args))
}

fn alias(ast: &mut Ast, expression: NodeId, alias: Name, copy: bool) -> Res<NodeId> {
    ast.alias_(expression, Some(alias), None, None, copy)
        .map_err(super::scope::expr_error)
}

/// Fails if the tree has outgrown [`Ast::set_limit`], where nodes are made without a copy.
fn check_limit(ast: &Ast) -> Res<()> {
    match ast.over_limit() {
        true => Err(SqlglotError::Optimize("the tree is too large".to_owned())),
        false => Ok(()),
    }
}

fn too_large(size: usize, max_nodes: usize) -> Res<()> {
    // py: optimizer/qualify_columns.py::_check_max_nodes
    if size <= max_nodes {
        return Ok(());
    }
    let message =
        format!("Maximum number of AST nodes ({max_nodes}) exceeded during alias expansion");
    let detail = ErrorDetail {
        description: Some(message.clone()),
        ..ErrorDetail::default()
    };
    Err(SqlglotError::Parse(ParseError::new(&message, detail)))
}

// py: optimizer/qualify_columns.py::_expand_forward_alias_refs
fn expand_forward_alias_refs(
    c: &mut Context<'_>,
    resolver: &mut Resolver,
    max_nodes: Option<usize>,
) -> Res<()> {
    let scope = resolver.scope;
    let expression = c.scopes[scope].expression;
    if !c.ast.is(expression, Kind::Select) {
        return Ok(());
    }
    let selects = c.selects(expression)?;
    if selects.len() < 2 {
        return Ok(());
    }
    let aliases: HashMap<String, usize> = selects
        .iter()
        .enumerate()
        .filter(|(_, s)| c.ast.is(**s, Kind::Alias))
        .map(|(i, &s)| (c.ast.alias(s).to_owned(), i))
        .collect();
    if aliases.is_empty() {
        return Ok(());
    }

    let mut references: BTreeMap<usize, Vec<(NodeId, usize)>> = BTreeMap::new();
    let mut self_references = Vec::new();
    for (i, &projection) in selects.iter().enumerate() {
        for column in walk_in_scope_pruned(c.ast, projection, &|n| c.ast.is_star(n)) {
            if !c.ast.is(column, Kind::Column) || !c.ast.text(column, "table").is_empty() {
                continue;
            }
            let Some(&target) = aliases.get(c.ast.name(column)) else {
                continue;
            };
            if c.ast.name(column) == c.ast.alias(projection) {
                self_references.push(column);
            } else {
                references.entry(i).or_default().push((column, target));
            }
        }
    }
    if references.is_empty() && self_references.is_empty() {
        return Ok(());
    }

    let mut dag: BTreeMap<usize, BTreeSet<usize>> = references
        .iter()
        .map(|(&i, columns)| (i, columns.iter().map(|&(_, target)| target).collect()))
        .collect();
    let order = tsort(&mut dag).map_err(|_| {
        SqlglotError::Optimize("Cannot expand cyclic projection aliases".to_owned())
    })?;

    // In x + 1 AS x, x is the input column: bind it before the alias is expanded
    for column in self_references {
        let mut table = resolver.get_table(c, column, None)?;
        if table.is_none()
            && c.scopes[scope].can_be_correlated
            && !resolver.has_unknown_sources(c)?
        {
            table = outer_column_table(c, column, resolver)?;
        }
        if let Some(table) = table {
            c.ast.set(column, "table", table);
        }
    }

    let count = |ast: &Ast, node: NodeId| ast.walk(node, true).count();
    let mut size = max_nodes.map_or(0, |_| count(c.ast, expression));
    for i in order {
        let projection = c.selects(expression)?[i];
        for &(column, target) in references.get(&i).into_iter().flatten() {
            let target = c.selects(expression)?[target];
            let Some(definition) = c.ast.child(target, "this") else {
                continue;
            };
            let old = match column == c.ast.unnest(projection) {
                true => projection,
                false => column,
            };
            if max_nodes.is_some() {
                size = size.saturating_sub(count(c.ast, old));
            }
            let new = if old == projection {
                // SELECT x, 1 AS x exposes two columns named x
                let name = c.ast.child(column, "this");
                let name = name.map_or(Name::Str(""), Name::Node);
                let new = alias(c.ast, definition, name, true)?;
                check_limit(c.ast)?;
                c.ast.replace(projection, new);
                new
            } else {
                let paren = c.ast.paren(definition, true);
                check_limit(c.ast)?;
                c.ast.replace(column, paren);
                let simplified = unwrap_parens(c.ast, paren, &c.dialect)?;
                if simplified != paren {
                    c.ast.replace(paren, simplified);
                }
                simplified
            };
            if let Some(max_nodes) = max_nodes {
                size += count(c.ast, new);
                too_large(size, max_nodes)?;
            }
        }
    }
    c.scopes[scope].clear_cache();
    Ok(())
}

// py: dialects/dialect.py::Dialect.column_alias_precedence
// py: dialects/duckdb.py::DuckDB.column_alias_precedence
fn column_alias_precedence(
    c: &Context<'_>,
    clause: NodeId,
    expression: Option<NodeId>,
) -> AliasPrecedence {
    if c.ast.is_any(clause, &[Kind::Order, Kind::Distinct])
        && let Some(expression) = expression
    {
        let mut inner = c.ast.unnest(expression);
        // DuckDB's OrderBinder also sees through one COLLATE
        if c.dialect.data.class_name == "DuckDB"
            && c.ast.is(inner, Kind::Collate)
            && let Some(this) = c.ast.child(inner, "this")
        {
            inner = c.ast.unnest(this);
        }
        if c.ast.is(inner, Kind::Column) {
            return AliasPrecedence::Alias;
        }
    }
    let kind = c.ast[clause].kind;
    let table = c.dialect.column_alias_precedence;
    let found = table.iter().find(|(k, _)| *k == kind);
    found.map_or(AliasPrecedence::Alias, |&(_, precedence)| precedence)
}

struct AliasRefs {
    /// Alias to its definition and one based position.
    aliases: HashMap<String, (NodeId, usize)>,
    grouped: HashSet<(String, String)>,
    group_by_all_has_star: bool,
    projections: HashSet<String>,
    only_group_by: bool,
    max_nodes: Option<usize>,
    size: usize,
    replaced: bool,
}

/// `SELECT y.foo AS bar, bar * 2 AS baz FROM y` to
/// `SELECT y.foo AS bar, y.foo * 2 AS baz FROM y`.
// py: optimizer/qualify_columns.py::_expand_alias_refs
fn expand_alias_refs(
    c: &mut Context<'_>,
    resolver: &mut Resolver,
    only_group_by: bool,
    max_nodes: Option<usize>,
) -> Res<()> {
    let scope = resolver.scope;
    let expression = c.scopes[scope].expression;
    if !c.ast.is(expression, Kind::Select) || c.dialect.disables_alias_ref_expansion {
        return Ok(());
    }
    let select_count = c.ast.get(expression, "expressions").items().len();
    let projections = if c.dialect.projection_aliases_shadow_source_names {
        c.ast
            .get(expression, "expressions")
            .items()
            .iter()
            .filter_map(Value::as_node)
            .map(|s| c.ast.alias_or_name(s).to_owned())
            .collect()
    } else {
        HashSet::default()
    };
    let mut state = AliasRefs {
        aliases: HashMap::default(),
        grouped: HashSet::default(),
        group_by_all_has_star: false,
        projections,
        only_group_by,
        max_nodes,
        size: max_nodes.map_or(0, |_| c.ast.walk(expression, true).count()),
        replaced: false,
    };

    for i in 0..select_count {
        let Some(projection) = c
            .ast
            .get(expression, "expressions")
            .items()
            .get(i)
            .and_then(Value::as_node)
        else {
            continue;
        };
        replace_columns(c, resolver, &mut state, Some(projection), false, false)?;
        let Some(projection) = c
            .ast
            .get(expression, "expressions")
            .items()
            .get(i)
            .and_then(Value::as_node)
        else {
            continue;
        };
        if c.ast.is(projection, Kind::Alias)
            && let Some(this) = c.ast.child(projection, "this")
        {
            let name = c.ast.alias(projection).to_owned();
            state.aliases.insert(name, (this, i + 1));
        }
    }

    let mut child;
    let mut parent = Some(scope);
    let mut on_right = false;
    while let Some(current) = parent.filter(|id| c.scopes[*id].scope_type != ScopeType::Cte) {
        child = current;
        parent = c.scopes[current].parent;
        if let Some(parent) = parent {
            let union = c.scopes[parent].expression;
            if c.ast.is(union, Kind::Union) {
                // An operand is not always a query, e.g. SELECT 1 UNION ALL VALUES (2)
                let right = c.ast.child(union, "expression");
                on_right =
                    right.is_some_and(|right| c.ast.unnest(right) == c.scopes[child].expression);
            }
        }
    }

    // In the recursive part of a recursive CTE, its columns are not aliases
    if let Some(parent) = parent
        && on_right
        && let Some(cte) = c.ast[c.scopes[parent].expression].parent
        && let Some(with) = c.ast.find_ancestor(cte, &[Kind::With])
        && c.ast.recursive(with)
    {
        let alias = c.ast.child(cte, "alias");
        let mut columns = alias.map_or(Vec::new(), |alias| c.nodes(alias, "columns"));
        if columns.is_empty()
            && let Some(this) = c.ast.child(cte, "this")
        {
            columns = c.selects(this)?;
        }
        for column in columns {
            state.aliases.remove(c.ast.output_name(column));
        }
    }

    let where_ = c.ast.child(expression, "where");
    replace_columns(c, resolver, &mut state, where_, false, false)?;
    let group = c.ast.child(expression, "group");
    replace_columns(c, resolver, &mut state, group, false, true)?;

    if let Some(having) = c.ast.child(expression, "having")
        && matches!(
            column_alias_precedence(c, having, None),
            AliasPrecedence::GroupedSource
        )
        && let Some(group) = c.ast.child(expression, "group")
    {
        // Only standalone grouping columns shadow HAVING aliases
        let ast = &*c.ast;
        let keys: Vec<NodeId> = ast
            .walk_pruned(group, true, |node| !ast.is_any(node, &GROUPING_CONTAINERS))
            .collect();
        for mut grouping in keys {
            if c.ast.is(grouping, Kind::Literal) && c.ast.is_int(grouping) {
                let index = c.ast.name(grouping).parse::<usize>().ok();
                let selects = c.selects(expression)?;
                if let Some(&select) = index
                    .and_then(|index| index.checked_sub(1))
                    .and_then(|index| selects.get(index))
                {
                    grouping = c.ast.unnest(c.ast.unalias(select));
                }
            }
            add_grouped(c.ast, &mut state.grouped, grouping);
        }

        let min_version = c.dialect.group_by_all_having_min_version;
        let version = c.dialect.version;
        let version = [version.0, version.1, version.2];
        if let Some(min) = min_version.filter(|min| !min.is_empty())
            && version.as_slice() >= min
            && is_implicit_group_by_all(c.ast, expression)
        {
            for projection in c.selects(expression)? {
                let grouping = c.ast.unnest(c.ast.unalias(projection));
                if c.ast
                    .is_any(grouping, &[Kind::Star, Kind::Column, Kind::Dot])
                    && c.ast.is_star(grouping)
                {
                    state.group_by_all_has_star = true;
                } else {
                    add_grouped(c.ast, &mut state.grouped, grouping);
                }
            }
        }
    }

    for key in ["having", "qualify"] {
        let clause = c.ast.child(expression, key);
        replace_columns(c, resolver, &mut state, clause, true, false)?;
    }

    if c.dialect.supports_alias_refs_in_join_conditions {
        for join in c.nodes(expression, "joins") {
            replace_columns(c, resolver, &mut state, Some(join), false, false)?;
        }
    }

    if c.dialect.projection_aliases_shadow_source_names {
        // In BigQuery's GROUP BY, HAVING and QUALIFY a qualifier which collides with a projection
        // alias names the projection: such columns are marked for the generator
        for key in ["group", "having", "qualify"] {
            let Some(clause) = c.ast.child(expression, key) else {
                continue;
            };
            for column in find_all_in_scope(c.ast, clause, Kind::Column) {
                let table = c.ast.text(column, "table");
                if !table.is_empty() && c.ast.text(column, "db").is_empty() {
                    let shadow = match state.projections.contains(table) {
                        true => Value::Bool(true),
                        false => Value::None,
                    };
                    c.ast.set(column, "shadow", shadow);
                }
            }
        }
    }

    if state.replaced {
        c.scopes[scope].clear_cache();
    }
    Ok(())
}

fn add_grouped(ast: &Ast, grouped: &mut HashSet<(String, String)>, grouping: NodeId) {
    if ast.is(grouping, Kind::Column) {
        let table = ast.text(grouping, "table").to_owned();
        grouped.insert((table, ast.name(grouping).to_owned()));
    }
}

// py: optimizer/helpers.py::is_table_pseudocolumn
pub(crate) fn is_table_pseudocolumn(ast: &Ast, column: NodeId, names: &[&str]) -> bool {
    let Some(identifier) = ast
        .child(column, "this")
        .filter(|this| ast.is(*this, Kind::Identifier))
    else {
        return false;
    };
    let name = ast.name(identifier);
    match ast.get(identifier, "quoted").truthy() {
        true => names.contains(&name),
        false => names.contains(&name.to_uppercase().as_str()),
    }
}

fn replace_columns(
    c: &mut Context<'_>,
    resolver: &mut Resolver,
    state: &mut AliasRefs,
    node: Option<NodeId>,
    resolve_table: bool,
    literal_index: bool,
) -> Res<()> {
    let Some(node) = node else {
        return Ok(());
    };
    if state.aliases.is_empty() && !resolve_table {
        return Ok(());
    }
    let is_group_by = c.ast.is(node, Kind::Group);
    let is_having_or_qualify = c.ast.is_any(node, &[Kind::Having, Kind::Qualify]);
    if state.only_group_by && !is_group_by {
        return Ok(());
    }
    let precedence = column_alias_precedence(c, node, None);
    for column in walk_in_scope_pruned(c.ast, node, &|n| c.ast.is_star(n)) {
        if !c.ast.is(column, Kind::Column) {
            continue;
        }
        // BigQuery's GROUP BY only expands standalone names
        if state.only_group_by && is_group_by && c.ast[column].parent != Some(node) {
            continue;
        }
        let unqualified = c.ast.text(column, "table").is_empty();
        if !unqualified {
            continue;
        }
        let name = c.ast.name(column).to_owned();
        let table = match resolve_table && unqualified {
            true => resolver.get_table(c, column, None)?,
            false => None,
        };
        let (alias_expr, position) = match state.aliases.get(&name) {
            Some(&(expr, position)) => (Some(expr), position),
            None => (None, 1),
        };

        let mut skip = false;
        if let Some(alias_expr) = alias_expr {
            // An aggregate alias does not go into a GROUP BY or another plain aggregate
            skip = find_in_scope(c.ast, alias_expr, Kind::AggFunc).is_some()
                && (is_group_by
                    || (c.ast.find_ancestor(column, &[Kind::AggFunc]).is_some()
                        && !c
                            .ast
                            .find_ancestor(column, &[Kind::Window, Kind::Select])
                            .is_some_and(|found| c.ast.is(found, Kind::Window))));
            // BigQuery would replace a source name in HAVING with the projection of that name
            if is_having_or_qualify && c.dialect.projection_aliases_shadow_source_names && !skip {
                for found in c
                    .ast
                    .find_all(alias_expr, &[Kind::Column], true)
                    .collect::<Vec<_>>()
                {
                    let first = c.parts(found)?.first().copied();
                    if first.is_some_and(|first| state.projections.contains(c.ast.name(first))) {
                        skip = true;
                        break;
                    }
                }
            }
        }
        let mut prefer_column = matches!(
            precedence,
            AliasPrecedence::Source | AliasPrecedence::MergedSource
        );
        if let Some(table) = table
            && matches!(precedence, AliasPrecedence::GroupedSource)
        {
            prefer_column = c
                .ast
                .find_ancestor(column, &[Kind::AggFunc, Kind::Having])
                .is_some_and(|found| c.ast.is(found, Kind::AggFunc))
                || state
                    .grouped
                    .contains(&(c.ast.name(table).to_owned(), name.clone()));
            // An unexpanded star may group this input: the engine resolves the collision
            if state.group_by_all_has_star && alias_expr.is_some() && !prefer_column {
                continue;
            }
        }

        if let Some(table) = table
            && (alias_expr.is_none() || skip || prefer_column)
        {
            c.ast.set(column, "table", table);
        } else if c.ast.text(column, "table").is_empty()
            && let Some(alias_expr) = alias_expr
            && !skip
        {
            // e.g. SELECT x + 1 AS y FROM read_parquet('f') WHERE y > 1
            if resolver.has_unknown_sources(c)? {
                return Err(SqlglotError::Optimize(format!(
                    "Cannot resolve '{name}' due to missing source schemas"
                )));
            }
            if (c.ast.is(alias_expr, Kind::Literal) || c.ast.is_number(alias_expr))
                && (literal_index || resolve_table)
            {
                if literal_index {
                    let number = c.ast.number(&position.to_string());
                    c.ast.replace(column, number);
                    state.replaced = true;
                }
                continue;
            }
            state.replaced = true;
            let count = |ast: &Ast, node: NodeId| ast.walk(node, true).count();
            if state.max_nodes.is_some() {
                state.size = state.size.saturating_sub(count(c.ast, column));
            }
            let mut spliced = c.ast.paren(alias_expr, true);
            check_limit(c.ast)?;
            c.ast.replace(column, spliced);
            let simplified = unwrap_parens(c.ast, spliced, &c.dialect)?;
            if simplified != spliced {
                c.ast.replace(spliced, simplified);
                spliced = simplified;
            }
            if let Some(max_nodes) = state.max_nodes {
                state.size += count(c.ast, spliced);
                too_large(state.size, max_nodes)?;
            }
            if resolve_table {
                // The unqualified columns of the spliced definition
                for inner in walk_in_scope(c.ast, spliced) {
                    if c.ast.is(inner, Kind::Column)
                        && c.ast.text(inner, "table").is_empty()
                        && let Some(table) = resolver.get_table(c, inner, None)?
                    {
                        c.ast.set(inner, "table", table);
                    }
                }
            }
        }
    }
    Ok(())
}

// py: optimizer/qualify_columns.py::_expand_group_by
fn expand_group_by(c: &mut Context<'_>, scope: ScopeId) -> Res<()> {
    let expression = c.scopes[scope].expression;
    let Some(group) = c.ast.child(expression, "group") else {
        return Ok(());
    };
    if !c.dialect.group_by_positions {
        return Ok(());
    }
    expand_nested_positions(c, scope, group)?;
    let keys = c.nodes(group, "expressions");
    let keys = expand_positional_references(c, scope, &keys, None)?;
    c.ast.set(group, "expressions", Value::from(keys));
    Ok(())
}

/// Numbers inside ROLLUP, CUBE and GROUPING SETS name projections. They are expanded only when
/// the GROUP BY has no columns and every number names a different column projection.
// py: optimizer/qualify_columns.py::_expand_nested_positions
fn expand_nested_positions(c: &mut Context<'_>, scope: ScopeId, group: NodeId) -> Res<()> {
    let expression = c.scopes[scope].expression;
    let ast = &*c.ast;
    let keys: Vec<NodeId> = ast
        .walk_pruned(group, true, |node| !ast.is_any(node, &GROUPING_CONTAINERS))
        .collect();
    if keys.iter().any(|&key| ast.is(key, Kind::Column)) {
        return Ok(());
    }
    let is_number = |node: NodeId| ast.is(node, Kind::Literal) && ast.is_int(node);
    let in_grouping = |node: NodeId| {
        ast[node].parent.is_some_and(|parent| {
            ast.is_any(parent, &[Kind::Rollup, Kind::Cube, Kind::GroupingSets])
                || (ast.is_any(parent, &[Kind::Tuple, Kind::Paren])
                    && ast[parent]
                        .parent
                        .is_some_and(|above| ast.is(above, Kind::GroupingSets)))
        })
    };
    let mut positions = keys
        .iter()
        .filter(|&&key| is_number(key) && ast[key].parent != Some(group))
        .peekable();
    if positions.peek().is_none() || !positions.all(|&position| in_grouping(position)) {
        return Ok(());
    }

    let literals: Vec<NodeId> = keys.iter().copied().filter(|&key| is_number(key)).collect();
    let numbers: HashSet<i64> = literals
        .iter()
        .map(|&key| ast.name(key).parse().unwrap_or(i64::MAX))
        .collect();
    let (low, high) = (
        numbers.iter().copied().min().unwrap_or(0),
        numbers.iter().copied().max().unwrap_or(0),
    );
    let selects = c.selects(expression)?;
    let ast = &*c.ast;
    let high = usize::try_from(high).unwrap_or(usize::MAX);
    if low < 1 || high > selects.len() {
        return Ok(());
    }
    let columns: Vec<NodeId> = selects[..high].iter().map(|&s| ast.unalias(s)).collect();
    if !columns
        .iter()
        .all(|&column| ast.is(column, Kind::Column) && !ast.is_star(column))
    {
        return Ok(());
    }
    let distinct: HashSet<(&str, &str)> = numbers
        .iter()
        .map(|&n| {
            let column = columns[n as usize - 1];
            (ast.text(column, "table"), ast.name(column))
        })
        .collect();
    if distinct.len() < numbers.len() {
        return Ok(());
    }

    // Positions are expanded everywhere or nowhere
    let expanded = expand_positional_references(c, scope, &literals, None)?;
    if expanded
        .iter()
        .zip(&literals)
        .any(|(node, literal)| node == literal)
    {
        return Ok(());
    }
    for (literal, node) in literals.into_iter().zip(expanded) {
        if c.ast[literal].parent != Some(group) {
            c.ast.replace(literal, node);
        }
    }
    Ok(())
}

// py: optimizer/qualify_columns.py::_expand_order_by_and_distinct_on
fn expand_order_by_and_distinct_on(
    c: &mut Context<'_>,
    resolver: &mut Resolver,
    using: &Using,
) -> Res<()> {
    let scope = resolver.scope;
    let expression = c.scopes[scope].expression;
    if !c.ast.is(expression, Kind::Selectable) {
        return Ok(());
    }
    let has_modifier = ["order", "distinct"].iter().any(|key| {
        let Some(clause) = c.ast.child(expression, key) else {
            return false;
        };
        if c.ast.is(clause, Kind::Distinct) {
            c.ast.child(clause, "on").is_some()
        } else {
            true
        }
    });
    if !has_modifier {
        return Ok(());
    }
    let mut counts: HashMap<String, usize> = HashMap::default();
    for name in c.named_selects(expression)? {
        *counts.entry(name).or_default() += 1;
    }
    let alias_names: HashSet<String> = counts
        .into_iter()
        .filter_map(|(name, count)| (count == 1).then_some(name))
        .collect();

    for key in ["order", "distinct"] {
        let Some(clause) = c.ast.child(expression, key) else {
            continue;
        };
        let modifier = match c.ast.is(clause, Kind::Distinct) {
            true => c.ast.child(clause, "on"),
            false => Some(clause),
        };
        let Some(modifier) = modifier else {
            continue;
        };
        let mut modifiers = c.nodes(modifier, "expressions");
        if key == "order" {
            let ordered = modifiers.into_iter();
            modifiers = ordered.filter_map(|o| c.ast.child(o, "this")).collect();
        }

        let expanded = expand_positional_references(c, scope, &modifiers, Some(&alias_names))?;
        for (&original, expanded) in modifiers.iter().zip(expanded) {
            let precedence = column_alias_precedence(c, clause, Some(original));
            let prefer_column = matches!(
                precedence,
                AliasPrecedence::Source | AliasPrecedence::MergedSource
            );
            let found = match prefer_column {
                true => vec![original],
                false => find_all_in_scope(c.ast, original, Kind::AggFunc),
            };
            for node in found {
                for col in find_all_in_scope(c.ast, node, Kind::Column) {
                    if !c.ast.text(col, "table").is_empty() {
                        continue;
                    }
                    let name = c.ast.name(col).to_owned();
                    let tables = using.tables.get(&name).filter(|tables| !tables.is_empty());
                    if prefer_column && let Some(tables) = tables {
                        if matches!(precedence, AliasPrecedence::Source) {
                            let names: Vec<String> = c
                                .scopes
                                .ensure_selected_sources(c.ast, scope)?
                                .0
                                .iter()
                                .map(|(source, _)| source.clone())
                                .collect();
                            for source in names {
                                if !tables.contains(&source)
                                    && resolver
                                        .shared_source_columns(c, &source, false)?
                                        .contains(&name)
                                {
                                    return Err(ambiguous(&name));
                                }
                            }
                        }
                        let replacement = coalesce_columns(c, &name, tables)?;
                        c.ast.replace(col, replacement);
                    } else if let Some(table) = resolver.get_table(c, col, None)? {
                        c.ast.set(col, "table", table);
                        c.ast[col].empty_meta = true;
                        c.ast[col].meta.remove("dot_parts");
                    } else if prefer_column && resolver.all_columns(c)?.contains(&name) {
                        return Err(ambiguous(&name));
                    }
                }
            }
            if original != expanded {
                c.ast.replace(original, expanded);
            }
        }

        if c.ast.get(expression, "group").truthy() {
            let selects: Vec<NodeId> = c
                .selects(expression)?
                .into_iter()
                .filter(|&s| alias_names.contains(c.ast.alias_or_name(s)))
                .collect();
            // An ORDER BY keeps the originals; a DISTINCT ON list is the live one
            if key == "distinct" {
                modifiers = c.nodes(modifier, "expressions");
            }
            for node in modifiers {
                // Ordinals left over name duplicate aliases and stay positional
                if c.ast.is_int(node) {
                    continue;
                }
                let replacement = selects.iter().rev().copied().find(|&s| {
                    c.ast
                        .child(s, "this")
                        .is_some_and(|this| c.ast.eq(this, node))
                });
                let Some(replacement) = replacement else {
                    continue;
                };
                // Equal expressions may spell their paths differently
                let this = c.ast.child(replacement, "this");
                if this.is_some_and(|this| same_dot_parts(c.ast, node, this)) {
                    let name = c.ast.alias_or_name(replacement).to_owned();
                    let column = c.column(&name, None)?;
                    c.ast.replace(node, column);
                }
            }
        }
        c.scopes[scope].clear_column_cache();
    }
    Ok(())
}

fn ambiguous(name: &str) -> SqlglotError {
    SqlglotError::Optimize(format!("Ambiguous column: {name}"))
}

// py: optimizer/qualify_columns.py::_same_dot_parts
fn same_dot_parts(ast: &Ast, left: NodeId, right: NodeId) -> bool {
    let parts = |node: NodeId| Some(ast[node].meta.get("dot_parts")).filter(|p| p.truthy());
    let mut stack = vec![(left, right)];
    while let Some((left, right)) = stack.pop() {
        if parts(left) != parts(right) {
            return false;
        }
        for child in ast.iter_expressions(left) {
            let Some(key) = &ast[child].arg_key else {
                continue;
            };
            let other = match (ast.get(right, key), ast[child].index) {
                (Value::List(items), Some(index)) => items.get(index).and_then(Value::as_node),
                (value, _) => value.as_node(),
            };
            stack.extend(other.map(|other| (child, other)));
        }
    }
    true
}

// py: optimizer/qualify_columns.py::_expand_positional_references
fn expand_positional_references(
    c: &mut Context<'_>,
    scope: ScopeId,
    expressions: &[NodeId],
    alias_names: Option<&HashSet<String>>,
) -> Res<Vec<NodeId>> {
    let mut found = Vec::new();
    let mut ambiguous_projections: Option<HashSet<String>> = None;
    let expression = c.scopes[scope].expression;
    if !c.ast.is(expression, Kind::Selectable) {
        return Ok(found);
    }
    for &node in expressions {
        if !(c.ast.is_int(node) && c.ast.is(node, Kind::Literal)) {
            found.push(node);
            continue;
        }
        let select = select_by_pos(c, expression, node)?;
        if let Some(alias_names) = alias_names {
            let name = c.ast.alias(select).to_owned();
            found.push(match alias_names.contains(&name) {
                true => {
                    let identifier = c.ast.child(select, "alias");
                    let copy = identifier.map(|identifier| c.ast.copy(identifier));
                    let name = copy.map_or(Name::Str(""), Name::Node);
                    c.ast
                        .column(name, [None, None, None], &[], None, false)
                        .map_err(super::scope::expr_error)?
                }
                false => node,
            });
            continue;
        }
        let Some(definition) = c.ast.child(select, "this") else {
            found.push(node);
            continue;
        };
        let mut ambiguous = false;
        if c.dialect.projection_aliases_shadow_source_names {
            // BigQuery cannot tell what a projection name which is also a source name means
            if ambiguous_projections.is_none() {
                let selects = c.selects(expression)?;
                let sources = c.scopes.ensure_selected_sources(c.ast, scope)?;
                ambiguous_projections = Some(
                    selects
                        .iter()
                        .map(|&s| c.ast.alias_or_name(s).to_owned())
                        .filter(|name| sources.contains(name))
                        .collect(),
                );
            }
            let columns = c.ast.find_all(definition, &[Kind::Column], true);
            for column in columns.collect::<Vec<_>>() {
                let first = c.parts(column)?.first().copied();
                ambiguous |= first.is_some_and(|first| {
                    ambiguous_projections
                        .as_ref()
                        .is_some_and(|names| names.contains(c.ast.name(first)))
                });
            }
        }
        let constant = c
            .ast
            .is_any(definition, &[Kind::Literal, Kind::Boolean, Kind::Null]);
        let explodes = c
            .ast
            .find(definition, &[Kind::Explode, Kind::Unnest], true)
            .is_some();
        found.push(
            match constant || c.ast.is_number(definition) || explodes || ambiguous {
                true => node,
                false => c.ast.copy(definition),
            },
        );
    }
    Ok(found)
}

// py: optimizer/qualify_columns.py::_select_by_pos
fn select_by_pos(c: &mut Context<'_>, expression: NodeId, node: NodeId) -> Res<NodeId> {
    let selects = c.selects(expression)?;
    let length = selects.len() as i64;
    let name = c.ast.name(node).to_owned();
    // A negative index counts from the end.
    let index = c.ast.text(node, "this").parse::<i64>().ok();
    let index = index.map(|number| number - 1).and_then(|index| {
        let index = if index < 0 { index + length } else { index };
        usize::try_from(index).ok()
    });
    let Some(&select) = index.and_then(|index| selects.get(index)) else {
        return Err(SqlglotError::Optimize(format!(
            "Unknown output column: {name}"
        )));
    };
    if !c.ast.is(select, Kind::Alias) {
        let sql = node_sql(c, select)?;
        return Err(SqlglotError::Optimize(format!(
            "Cannot resolve positional reference {name} to {sql}"
        )));
    }
    Ok(select)
}

// py: optimizer/qualify_columns.py::_qualify_comprehensions
fn qualify_comprehensions(c: &mut Context<'_>, resolver: &mut Resolver) -> Res<()> {
    let scope = resolver.scope;
    let mut converted = false;
    for comprehension in c.scopes.collected(c.ast, scope).comprehensions.clone() {
        let names: HashSet<String> = ["expression", "position"]
            .iter()
            .filter_map(|key| c.ast.child(comprehension, key))
            .map(|variable| c.ast.name(variable).to_owned())
            .collect();
        for key in ["this", "condition"] {
            let Some(body) = c.ast.child(comprehension, key) else {
                continue;
            };
            for column in find_all_in_scope(c.ast, body, Kind::Column) {
                let parts = c.parts(column)?;
                let Some(&first) = parts.first() else {
                    continue;
                };
                let first = c.ast.name(first).to_owned();
                if !names.contains(&first) {
                    continue;
                }
                // Local table qualified columns go before lambda struct fields
                if let Some(&second) = parts.get(1)
                    && c.scopes
                        .ensure_selected_sources(c.ast, scope)?
                        .contains(&first)
                    && resolver
                        .shared_source_columns(c, &first, false)?
                        .iter()
                        .any(|name| name == c.ast.name(second))
                {
                    continue;
                }
                let dot = c
                    .ast
                    .to_dot(column, false)
                    .map_err(super::scope::expr_error)?;
                c.ast.replace(column, dot);
                converted = true;
            }
        }
    }
    if converted {
        c.scopes[scope].clear_cache();
    }
    Ok(())
}

/// Turns struct and JSON field lookups which were parsed as columns, e.g. "col"."a"."b", into
/// `Dot`s over the qualified column.
// py: optimizer/qualify_columns.py::_convert_columns_to_dots
fn convert_columns_to_dots(
    c: &mut Context<'_>,
    resolver: &mut Resolver,
    prefer_projection_aliases: bool,
) -> Res<()> {
    let scope = resolver.scope;
    let mut converted = false;
    let sources = c.scopes.selected_sources(c.ast, scope)?;
    let semi = c
        .scopes
        .collected(c.ast, scope)
        .semi_anti_join_tables
        .clone();
    let mut alias_roots: HashSet<String> = HashSet::default();
    if prefer_projection_aliases {
        alias_roots = resolver
            .select_aliases(c)?
            .iter()
            .filter(|name| !sources.contains(name) && !semi.contains(*name))
            .cloned()
            .collect();
    }
    if !alias_roots.is_empty() {
        let outers: Vec<ScopeId> = resolver
            .outer_resolvers(c)
            .iter()
            .map(|r| r.scope)
            .collect();
        for outer in outers {
            for (name, _) in &c.scopes.ensure_selected_sources(c.ast, outer)?.0 {
                alias_roots.remove(name);
            }
        }
    }

    let mut join_columns: HashMap<String, Vec<String>> = HashMap::default();
    let mut columns = c.scopes.columns(c.ast, scope)?;
    columns.extend(c.scopes.collected(c.ast, scope).stars.clone());
    for column in columns {
        if c.ast.is(column, Kind::Dot) {
            continue;
        }
        let is_star = c
            .ast
            .child(column, "this")
            .is_some_and(|this| c.ast.is(this, Kind::Star));
        c.ast[column].empty_meta = true;
        let dot_parts = c.ast[column].meta.remove("dot_parts");
        let column_table = c.ast.text(column, "table");
        if column_table.is_empty() {
            continue;
        }
        let db = !c.ast.text(column, "db").is_empty();
        if alias_roots.is_empty() && semi.is_empty() && !db && sources.contains(column_table) {
            continue;
        }
        let column_table = column_table.to_owned();
        let root_part = ["catalog", "db"]
            .iter()
            .map(|key| c.ast.text(column, key))
            .find(|part| !part.is_empty())
            .unwrap_or(&column_table);
        if !column_table.is_empty()
            && !is_star
            && alias_roots.contains(root_part)
            // scope.columns includes the correlated references of child scopes
            && c.scopes.collected_has_column(c.ast, scope, column)
        {
            // The root stays unqualified, so alias expansion can resolve it
            let parts = c.parts(column)?;
            let Some((&alias_root, fields)) = parts.split_first() else {
                continue;
            };
            let mut fields = fields.to_vec();
            let mut path = column;
            while let Some(parent) = c.ast[path].parent
                && c.ast.is(parent, Kind::Dot)
                && let Some(field) = c.ast.child(parent, "expression")
                && c.ast.is(field, Kind::Identifier)
            {
                path = parent;
                fields.push(field);
            }
            let root = make!(c.ast, Kind::Column, this = alias_root);
            let count = fields.len();
            fields.insert(0, root);
            let dot = c.ast.dot_build(&fields).map_err(super::scope::expr_error)?;
            if count > 1 {
                c.ast.set(dot, "subcolumn_depth", count as i64);
            }
            c.ast.replace(path, dot);
            converted = true;
            continue;
        }

        // The resolver which owns the root: 0 is this one, then the outer ones
        let mut root_resolver: Option<usize> = None;
        if !semi.is_empty() && !column_table.is_empty() {
            let root = ["catalog", "db"]
                .iter()
                .find_map(|key| c.ast.child(column, key));
            let root_name = match root {
                Some(root) => c.ast.name(root).to_owned(),
                None => column_table.clone(),
            };
            if semi.contains(&root_name)
                && let Some(join) = c.ast.find_ancestor(column, &[Kind::Join, Kind::Select])
                && c.ast.is(join, Kind::Join)
                && c.ast.is_semi_or_anti_join(join)
                && c.ast.alias_or_name(join) == root_name
            {
                if !join_columns.contains_key(&root_name) {
                    let found = resolver.get_source_columns(c, &root_name, false)?;
                    join_columns.insert(root_name.clone(), found);
                }
                let field = match root {
                    Some(_) => c.parts(column)?.get(1).copied(),
                    None => c.ast.child(column, "this"),
                };
                let source_columns = &join_columns[&root_name];
                let owned = field.is_some_and(|field| {
                    c.ast.is_star(field)
                        || source_columns.is_empty()
                        || source_columns
                            .iter()
                            .any(|n| n == c.ast.name(field) || n == "*")
                });
                if owned {
                    // The join's own columns go first; missing ones fall back to a struct
                    if c.ast.text(column, "db").is_empty() {
                        continue;
                    }
                    root_resolver = Some(0);
                }
            }
        }

        if !db && !is_star && sources.contains(&column_table) && root_resolver.is_none() {
            continue;
        }
        if root_resolver.is_none() && !is_star && db && sources.contains(&column_table) {
            let parts = c.parts(column)?;
            let root = c.ast.name(parts[0]).to_owned();
            let field = parts.get(1).map(|&p| c.ast.name(p).to_owned());
            let mut outers = std::mem::take(resolver.outer_resolvers(c));
            let chain = std::iter::once(&mut *resolver).chain(outers.iter_mut());
            for (i, candidate) in chain.enumerate() {
                if !c
                    .scopes
                    .ensure_selected_sources(c.ast, candidate.scope)?
                    .contains(&root)
                {
                    continue;
                }
                let found = candidate.shared_source_columns(c, &root, false)?;
                if field.as_ref().is_some_and(|field| found.contains(field)) {
                    root_resolver = Some(i);
                }
                break;
            }
            *resolver.outer_resolvers(c) = outers;
        }

        let parent = c.scopes[scope].parent;
        let convert = !column_table.is_empty()
            && (!sources.contains(&column_table) || (is_star && db) || root_resolver.is_some())
            && (root_resolver.is_some()
                || is_star
                || parent.is_none_or(|p| !c.scopes[p].sources.contains(&column_table))
                || !c.scopes.is_correlated_subquery(c.ast, scope)?);
        if !convert {
            continue;
        }

        let parts = c.parts(column)?;
        let Some((&first, rest)) = parts.split_first() else {
            continue;
        };
        let (mut root, mut rest) = (first, rest.to_vec());
        let mut was_qualified = false;
        let mut table: Option<NodeId> = None;

        // A correlated star cannot be deferred
        let mut outers = std::mem::take(resolver.outer_resolvers(c));
        let mut chain: Vec<&mut Resolver> = std::iter::once(&mut *resolver)
            .chain(outers.iter_mut())
            .collect();
        if !is_star {
            let only = chain.swap_remove(root_resolver.unwrap_or(0));
            chain = vec![only];
        }
        for source_resolver in chain {
            let selected_len = {
                let selected = c
                    .scopes
                    .ensure_selected_sources(c.ast, source_resolver.scope)?;
                if c.ast.text(column, "db").is_empty()
                    && selected.contains(c.ast.text(column, "table"))
                {
                    // A star over a table is expanded as it is
                    table = None;
                    break;
                }
                if c.ast.is(root, Kind::Identifier)
                    && (root_resolver.is_some() || selected.contains(c.ast.name(root)))
                {
                    // Already qualified, but the tree still changes
                    table = Some(root);
                    if !rest.is_empty() {
                        root = rest.remove(0);
                    }
                    was_qualified = true;
                    break;
                }
                selected.0.len()
            };
            let name = c.ast.name(root).to_owned();
            if is_star
                && !source_resolver.all_columns(c)?.contains(&name)
                && source_resolver.has_unknown_sources(c)?
            {
                // An unknown source may own the star
                table = None;
                break;
            }
            let identifier = c
                .ast
                .assert_is(root, Kind::Identifier)
                .map_err(super::scope::expr_error)?;
            // A PIVOT sees only its input
            let mut pivoted: Option<String> = None;
            if selected_len > 1
                && !c.scopes.ensure_pivots(c.ast, scope).is_empty()
                && let Some(pivot) = c.ast.find_ancestor(column, &[Kind::Pivot, Kind::Select])
                && c.ast.is(pivot, Kind::Pivot)
                && !c.ast.unpivot(pivot)
                && let Some(parent) = c.ast[pivot].parent
            {
                let name = c.ast.alias_or_name(parent).to_owned();
                let contains = c
                    .scopes
                    .ensure_selected_sources(c.ast, source_resolver.scope)?
                    .contains(&name);
                pivoted = contains.then_some(name);
            }
            table = match pivoted {
                Some(name) => {
                    let mut only = SourceColumns::default();
                    let columns = source_resolver.get_source_columns(c, &name, false)?;
                    only.set(&name, columns);
                    source_resolver.get_table(c, identifier, Some(&only))?
                }
                None => source_resolver.get_table(c, identifier, None)?,
            };
            if table.is_some() {
                break;
            }
        }
        *resolver.outer_resolvers(c) = outers;

        let Some(table) = table else {
            continue;
        };
        converted = true;
        // The column becomes the root of the Dots, so that other scopes' references to it stay
        // in the tree
        let placeholder = make!(c.ast, Kind::Null);
        let mut dots = vec![placeholder];
        dots.extend(rest);
        let dot = c.ast.dot_build(&dots).map_err(super::scope::expr_error)?;
        c.ast.replace(column, dot);
        c.ast.set(column, "catalog", Value::None);
        c.ast.set(column, "db", Value::None);
        c.ast.set(column, "this", root);
        c.ast.set(column, "table", table);
        if dot_parts.truthy() {
            // The column's own parts are not part of the path
            let skip = if was_qualified { 2 } else { 1 };
            let parts = dot_parts.items().iter().skip(skip).cloned().collect();
            c.ast[column]
                .meta
                .insert("dot_parts".into(), Value::List(parts));
        }
        c.ast.replace(placeholder, column);
    }

    if converted {
        // Converted columns are collected again
        c.scopes[scope].clear_cache();
    }
    Ok(())
}

/// Resolves a positional column such as `$1`; true means no further qualification.
// py: optimizer/qualify_columns.py::_qualify_positional_column
fn qualify_positional_column(
    c: &mut Context<'_>,
    resolver: &mut Resolver,
    column: NodeId,
    source: Source,
    source_columns: &[String],
    pivots: &[NodeId],
    allow_partial: bool,
) -> Res<bool> {
    if !c.dialect.supports_positional_column_refs {
        return Ok(false);
    }
    let Some(position) = c
        .ast
        .child(column, "this")
        .filter(|this| c.ast.is(*this, Kind::Parameter))
        .and_then(|this| c.ast.child(this, "this"))
        .filter(|&this| c.ast.is(this, Kind::Literal) && c.ast.is_int(this))
    else {
        return Ok(false);
    };
    let scope = resolver.scope;
    let column_table = c.ast.text(column, "table").to_owned();

    // An exact output alias, else the last operator on the source
    let scope_pivots = c.scopes.pivots(c.ast, scope);
    let exact = scope_pivots
        .iter()
        .copied()
        .find(|&pivot| c.ast.alias(pivot) == column_table);
    let scope_pivot = exact.or_else(|| {
        scope_pivots.iter().rev().copied().find(|&pivot| {
            c.ast[pivot]
                .parent
                .is_some_and(|parent| c.ast.alias_or_name(parent) == column_table)
        })
    });
    if !pivots.is_empty()
        || scope_pivot.is_some()
        || source_columns.is_empty()
        || source_columns.iter().any(|name| name == "*")
    {
        if let Some(pivot) = scope_pivot {
            let name = c.ast.alias(pivot).to_owned();
            let identifier = c.ast.identifier(&name, None);
            c.ast.set(column, "table", identifier);
        }
        return Ok(true);
    }

    let position = c.ast.name(position).parse::<i64>().unwrap_or(i64::MAX);
    let index = usize::try_from(position).ok();
    let (mut alias_columns, mut incomplete) = (0, false);
    if let Source::Table(table) = source {
        alias_columns = c.ast.alias_column_names(table).len();
        let known = c.schema.column_names(c.ast, table, true)?;
        incomplete = known.is_empty() || known.iter().any(|name| name == "*");
    }
    if alias_columns > 0 && index.is_none_or(|i| i > alias_columns) && incomplete {
        return Ok(true);
    }

    let positional = resolver.shared_source_columns(c, &column_table, true)?;
    let Some(index) = index.filter(|&i| (1..=positional.len()).contains(&i)) else {
        if allow_partial {
            return Ok(true);
        }
        return Err(SqlglotError::Optimize(format!(
            "Positional reference ${position} is out of range for source '{column_table}'"
        )));
    };
    let name = positional[index - 1].clone();
    if positional.iter().filter(|other| **other == name).count() > 1 {
        return Ok(true);
    }

    let identifier = match source {
        Source::Scope(child) => {
            let query = c.scopes[child].expression;
            if !c.ast.is(query, Kind::Query) {
                return Ok(true);
            }
            let selection = c.selects(query)?.get(index - 1).copied();
            match selection.and_then(|selection| output_identifier(c.ast, selection)) {
                Some(found) if c.ast.name(found) == name => c.ast.copy(found),
                _ => return Ok(true),
            }
        }
        Source::Table(_) => {
            let identifier = c.ast.identifier(&name, None);
            quote_identifier(c.ast, identifier, &c.dialect, false);
            identifier
        }
    };
    c.ast.set(column, "this", identifier);
    Ok(false)
}

// py: optimizer/qualify_columns.py::_get_outer_column_table
fn outer_column_table(
    c: &mut Context<'_>,
    column: NodeId,
    resolver: &mut Resolver,
) -> Res<Option<NodeId>> {
    let column_name = c.ast.name(column).to_owned();
    let scope = resolver.scope;
    let selected_names = |c: &mut Context<'_>, scope| -> Res<Vec<String>> {
        let sources = c.scopes.ensure_selected_sources(c.ast, scope)?;
        Ok(sources.0.iter().map(|(name, _)| name.clone()).collect())
    };
    let mut shadowing: HashSet<String> = selected_names(c, scope)?.into_iter().collect();

    // Correlated columns can come from a descendant with shadowing aliases
    if !c.scopes.collected_has_column(c.ast, scope, column) {
        let mut inner = None;
        for id in c.scopes.traverse(scope) {
            if c.scopes.collected_has_column(c.ast, id, column) {
                inner = Some(id);
                break;
            }
        }
        while let Some(id) = inner.filter(|id| *id != scope) {
            shadowing.extend(selected_names(c, id)?);
            inner = c.scopes[id].parent;
        }
    }

    let mut current = scope;
    let mut outers = std::mem::take(resolver.outer_resolvers(c));
    let mut result = None;
    for outer in &mut outers {
        let mut source_columns = outer.all_source_columns(c)?.clone();
        // A LATERAL's scope already holds the sources it can reference
        if c.scopes[current].scope_type == ScopeType::Subquery {
            let expression = c.scopes[current].expression;
            if let Some(join) = c.ast.find_ancestor(expression, &[Kind::Join, Kind::Select])
                && c.ast.is(join, Kind::Join)
                && c.ast.find_ancestor(join, &[Kind::Select])
                    == Some(c.scopes[outer.scope].expression)
            {
                source_columns = outer.available_source_columns(c, join, true)?;
            }
            if source_columns
                .0
                .iter()
                .any(|(_, columns)| columns.contains(&column_name))
            {
                let table = outer.get_table(c, column, Some(&source_columns))?;
                // A source in between with the same name would capture the column
                result = table.filter(|&table| !shadowing.contains(c.ast.name(table)));
                break;
            }
        }
        current = outer.scope;
        shadowing.extend(source_columns.0.into_iter().map(|(name, _)| name));
    }
    *resolver.outer_resolvers(c) = outers;
    Ok(result)
}

// py: optimizer/qualify_columns.py::_replace_table_pseudocolumn
fn replace_table_pseudocolumn(c: &mut Context<'_>, scope: ScopeId, column: NodeId) {
    let replacement = pseudocolumn(c.ast, column);
    c.ast[replacement]
        .meta
        .insert("table_pseudocolumn".into(), true);
    c.scopes.replace(c.ast, scope, column, replacement);
}

// py: optimizer/qualify_columns.py::_qualify_columns
fn qualify_scope_columns(
    c: &mut Context<'_>,
    resolver: &mut Resolver,
    allow_partial: bool,
) -> Res<()> {
    let scope = resolver.scope;
    let pseudocolumns = c.dialect.table_pseudocolumns;
    let has_pivots = c.ast.may_hold(Kind::Pivot);
    for column in c.scopes.columns(c.ast, scope)? {
        let is_qualified = !c.ast.text(column, "table").is_empty();
        if is_qualified {
            let column_table = c.ast.text(column, "table").to_owned();
            let source = c.scopes[scope].sources.get(&column_table).copied();
            if let Some(source) = source {
                let pivots = match (has_pivots, source) {
                    (true, Source::Table(table)) => c.nodes(table, "pivots"),
                    _ => Vec::new(),
                };
                if pivots.is_empty() {
                    let source_columns = resolver.shared_source_columns(c, &column_table, false)?;
                    if qualify_positional_column(
                        c,
                        resolver,
                        column,
                        source,
                        &source_columns,
                        &pivots,
                        allow_partial,
                    )? {
                        continue;
                    }
                    let name = c.ast.name(column);
                    if !allow_partial || !pseudocolumns.is_empty() {
                        let is_empty = source_columns.is_empty();
                        let found = if is_empty {
                            false
                        } else if source_columns.len() <= 8 {
                            source_columns.iter().any(|n| n == name || n == "*")
                        } else {
                            resolver.source_contains_in_set(&column_table, &source_columns, name)
                        };
                        if !found {
                            if matches!(source, Source::Table(_))
                                && is_table_pseudocolumn(c.ast, column, pseudocolumns)
                            {
                                replace_table_pseudocolumn(c, scope, column);
                            } else if !is_empty && !allow_partial {
                                return Err(SqlglotError::Optimize(format!(
                                    "Unknown column: {name}"
                                )));
                            }
                        }
                    }
                } else {
                    let mut source_columns =
                        resolver.shared_source_columns(c, &column_table, false)?;
                    if !source_columns.is_empty() && !source_columns.iter().any(|name| name == "*")
                    {
                        // Each operator's input is the output of the one before it
                        for &pivot in &pivots {
                            source_columns =
                                Arc::new(output_columns(c.ast, pivot, &source_columns));
                        }
                    }
                    if qualify_positional_column(
                        c,
                        resolver,
                        column,
                        source,
                        &source_columns,
                        &pivots,
                        allow_partial,
                    )? {
                        continue;
                    }
                    let name = c.ast.name(column);
                    if (!allow_partial || !pseudocolumns.is_empty())
                        && !source_columns.iter().any(|n| n == name || n == "*")
                    {
                        if matches!(source, Source::Table(_))
                            && is_table_pseudocolumn(c.ast, column, pseudocolumns)
                        {
                            replace_table_pseudocolumn(c, scope, column);
                        } else if !source_columns.is_empty() && !allow_partial {
                            return Err(SqlglotError::Optimize(format!("Unknown column: {name}")));
                        }
                    }
                }
            }
            continue;
        }
        if has_pivots {
            let scope_pivots = c.scopes.ensure_pivots(c.ast, scope);
            if let Some(&last) = scope_pivots.last()
                && c.ast.find_ancestor(column, &[Kind::Pivot]).is_none()
            {
                let name = c.ast.name(column);
                if c.dialect.table_aliases_shadow_column_names
                    && scope_pivots.iter().any(|&p| c.ast.alias(p) == name)
                {
                    table_column(c, scope, column);
                    continue;
                }
                // A column under the pivot is named after the pivot's alias
                let alias = c.ast.alias(last).to_owned();
                let identifier = c.ast.identifier(&alias, None);
                c.ast.set(column, "table", identifier);
                continue;
            }
        }
        let name = c.ast.name(column).to_owned();

        // The table can be "": BigQuery's UNNEST has no table alias
        let table = resolver.get_table(c, column, None)?;
        if table.is_none() && binds_past_ambiguity(c, resolver, column)? {
            return Err(SqlglotError::Optimize(format!("Ambiguous column '{name}'")));
        }
        if let Some(table) = table
            && let Some(&Source::Scope(child)) = c.scopes[scope].sources.get(c.ast.name(table))
            && c.scopes.collected_has_column(c.ast, child, column)
        {
            continue;
        }

        if let Some(table) = table {
            c.ast.set(column, "table", table);
        } else if is_table_pseudocolumn(c.ast, column, pseudocolumns)
            && !resolver.all_columns(c)?.contains("*")
        {
            if resolver.all_columns(c)?.contains(&name) {
                return Err(SqlglotError::Optimize(format!("Ambiguous column '{name}'")));
            }
            let (selected_len, first_table) = {
                let selected = c.scopes.ensure_selected_sources(c.ast, scope)?;
                let first = selected
                    .0
                    .iter()
                    .find_map(|(_, (_, source))| match *source {
                        Source::Table(table) => Some(table),
                        Source::Scope(_) => None,
                    });
                (selected.0.len(), first)
            };
            if let Some(source) = first_table {
                // Keeps the binding if joins or subqueries are later merged or reordered
                if c.scopes[scope].scope_type != ScopeType::Root
                    || selected_len > 1
                    || !c.scopes.collected_has_column(c.ast, scope, column)
                {
                    let from = match c.ast.child(source, "alias") {
                        Some(alias) => c.ast.child(alias, "this"),
                        None => c.ast.child(source, "this"),
                    };
                    if let Some(from) = from {
                        let copy = c.ast.copy(from);
                        c.ast.set(column, "table", copy);
                    }
                }
                replace_table_pseudocolumn(c, scope, column);
            }
        } else if c.scopes[scope].can_be_correlated && resolver.has_unknown_sources(c)? {
            return Err(SqlglotError::Optimize(format!(
                "Cannot resolve '{name}' due to missing source schemas"
            )));
        } else if c.dialect.tables_referenceable_as_columns
            && c.parts(column)?.len() == 1
            && c.scopes
                .ensure_selected_sources(c.ast, scope)?
                .contains(&name)
            && !resolver.has_unknown_sources(c)?
        {
            let outer = match c.dialect.outer_columns_shadow_table_aliases {
                true => outer_column_table(c, column, resolver)?,
                false => None,
            };
            match outer {
                Some(outer) => c.ast.set(column, "table", outer),
                // BigQuery and Postgres read a table named as a column as a record
                None => table_column(c, scope, column),
            }
        }
    }

    if c.scopes.ensure_pivots(c.ast, scope).is_empty() {
        return Ok(());
    }
    let pivots = c.scopes.pivots(c.ast, scope);
    // A chain's IN list may name columns which earlier operators produced; that is unambiguous
    // only with one pivoted source
    let single = match (pivots.first(), pivots.last()) {
        (Some(&first), Some(&last)) => c.ast[first].parent == c.ast[last].parent,
        _ => false,
    };
    let pivoted = match pivots.last() {
        Some(&last) if single => c.ast.alias(last).to_owned(),
        _ => String::new(),
    };
    let mut produced: HashSet<String> = HashSet::default();
    let mut available = match c.scopes[scope].sources.contains(&pivoted) {
        true => resolver.get_source_columns(c, &pivoted, false)?,
        false => Vec::new(),
    };
    for pivot in pivots {
        let columns: Vec<NodeId> = c.ast.find_all(pivot, &[Kind::Column], true).collect();
        for column in columns {
            if !c.ast.text(column, "table").is_empty() {
                continue;
            }
            let name = c.ast.name(column).to_owned();
            if resolver.all_columns(c)?.contains(&name) {
                if let Some(table) = resolver.get_table(c, column, None)? {
                    c.ast.set(column, "table", table);
                }
            } else if single && produced.contains(&name) {
                let identifier = c.ast.identifier(&pivoted, None);
                c.ast.set(column, "table", identifier);
            }
        }
        if single {
            available = output_columns(c.ast, pivot, &available);
            produced.extend(available.iter().cloned());
        }
    }
    Ok(())
}

fn output_columns(ast: &Ast, pivot: NodeId, columns: &[String]) -> Vec<String> {
    let columns: Vec<&str> = columns.iter().map(String::as_str).collect();
    let outputs = ast.output_columns(pivot, &columns);
    outputs.into_iter().map(|(name, _)| name).collect()
}

fn table_column(c: &mut Context<'_>, scope: ScopeId, column: NodeId) {
    let this = c.ast.get(column, "this").clone();
    let replacement = make!(c.ast, Kind::TableColumn, this);
    c.scopes.replace(c.ast, scope, column, replacement);
}

// py: optimizer/qualify_columns.py::_expand_struct_stars
fn expand_struct_stars(c: &mut Context<'_>, expression: NodeId) -> Res<Vec<NodeId>> {
    let Some(operand) = c.ast.child(expression, "this") else {
        return Ok(Vec::new());
    };
    let parens = c.dialect.requires_parenthesized_struct_access;
    if parens && !c.ast.is(operand, Kind::Paren) {
        return Ok(Vec::new());
    }
    let mut root = operand;
    while c.ast.is_any(root, &[Kind::Dot, Kind::Paren]) {
        if c.ast.is(root, Kind::Paren) {
            if !parens {
                return Ok(Vec::new());
            }
        } else if !c
            .ast
            .child(root, "expression")
            .is_some_and(|right| c.ast.is(right, Kind::Identifier))
        {
            return Ok(Vec::new());
        }
        match c.ast.child(root, "this") {
            Some(this) => root = this,
            None => return Ok(Vec::new()),
        }
    }
    if !c.ast.is(root, Kind::Column) || !c.ast.is_type(operand, &[DType::STRUCT]) {
        return Ok(Vec::new());
    }
    let Some(struct_type) = c.ast.type_of(operand) else {
        return Ok(Vec::new());
    };
    let mut taken = HashSet::default();
    let mut selections = Vec::new();
    for field in c.nodes(struct_type, "expressions") {
        let identifier = c
            .ast
            .child(field, "this")
            .filter(|this| c.ast.is(*this, Kind::Identifier));
        let (true, Some(identifier)) = (c.ast.is(field, Kind::ColumnDef), identifier) else {
            return Ok(Vec::new());
        };
        if !taken.insert(c.ast.name(field).to_owned()) {
            return Ok(Vec::new());
        }
        let this = c.ast.copy(operand);
        let right = c.ast.copy(identifier);
        let dot = make!(c.ast, Kind::Dot, this, expression = right);
        let name = c.ast.copy(identifier);
        selections.push(alias(c.ast, dot, Name::Node(name), false)?);
    }
    Ok(selections)
}

#[derive(Clone, Copy)]
enum Like {
    Any,
    One,
    Char(char),
}

/// `re.fullmatch` of the pattern, ignoring case. A wildcard does not cross a newline.
fn ilike_matches(pattern: &[Like], name: &str) -> bool {
    let name: Vec<char> = name.chars().collect();
    // The positions of `name` which the pattern so far reaches
    let mut reached = vec![0];
    for &element in pattern {
        let mut next = Vec::new();
        for at in reached {
            match element {
                Like::Any => {
                    let line = name[at..]
                        .iter()
                        .take_while(|&&found| found != '\n')
                        .count();
                    next.extend(at..=at + line);
                }
                Like::One => next.extend(name.get(at).filter(|&&f| f != '\n').map(|_| at + 1)),
                Like::Char(wanted) => {
                    let found = name
                        .get(at)
                        .filter(|f| f.to_lowercase().eq(wanted.to_lowercase()));
                    next.extend(found.map(|_| at + 1));
                }
            }
        }
        next.sort_unstable();
        next.dedup();
        reached = next;
    }
    reached.contains(&name.len())
}

#[derive(Default)]
struct Star {
    tables: Vec<String>,
    except: HashMap<String, HashSet<String>>,
    replace: HashMap<String, Dict<NodeId>>,
    rename: HashMap<String, Dict<NodeId>>,
    ilike: Option<Vec<Like>>,
}

impl Star {
    // py: optimizer/qualify_columns.py::_add_except_columns
    // py: optimizer/qualify_columns.py::_add_replace_columns
    // py: optimizer/qualify_columns.py::_add_rename_columns
    fn add_modifiers(&mut self, c: &Context<'_>, star: NodeId) {
        let mut columns = HashSet::default();
        let mut qualified: HashMap<&str, HashSet<String>> = HashMap::default();
        for excluded in c.nodes(star, "except_") {
            // A qualified exclusion only applies to the source it names
            let table = c.ast.text(excluded, "table");
            if c.ast.is(excluded, Kind::Column) && !table.is_empty() {
                qualified
                    .entry(table)
                    .or_default()
                    .insert(c.ast.name(excluded).to_owned());
            } else {
                columns.insert(c.ast.name(excluded).to_owned());
            }
        }
        for table in &self.tables {
            let mut found = columns.clone();
            found.extend(qualified.get(table.as_str()).into_iter().flatten().cloned());
            if !found.is_empty() {
                self.except.insert(table.clone(), found);
            }
        }

        let mut replace = Dict::default();
        for entry in c.nodes(star, "replace") {
            replace.set(c.ast.alias(entry), entry);
        }
        let mut rename = Dict::default();
        for entry in c.nodes(star, "rename") {
            let this = c.ast.child(entry, "this");
            let alias = c.ast.child(entry, "alias");
            if let (Some(this), Some(alias)) = (this, alias) {
                rename.set(c.ast.name(this), alias);
            }
        }
        for table in &self.tables {
            if !replace.0.is_empty() {
                self.replace.insert(table.clone(), replace.clone());
            }
            if !rename.0.is_empty() {
                self.rename.insert(table.clone(), rename.clone());
            }
        }
    }

    // py: optimizer/qualify_columns.py::_add_ilike_columns
    fn add_ilike(&mut self, c: &Context<'_>, star: NodeId) {
        let Some(ilike) = c.ast.child(star, "ilike") else {
            return;
        };
        let mut pattern = Vec::new();
        let mut chars = c.ast.name(ilike).chars().peekable();
        while let Some(found) = chars.next() {
            pattern.push(match found {
                '\\' if c.dialect.star_ilike_backslash_escape && chars.peek().is_some() => {
                    Like::Char(chars.next().unwrap_or('\\'))
                }
                '%' => Like::Any,
                '_' => Like::One,
                other => Like::Char(other),
            });
        }
        self.ilike = Some(pattern);
    }
}

// py: optimizer/qualify_columns.py::_expand_stars
fn expand_stars(
    c: &mut Context<'_>,
    resolver: &mut Resolver,
    using: &Using,
    annotator: &mut Memory,
    unannotated: &mut Vec<ScopeId>,
) -> Res<()> {
    let scope = resolver.scope;
    if !c.ast.may_hold(Kind::Star) && c.scopes.collected(c.ast, scope).table_columns.is_empty() {
        return Ok(());
    }
    let mut selections = Vec::new();

    if c.dialect.supports_struct_star_expansion {
        for star in c.scopes.collected(c.ast, scope).stars.clone() {
            if !c.ast.is(star, Kind::Dot) {
                continue;
            }
            // The operand's type may come from sources which are not annotated yet
            for other in std::mem::take(unannotated) {
                annotate(c, annotator, |a| a.annotate_scope(other))?;
            }
            if let Some(this) = c.ast.child(star, "this") {
                annotate(c, annotator, |a| a.annotate_expression(this, Some(scope)))?;
            }
        }
    }

    let expression = c.scopes[scope].expression;
    if !c.ast.is(expression, Kind::Selectable) {
        return Ok(());
    }
    if c.ast.is(expression, Kind::Select)
        && !c
            .ast
            .get(expression, "expressions")
            .items()
            .iter()
            .filter_map(Value::as_node)
            .any(|p| c.ast.is_star(p))
    {
        return Ok(());
    }
    for &pivot in c.scopes.ensure_pivots(c.ast, scope) {
        let columns = c.ast.get(pivot, "columns");
        if !c.ast.unpivot(pivot)
            && matches!(columns, Value::List(items) if items.is_empty())
            && c.ast.alias_column_names(pivot).is_empty()
        {
            return Ok(());
        }
    }
    let pseudocolumns = c.dialect.pseudocolumns;

    for projection in c.selects(expression)? {
        let mut star = Star::default();
        let unqualified = c.ast.is(projection, Kind::Star);
        let mut coalesced = HashSet::default();
        // Only a string literal ILIKE pattern can filter the expansion here
        let opaque = |ast: &Ast, node: NodeId| {
            ast.child(node, "ilike")
                .is_some_and(|ilike| !ast.is_string(ilike))
        };

        if unqualified {
            if opaque(c.ast, projection) {
                selections.push(projection);
                continue;
            }
            let sources = c.scopes.ensure_selected_sources(c.ast, scope)?;
            star.tables = sources.0.iter().map(|(name, _)| name.clone()).collect();
            star.add_modifiers(c, projection);
            star.add_ilike(c, projection);
        } else if c.ast.is_star(projection) {
            if c.ast.is(projection, Kind::Column) {
                if let Some(this) = c.ast.child(projection, "this") {
                    if opaque(c.ast, this) {
                        selections.push(projection);
                        continue;
                    }
                    star.tables.push(c.ast.text(projection, "table").to_owned());
                    star.add_modifiers(c, this);
                    star.add_ilike(c, this);
                }
            } else if c.ast.is(projection, Kind::Dot) {
                let fields = match c.dialect.supports_struct_star_expansion {
                    true => expand_struct_stars(c, projection)?,
                    false => Vec::new(),
                };
                if !fields.is_empty()
                    && let Some(found) = c.ast.child(projection, "expression")
                {
                    let excluded: HashSet<String> = c
                        .nodes(found, "except_")
                        .into_iter()
                        .map(|e| c.ast.name(e).to_owned())
                        .collect();
                    let mut replaced = Dict::default();
                    for entry in c.nodes(found, "replace") {
                        replaced.set(c.ast.alias(entry), entry);
                    }
                    for field in fields {
                        let name = c.ast.alias(field);
                        if !excluded.contains(name) {
                            selections.push(replaced.get(name).copied().unwrap_or(field));
                        }
                    }
                    continue;
                }
            }
        }

        if star.tables.is_empty() {
            selections.push(projection);
            continue;
        }

        let start = selections.len();
        // The selections of the USING columns go first, in order
        let mut first: Vec<(&str, Option<NodeId>)> = match unqualified {
            true => using.first.iter().map(|n| (n.as_str(), None)).collect(),
            false => Vec::new(),
        };

        for table in &star.tables {
            let mut source = c.scopes[scope].sources.get(table).copied();
            let mut outer: Option<usize> = None;
            let mut pivots: Option<Vec<NodeId>> = None;
            let mut source_table = table.clone();

            if source.is_none() {
                // The chain's last alias names the result, but the source has the parent's name
                let chain = c.scopes.pivots(c.ast, scope);
                let parent = match (chain.first(), chain.last()) {
                    (Some(&head), Some(&last))
                        if c.ast[head].parent == c.ast[last].parent
                            && c.ast.alias(last) == table =>
                    {
                        c.ast[last].parent
                    }
                    _ => None,
                };
                if let Some(parent) = parent {
                    pivots = Some(chain);
                    source_table = c.ast.alias_or_name(parent).to_owned();
                    source = c.scopes[scope].sources.get(&source_table).copied();
                }
                if source.is_none() {
                    // A correlated star expands an outer source
                    let mut scopes = vec![scope];
                    scopes.extend(resolver.outer_resolvers(c).iter().map(|r| r.scope));
                    let mut unknown = false;
                    for (i, &id) in scopes.iter().enumerate() {
                        source = c.scopes[id].sources.get(table).copied();
                        outer = i.checked_sub(1);
                        if source.is_some() {
                            break;
                        }
                        unknown = match outer {
                            Some(at) => {
                                let mut outers = std::mem::take(resolver.outer_resolvers(c));
                                let found = outers[at].has_unknown_sources(c);
                                *resolver.outer_resolvers(c) = outers;
                                found?
                            }
                            None => resolver.has_unknown_sources(c)?,
                        };
                        if unknown {
                            break;
                        }
                    }
                    if source.is_none() && !unknown {
                        return Err(SqlglotError::Optimize(format!("Unknown table: {table}")));
                    }
                }
                if source.is_none() {
                    // An unknown source may own the star
                    selections.push(projection);
                    break;
                }
            }
            let Some(source) = source else {
                continue;
            };

            let mut columns = match outer {
                Some(at) => {
                    let mut outers = std::mem::take(resolver.outer_resolvers(c));
                    let found = outers[at].get_source_columns(c, &source_table, true);
                    *resolver.outer_resolvers(c) = outers;
                    found?
                }
                None => resolver.get_source_columns(c, &source_table, true)?,
            };
            if columns.is_empty() {
                columns = c.scopes[scope].outer_columns.clone();
            }
            if !pseudocolumns.is_empty() && c.dialect.excludes_pseudocolumns_from_star {
                columns.retain(|name| !pseudocolumns.contains(&name.to_uppercase().as_str()));
            }
            // Duplicate names would make ambiguous projections, so the star stays
            let unique: HashSet<&String> = columns.iter().collect();
            if columns.is_empty()
                || columns.iter().any(|name| name == "*")
                || unique.len() != columns.len()
            {
                return Ok(());
            }

            let excluded = star.except.get(table);
            let renamed = star.rename.get(table);
            let replaced = star.replace.get(table);

            // Quoted source columns keep their case
            let mut quoted_columns: HashSet<String> = HashSet::default();
            if let Source::Scope(child) = source {
                let query = c.scopes[child].expression;
                if c.ast.is(query, Kind::Query) {
                    for select in c.selects(query)? {
                        // py: optimizer/qualify_columns.py::_is_output_identifier_quoted
                        if output_identifier(c.ast, select)
                            .is_some_and(|found| c.ast.get(found, "quoted").truthy())
                        {
                            quoted_columns.insert(c.ast.output_name(select).to_owned());
                        }
                    }
                }
            }

            // The operators belong to one source
            if pivots.is_none() {
                let selected = c.scopes.ensure_selected_sources(c.ast, scope)?;
                let mut node = selected.get(table).map(|&(node, _)| node);
                if node.is_none()
                    && let Source::Table(found) = source
                {
                    // A pivoted CTE reference is registered under the pivot's alias
                    node = Some(found);
                }
                pivots = node.map(|node| c.nodes(node, "pivots"));
            }

            if let Some(pivots) = pivots.filter(|pivots| !pivots.is_empty()) {
                // Each operator consumes the output of the one before it
                let mut pivot_columns = columns.clone();
                for &pivot in &pivots {
                    pivot_columns = output_columns(c.ast, pivot, &pivot_columns);
                    if pivot_columns.is_empty() {
                        let aliases = c.ast.alias_column_names(pivot);
                        pivot_columns = aliases.into_iter().map(str::to_owned).collect();
                    }
                }
                if !pivot_columns.is_empty() {
                    let last = pivots.last().map_or("", |&p| c.ast.alias(p)).to_owned();
                    for name in pivot_columns {
                        if excluded.is_some_and(|excluded| excluded.contains(&name)) {
                            continue;
                        }
                        let table = (!last.is_empty()).then_some(Name::Str(&last));
                        let column = c.column(&name, table)?;
                        selections.push(alias(c.ast, column, Name::Str(&name), false)?);
                    }
                    continue;
                }
            }

            for name in &columns {
                check_limit(c.ast)?;
                if excluded.is_some_and(|excluded| excluded.contains(name))
                    || star
                        .ilike
                        .as_ref()
                        .is_some_and(|pattern| !ilike_matches(pattern, name))
                {
                    continue;
                }
                let using_tables = using
                    .tables
                    .get(name)
                    .filter(|tables| unqualified && tables.contains(table));
                let mut selection = match using_tables {
                    Some(tables) => {
                        if !coalesced.insert(name.clone()) {
                            continue;
                        }
                        let coalesce = coalesce_columns(c, name, tables)?;
                        alias(c.ast, coalesce, Name::Str(name), false)?
                    }
                    None => {
                        // A name the dialect would change must have been quoted
                        let quoted = quoted_columns.contains(name)
                            || (matches!(source, Source::Table(_))
                                && c.dialect.case_sensitive(name));
                        let parts = [Some(Name::Str(table)), None, None];
                        c.ast
                            .column(Name::Str(name), parts, &[], Some(quoted), true)
                            .map_err(super::scope::expr_error)?
                    }
                };
                if let Some(&replacement) = replaced.and_then(|replaced| replaced.get(name)) {
                    selection = replacement;
                }
                if let Some(&new_name) = renamed.and_then(|renamed| renamed.get(name)) {
                    selection = alias(c.ast, selection, Name::Node(new_name), true)?;
                }
                match first.iter_mut().find(|(n, _)| n == name) {
                    Some((_, slot @ None)) => *slot = Some(selection),
                    _ => selections.push(selection),
                }
            }
        }

        let first = first.into_iter().filter_map(|(_, selection)| selection);
        selections.splice(start..start, first);
    }

    // The projections are never replaced with an empty list
    if !selections.is_empty() && c.ast.is(expression, Kind::Select) {
        c.ast
            .set(expression, "expressions", Value::from(selections));
        c.scopes[scope].clear_cache();
    }
    Ok(())
}

// py: optimizer/qualify_columns.py::_output_identifier
fn output_identifier(ast: &Ast, selection: NodeId) -> Option<NodeId> {
    let key = if ast.is(selection, Kind::Alias) {
        "alias"
    } else if ast.is(selection, Kind::Column) {
        "this"
    } else {
        return None;
    };
    ast.child(selection, key)
        .filter(|found| ast.is(*found, Kind::Identifier))
}

// py: dialects/dialect.py::Dialect.quote_identifier
fn quote_identifier(ast: &mut Ast, id: NodeId, dialect: &Dialect, identify: bool) {
    if ast.is(id, Kind::Identifier) {
        let identify = match identify {
            true => Identify::Always,
            false => Identify::Unsafe,
        };
        let quoted = dialect.can_quote(ast, id, identify);
        ast.set(id, "quoted", quoted);
    }
}

/// Quotes all identifiers which need it, or with `identify` every one.
// py: optimizer/qualify_columns.py::quote_identifiers
pub fn quote_identifiers(
    ast: &mut Ast,
    expression: NodeId,
    dialect: &Dialect,
    identify: bool,
) -> NodeId {
    let mut walk = Walk::new(expression, true);
    while let Some(node) = walk.next(ast) {
        quote_identifier(ast, node, dialect, identify);
    }
    expression
}

/// Aliases every output column of the outermost query of `expression`.
// py: optimizer/qualify_columns.py::qualify_outputs
pub fn qualify_outputs(ast: &mut Ast, expression: NodeId, dialect: &Dialect) -> Res<()> {
    let Some((scopes, root)) = build_scope(ast, expression)? else {
        return Ok(());
    };
    let scope = &scopes[root];
    outputs(ast, scope.expression, &scope.outer_columns, dialect)
}

fn qualify_scope_outputs(c: &mut Context<'_>, scope: ScopeId) -> Res<()> {
    let scope = &c.scopes[scope];
    outputs(c.ast, scope.expression, &scope.outer_columns, &c.dialect)
}

fn outputs(
    ast: &mut Ast,
    expression: NodeId,
    outer_columns: &[String],
    dialect: &Dialect,
) -> Res<()> {
    if !ast.is(expression, Kind::Selectable) {
        return Ok(());
    }
    if ast.is(expression, Kind::Select) {
        let items = ast.get(expression, "expressions").items();
        let needs_rewrite = items.iter().enumerate().any(|(i, item)| {
            let Some(selection) = item.as_node() else {
                return false;
            };
            if ast.is(selection, Kind::QueryTransform) {
                return true;
            }
            if outer_columns.get(i).is_some_and(|name| !name.is_empty()) {
                return true;
            }
            if ast.is(selection, Kind::Subquery) {
                ast.output_name(selection).is_empty()
            } else {
                !ast.is_any(selection, &[Kind::Alias, Kind::Aliases]) && !ast.is_star(selection)
            }
        });
        if !needs_rewrite {
            return Ok(());
        }
    }
    let selects = ast.selects(expression).map_err(super::scope::expr_error)?;
    let mut selections = Vec::new();
    for (i, mut selection) in selects.into_iter().enumerate() {
        if ast.is(selection, Kind::QueryTransform) {
            break;
        }
        if ast.is(selection, Kind::Subquery) {
            if ast.output_name(selection).is_empty() {
                let identifier = ast.identifier(&format!("_col_{i}"), None);
                super::normalize_identifiers::normalize_identifier(ast, identifier, dialect);
                selection = make!(ast, Kind::Alias, this = selection, alias = identifier);
            }
        } else if !ast.is_any(selection, &[Kind::Alias, Kind::Aliases]) && !ast.is_star(selection) {
            let unwrapped = ast.unnest(selection);
            let source = if ast.is(unwrapped, Kind::Column) {
                ast.child(unwrapped, "this")
            } else if ast.is(unwrapped, Kind::Dot) {
                ast.child(unwrapped, "expression")
            } else {
                None
            };
            let mut name = ast.output_name(selection).to_owned();
            if name.is_empty() {
                let kind = ast[selection].kind;
                let defaults = dialect.default_projection_names;
                name = match defaults.iter().find(|(k, _)| *k == kind) {
                    Some((_, name)) => (*name).to_owned(),
                    None => format!("_col_{i}"),
                };
            }
            selection = alias(ast, selection, Name::Str(&name), false)?;
            let source = source.filter(|source| ast.is(*source, Kind::Identifier));
            if let Some(identifier) = ast.child(selection, "alias") {
                match source {
                    // The alias copies the spelling of an identifier which is normalized
                    Some(source) => {
                        if ast.get(source, "quoted").truthy() {
                            ast.set(identifier, "quoted", true);
                        }
                    }
                    None => {
                        super::normalize_identifiers::normalize_identifier(
                            ast, identifier, dialect,
                        );
                    }
                }
            }
        }
        if let Some(name) = outer_columns.get(i).filter(|name| !name.is_empty()) {
            let identifier = ast.identifier(name, None);
            ast.set(selection, "alias", identifier);
        }
        selections.push(selection);
    }
    if !selections.is_empty() && ast.is(expression, Kind::Select) {
        ast.set(expression, "expressions", Value::from(selections));
    }
    Ok(())
}

/// Pushes the column names of CTE aliases down into the projections.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::qualify_columns::{
///     pushdown_cte_alias_columns, qualify_outputs, quote_identifiers, validate_qualify_columns,
/// };
/// use ferrosql_core::optimizer::scope::build_scope;
///
/// let dialect = Dialect::get_or_raise("")?;
/// let sql = "WITH t(a) AS (SELECT 1) SELECT t.a FROM t";
/// let (mut ast, root) = dialect.parse_one(sql, Default::default())?;
/// let (mut scopes, scope) = build_scope(&mut ast, root)?.ok_or("no scope")?;
/// let ctes = scopes.collected(&ast, scope).ctes.clone();
/// pushdown_cte_alias_columns(&mut ast, &ctes)?;
/// qualify_outputs(&mut ast, root, &dialect)?;
/// validate_qualify_columns(&mut ast, root, Some(sql))?;
/// quote_identifiers(&mut ast, root, &dialect, false);
/// let sql = dialect.generate(&mut ast, root, Default::default())?;
/// assert_eq!(sql, "WITH t(a) AS (SELECT 1 AS a) SELECT t.a AS a FROM t");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/qualify_columns.py::pushdown_cte_alias_columns
pub fn pushdown_cte_alias_columns(ast: &mut Ast, ctes: &[NodeId]) -> Res<()> {
    for &cte in ctes {
        let Some(query) = ast
            .child(cte, "this")
            .filter(|this| ast.is(*this, Kind::Select))
        else {
            continue;
        };
        if ast.alias_column_names(cte).is_empty() {
            continue;
        }
        let Some(table_alias) = ast.child(cte, "alias") else {
            continue;
        };
        let columns = ast.get(table_alias, "columns").items().to_vec();
        let projections = ast.get(query, "expressions").items().to_vec();
        let mut expressions = Vec::new();
        for (column, projection) in columns.iter().zip(&projections) {
            let (Some(column), Some(mut projection)) = (column.as_node(), projection.as_node())
            else {
                continue;
            };
            if ast.is(projection, Kind::Alias) {
                let copy = ast.copy(column);
                ast.set(projection, "alias", copy);
            } else {
                projection = alias(ast, projection, Name::Node(column), true)?;
            }
            expressions.push(projection);
        }
        ast.set(query, "expressions", Value::from(expressions));
    }
    Ok(())
}
