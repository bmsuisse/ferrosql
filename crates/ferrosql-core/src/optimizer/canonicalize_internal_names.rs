//! Port of `sqlglot/optimizer/canonicalize_internal_names.py`.

use std::collections::{HashMap, HashSet};

use super::scope::{ScopeId, ScopeType, Scopes, Source, find_all_in_scope, traverse_scope};
use crate::ast::{Ast, Kind, NodeId, Value};
use crate::errors::SqlglotError;
use crate::expressions::Name;
use crate::helper::name_sequence;

type Res<T> = Result<T, SqlglotError>;
type Names = HashMap<String, String>;

/// Python keys these dicts by `id()` of a node or of a scope.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Node(NodeId),
    Scope(ScopeId),
}

#[derive(Default)]
struct State {
    scope_table: HashMap<Key, String>,
    scope_outputs: HashMap<NodeId, Vec<(String, String)>>,
    /// Shared across scopes, so a table referenced from several gets consistent column names.
    table_columns: HashMap<NodeId, Names>,
    /// Shared across UDTF sources, so chained correlated UNNESTs get consistent names.
    udtf_columns: HashMap<NodeId, Names>,
    /// Declarations taken before a correlated reference can rename them.
    udtf_aliases: HashMap<NodeId, HashSet<String>>,
}

/// Rewrites a qualified query to a canonical structural form: base table names, their columns
/// and the output names stay, internal names become `_tN` and `_cN`.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::canonicalize_internal_names::canonicalize_internal_names;
///
/// let dialect = Dialect::get_or_raise("")?;
/// let sql = "SELECT y.c AS c FROM (SELECT x.c AS c FROM x AS x) AS y";
/// let (mut ast, root) = dialect.parse_one(sql, Default::default())?;
/// let root = canonicalize_internal_names(&mut ast, root)?;
/// let sql = dialect.generate(&mut ast, root, Default::default())?;
/// assert_eq!(sql, r#"SELECT "_t1"."_c0" AS c FROM (SELECT "_t0".c AS "_c0" FROM "_t0" AS "_t0") AS "_t1""#);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/canonicalize_internal_names.py::canonicalize_internal_names
pub fn canonicalize_internal_names(ast: &mut Ast, expression: NodeId) -> Res<NodeId> {
    // Non-queries are skipped for now
    if !ast.is(expression, Kind::Query) {
        return Ok(expression);
    }
    // The aliases of the top level output scopes are the query's data contract
    let mut output_scopes = HashSet::new();
    let mut stack = vec![expression];
    while let Some(node) = stack.pop() {
        if ast.is(node, Kind::SetOperation) {
            // Operands aren't guaranteed to be queries
            stack.extend(ast.child(node, "this").map(|this| ast.unnest(this)));
            if ast.get(node, "by_name").truthy() {
                stack.extend(ast.child(node, "expression").map(|e| ast.unnest(e)));
            }
        } else {
            output_scopes.insert(node);
        }
    }

    let mut next_table = name_sequence("_t");
    let mut next_column = name_sequence("_c");
    let mut state = State::default();
    let (mut scopes, order) = traverse_scope(ast, expression)?;

    for scope in order {
        let query = scopes[scope].expression;
        let columns = columns_by_source(ast, &mut scopes, scope)?;
        let table_map = rename_sources(
            ast,
            &mut scopes,
            scope,
            &columns,
            &mut state,
            [&mut next_table, &mut next_column],
        )?;
        rename_pivots(ast, &mut scopes, scope, &columns, &mut next_table);
        rename_tables(ast, &mut scopes, scope, &table_map, &state)?;

        let is_output = output_scopes.contains(&query);
        let outputs = output_names(ast, &scopes, scope, is_output, &mut state, &mut next_column)?;
        // Unqualified alias references (ORDER BY a, HAVING a > 5, ...)
        rename_unqualified(ast, query, &outputs);
        state.scope_outputs.insert(query, outputs);

        if ast.is(query, Kind::SetOperation) && ast.get(query, "by_name").truthy() {
            align_by_name(ast, &scopes, scope, &mut state)?;
        }
    }
    Ok(expression)
}

fn nodes(ast: &Ast, id: NodeId, key: &str) -> Vec<NodeId> {
    let items = ast.get(id, key).items();
    items.iter().filter_map(Value::as_node).collect()
}

// py: optimizer/canonicalize_internal_names.py::_canon
fn canon(ast: &mut Ast, identifier: Option<NodeId>, name: &str) {
    if let Some(identifier) = identifier {
        ast.set(identifier, "this", name);
        ast.set(identifier, "quoted", true);
    }
}

fn lookup<'a>(outputs: &'a [(String, String)], name: &str) -> Option<&'a String> {
    let found = outputs.iter().find(|(key, _)| key == name);
    found.map(|(_, value)| value)
}

fn set_output(outputs: &mut Vec<(String, String)>, name: &str, value: String) {
    match outputs.iter_mut().find(|(key, _)| key == name) {
        Some(entry) => entry.1 = value,
        None => outputs.push((name.to_owned(), value)),
    }
}

/// The column references of a scope, by the source they name.
fn columns_by_source(
    ast: &mut Ast,
    scopes: &mut Scopes,
    scope: ScopeId,
) -> Res<HashMap<String, Vec<NodeId>>> {
    let mut found: HashMap<String, Vec<NodeId>> = HashMap::new();
    for column in scopes.columns(ast, scope)? {
        let table = ast.text(column, "table").to_owned();
        found.entry(table).or_default().push(column);
    }
    let collected = scopes.collected(ast, scope);
    let (table_columns, stars) = (collected.table_columns.clone(), collected.stars.clone());
    for column in table_columns {
        let name = ast.name(column).to_owned();
        found.entry(name).or_default().push(column);
    }
    // Qualified stars (e.g. `t.*`)
    for star in stars {
        if ast.is(star, Kind::Column) && !ast.text(star, "table").is_empty() {
            let table = ast.text(star, "table").to_owned();
            found.entry(table).or_default().push(star);
        }
    }
    Ok(found)
}

/// The column name map of a source: kept in the state, or of this reference only.
enum Map {
    Table(NodeId),
    Udtf(NodeId),
    Local,
}

/// Renames the sources of a scope and the columns which read them. Returns, per source name, the
/// canonical name of the source and the alias of this reference.
fn rename_sources(
    ast: &mut Ast,
    scopes: &mut Scopes,
    scope: ScopeId,
    columns: &HashMap<String, Vec<NodeId>>,
    state: &mut State,
    [next_table, next_column]: [&mut dyn FnMut() -> String; 2],
) -> Res<HashMap<String, (String, String)>> {
    let mut table_map = HashMap::new();
    let mut taken: HashSet<String> = HashSet::new();

    for (source_name, source) in scopes[scope].sources.0.clone() {
        let mut alias_holder = None;
        let mut declared = None;
        let (canon_table, child_output, map, is_base) = match source {
            Source::Table(table) => {
                let name = state
                    .scope_table
                    .entry(Key::Node(table))
                    .or_insert_with(&mut *next_table)
                    .clone();
                (name, Vec::new(), Map::Table(table), true)
            }
            Source::Scope(child) => {
                // By expression, so that a recursive CTE's self reference shares the mapping
                let query = scopes[child].expression;
                let child_output = state.scope_outputs.get(&query).cloned().unwrap_or_default();
                declared = state.udtf_aliases.get(&query).cloned();
                let parent = ast[query].parent;
                if let Some(parent) =
                    parent.filter(|p| ast.is_any(*p, &[Kind::CTE, Kind::Subquery]))
                {
                    alias_holder = Some(parent);
                } else if let Some(cte) = parent
                    .filter(|p| ast.is(*p, Kind::SetOperation))
                    .and_then(|p| ast[p].parent)
                    .filter(|cte| {
                        ast.is(*cte, Kind::CTE)
                            && ast[*cte].parent.is_some_and(|with| {
                                ast.is(with, Kind::With) && ast.get(with, "recursive").truthy()
                            })
                    })
                {
                    alias_holder = Some(cte);
                } else if scopes[child].scope_type == ScopeType::Udtf {
                    alias_holder = Some(query);
                }
                // A UDTF can be a source in several scopes: keep its alias holder
                let is_udtf = alias_holder == Some(query);
                let key = alias_holder.map_or(Key::Scope(child), Key::Node);
                let name = match state.scope_table.get(&key) {
                    Some(name) => {
                        if !is_udtf {
                            alias_holder = None; // already renamed
                        }
                        name.clone()
                    }
                    None => {
                        let name = next_table();
                        state.scope_table.insert(key, name.clone());
                        name
                    }
                };
                let map = match is_udtf {
                    true => Map::Udtf(query),
                    false => Map::Local,
                };
                (name, child_output, map, false)
            }
        };

        let reference = if taken.contains(&canon_table) {
            next_table()
        } else {
            taken.insert(canon_table.clone());
            canon_table.clone()
        };
        table_map.insert(
            source_name.clone(),
            (canon_table.clone(), reference.clone()),
        );

        let mut local = Names::new();
        let name_map = match map {
            Map::Table(table) => state.table_columns.entry(table).or_default(),
            Map::Udtf(query) => state.udtf_columns.entry(query).or_default(),
            Map::Local => &mut local,
        };
        for &column in columns.get(&source_name).map_or(&[][..], Vec::as_slice) {
            // BigQuery whole row struct reference: the identifier is the table alias
            if ast.is(column, Kind::TableColumn) {
                canon(ast, ast.child(column, "this"), &reference);
                continue;
            }
            let old = ast.name(column).to_owned();
            let preserve = is_base
                || declared.as_ref().is_some_and(|declared| {
                    !declared.contains(&old) && lookup(&child_output, &old).is_none()
                });
            let new = name_map
                .entry(old.clone())
                .or_insert_with(|| match preserve {
                    true => old.clone(),
                    false => lookup(&child_output, &old)
                        .filter(|name| !name.is_empty())
                        .cloned()
                        .unwrap_or_else(&mut *next_column),
                });
            // Source defined column names keep their spelling and quoting
            if !preserve {
                canon(ast, ast.child(column, "this"), new);
            }
            canon(ast, ast.child(column, "table"), &reference);
        }

        let Some(holder) = alias_holder else {
            continue;
        };
        if let Some(alias) = ast.child(holder, "alias") {
            let this = ast
                .child(alias, "this")
                .filter(|this| ast.is(*this, Kind::Identifier));
            canon(ast, this, &canon_table);
            rename_alias_columns(ast, alias, name_map)?;
        }
        // UNNEST stores its offset column outside the alias, including under LATERAL.
        let unnest = match ast.is(holder, Kind::Lateral) {
            true => ast.child(holder, "this"),
            false => Some(holder),
        };
        if let Some(unnest) = unnest.filter(|unnest| ast.is(*unnest, Kind::Unnest))
            && let Some(offset) = ast.child(unnest, "offset")
            && ast.is(offset, Kind::Identifier)
            && let Some(name) = name_map.get(ast.name(offset))
        {
            canon(ast, Some(offset), name);
        }
    }
    Ok(table_map)
}

/// Renames the column list of a table alias after `names`.
fn rename_alias_columns(ast: &mut Ast, alias: NodeId, names: &Names) -> Res<()> {
    let columns = match ast.is(alias, Kind::TableAlias) {
        true => nodes(ast, alias, "columns"),
        false => Vec::new(),
    };
    if columns.is_empty() {
        return Ok(());
    }
    let mut renamed = Vec::new();
    for column in columns {
        let name = ast.name(column);
        let name = names.get(name).map_or(name, String::as_str).to_owned();
        let quoted = ast.get(column, "quoted").truthy();
        renamed.push(ast.to_identifier(Name::Str(&name), Some(quoted), true)?);
    }
    ast.set(alias, "columns", renamed);
    Ok(())
}

/// PIVOT output names are bound to the IN literals, so only the alias is canonicalized.
fn rename_pivots(
    ast: &mut Ast,
    scopes: &mut Scopes,
    scope: ScopeId,
    columns: &HashMap<String, Vec<NodeId>>,
    next_table: &mut dyn FnMut() -> String,
) {
    for pivot in scopes.pivots(ast, scope) {
        let Some(identifier) = ast
            .child(pivot, "alias")
            .and_then(|alias| ast.child(alias, "this"))
            .filter(|this| ast.is(*this, Kind::Identifier))
        else {
            continue;
        };
        let Some(found) = columns.get(ast.name(identifier)) else {
            continue;
        };
        let name = next_table();
        canon(ast, Some(identifier), &name);
        for &column in found {
            canon(ast, ast.child(column, "table"), &name);
        }
    }
}

fn rename_tables(
    ast: &mut Ast,
    scopes: &mut Scopes,
    scope: ScopeId,
    table_map: &HashMap<String, (String, String)>,
    state: &State,
) -> Res<()> {
    for table in scopes.collected(ast, scope).tables.clone() {
        let Some((source, reference)) = table_map.get(ast.alias_or_name(table)) else {
            continue;
        };
        // Real tables keep their physical name; CTE references get the source's `_tN`.
        let this = ast
            .child(table, "this")
            .filter(|this| ast.is(*this, Kind::Identifier));
        if !ast.get(table, "db").truthy() {
            canon(ast, this, source);
        }
        if let Some(alias) = ast.child(table, "alias") {
            let this = ast
                .child(alias, "this")
                .filter(|this| ast.is(*this, Kind::Identifier));
            canon(ast, this, reference);
            let names = state.table_columns.get(&table);
            rename_alias_columns(ast, alias, names.unwrap_or(&Names::new()))?;
        }
    }
    Ok(())
}

/// The old and new names of the outputs of a scope, renaming the projections of inner ones.
fn output_names(
    ast: &mut Ast,
    scopes: &Scopes,
    scope: ScopeId,
    is_output: bool,
    state: &mut State,
    next_column: &mut dyn FnMut() -> String,
) -> Res<Vec<(String, String)>> {
    let query = scopes[scope].expression;
    let mut outputs = Vec::new();
    if ast.is(query, Kind::Select) {
        for select in nodes(ast, query, "expressions") {
            // Sets a default name for subquery projections, aliased or not
            if ast.is_any(select, &[Kind::Alias, Kind::Subquery]) && !ast.alias(select).is_empty() {
                let old = ast.alias(select).to_owned();
                let new = match is_output {
                    true => old.clone(),
                    false => {
                        let new = next_column();
                        let identifier = ast.to_identifier(Name::Str(&new), Some(true), true)?;
                        ast.set(select, "alias", identifier);
                        new
                    }
                };
                set_output(&mut outputs, &old, new);
            }
        }
    } else if ast.is(query, Kind::SetOperation)
        && let [left, rest @ ..] = &scopes[scope].set_operation_scopes[..]
    {
        // UNION takes names from the left branch, BY NAME folds in the right ones
        let get = |scope: ScopeId| state.scope_outputs.get(&scopes[scope].expression);
        outputs = get(*left).cloned().unwrap_or_default();
        if ast.get(query, "by_name").truthy()
            && let Some(right) = rest.first().copied().and_then(get)
        {
            for (name, value) in right {
                if lookup(&outputs, name).is_none() {
                    outputs.push((name.clone(), value.clone()));
                }
            }
        }
    } else if ast.is(query, Kind::UDTF) {
        // UNNEST.selects includes the offset. An implicit offset has no declaration.
        let columns = ast.selects(query).map_err(super::scope::expr_error)?;
        let declared = columns
            .into_iter()
            .filter(|&column| ast[column].parent.is_some())
            .map(|column| ast.name(column).to_owned())
            .collect();
        state.udtf_aliases.insert(query, declared);
        if ast.is(query, Kind::Lateral)
            && let Some(this) = ast.child(query, "this")
            && ast.is(this, Kind::Subquery)
        {
            let inner = state.scope_outputs.get(&ast.unnest(this));
            outputs = inner.cloned().unwrap_or_default();
        }
    }
    Ok(outputs)
}

fn rename_unqualified(ast: &mut Ast, query: NodeId, names: &[(String, String)]) {
    for column in find_all_in_scope(ast, query, Kind::Column) {
        if !ast.text(column, "table").is_empty() {
            continue;
        }
        if let Some(name) = lookup(names, ast.name(column)) {
            canon(ast, ast.child(column, "this"), name);
        }
    }
}

/// UNION BY NAME matches branches by alias, so the right branch takes the names of the left.
fn align_by_name(ast: &mut Ast, scopes: &Scopes, scope: ScopeId, state: &mut State) -> Res<()> {
    let [left, right] = scopes[scope].set_operation_scopes[..] else {
        return Err(SqlglotError::Value(
            "not enough values to unpack (expected 2)".to_owned(),
        ));
    };
    let get = |scope: ScopeId| {
        let found = state.scope_outputs.get(&scopes[scope].expression);
        found.cloned().unwrap_or_default()
    };
    let (left_out, right_out) = (get(left), get(right));
    let mut rename: Vec<(String, String)> = Vec::new();
    for (name, left_name) in &left_out {
        if let Some(right_name) = lookup(&right_out, name)
            && !right_name.is_empty()
            && right_name != left_name
        {
            set_output(&mut rename, right_name, left_name.clone());
        }
    }
    let right_query = scopes[right].expression;
    if !rename.is_empty() {
        let mut stack = vec![right_query];
        while let Some(node) = stack.pop() {
            if ast.is(node, Kind::Select) {
                for select in nodes(ast, node, "expressions") {
                    if ast.is(select, Kind::Alias)
                        && let Some(alias) = ast.child(select, "alias")
                        && ast.is(alias, Kind::Identifier)
                        && let Some(name) = lookup(&rename, ast.name(alias))
                    {
                        canon(ast, Some(alias), name);
                    }
                }
            } else if ast.is(node, Kind::SetOperation) {
                for key in ["this", "expression"] {
                    stack.extend(ast.child(node, key).map(|side| ast.unnest(side)));
                }
            } else {
                continue;
            }
            rename_unqualified(ast, node, &rename);
        }
    }
    let renamed = right_out
        .into_iter()
        .map(|(key, value)| {
            let value = lookup(&rename, &value).cloned().unwrap_or(value);
            (key, value)
        })
        .collect();
    state.scope_outputs.insert(right_query, renamed);
    Ok(())
}
