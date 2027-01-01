//! Rewrites derived tables and table subqueries as deduplicated CTEs.

use super::scope::{Dict, ScopeId, ScopeType, Scopes, Source, build_scope, find_new_name};
use crate::ast::{Ast, Kind, NodeId, Value};
use crate::errors::SqlglotError;
use crate::expressions::Name;

type Res<T> = Result<T, SqlglotError>;

/// Maps nodes to names by structural equality; each key keeps the hash it was inserted with.
struct ExistingCtes(Vec<(u64, NodeId, String)>);

impl ExistingCtes {
    fn find(&mut self, ast: &Ast, key: NodeId) -> Option<&mut String> {
        let hash = ast.hash(key);
        self.0
            .iter_mut()
            .find(|(known, node, _)| *known == hash && ast.eq(*node, key))
            .map(|(_, _, name)| name)
    }

    fn set(&mut self, ast: &Ast, key: NodeId, name: String) {
        match self.find(ast, key) {
            Some(old) => *old = name,
            None => self.0.push((ast.hash(key), key, name)),
        }
    }
}

/// Rewrites derived tables as CTEs, deduplicating them.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::eliminate_subqueries::eliminate_subqueries;
///
/// let dialect = Dialect::get_or_raise("")?;
/// let (mut ast, root) = dialect.parse_one("SELECT a FROM (SELECT * FROM x) AS y", Default::default())?;
/// let root = eliminate_subqueries(&mut ast, root)?;
/// let sql = dialect.generate(&mut ast, root, Default::default())?;
/// assert_eq!(sql, "WITH y AS (SELECT * FROM x) SELECT a FROM y AS y");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/eliminate_subqueries.py::eliminate_subqueries
pub fn eliminate_subqueries(ast: &mut Ast, expression: NodeId) -> Res<NodeId> {
    ferrosql_sql::helper::maybe_grow(|| {
        // It's possible to have subqueries at the root, e.g. (SELECT * FROM x) LIMIT 1
        if ast.is(expression, Kind::Subquery) {
            if let Some(this) = ast.child(expression, "this") {
                eliminate_subqueries(ast, this)?;
            }
            return Ok(expression);
        }
        let Some((mut scopes, root)) = build_scope(ast, expression)? else {
            return Ok(expression);
        };
        // Every alias already used, so that no new CTE takes it
        let mut taken: Dict<()> = Dict::default();
        for &scope in &scopes[root].cte_scopes.clone() {
            if let Some(parent) = ast[scopes[scope].expression].parent {
                taken.set(ast.alias(parent), ());
            }
        }
        for scope in scopes.traverse(root) {
            for (_, source) in &scopes[scope].sources.0 {
                if let Source::Table(table) = source {
                    taken.set(ast.name(*table), ());
                }
            }
            for (table, source) in scopes.table_argument_sources(ast, scope) {
                if source == Source::Table(table) && ast.text(table, "db").is_empty() {
                    taken.set(ast.name(table), ());
                }
            }
        }
        let mut existing = ExistingCtes(Vec::new());
        let root_expression = scopes[root].expression;
        let mut recursive = Some(false);
        if let Some(with) = ast.child(root_expression, "with_") {
            recursive = match ast.get(with, "recursive") {
                Value::Bool(flag) => Some(*flag),
                _ => None,
            };
            for cte in ast.expressions(with).iter().filter_map(Value::as_node) {
                if let Some(this) = ast.child(cte, "this") {
                    existing.set(ast, this, ast.alias(cte).to_owned());
                }
            }
        }
        let mut new_ctes = Vec::new();
        // Derived tables within an existing CTE need to come before it, to keep the DAG order
        for cte_scope in scopes[root].cte_scopes.clone() {
            for scope in scopes.traverse(cte_scope) {
                if scope != cte_scope {
                    new_ctes.extend(eliminate(
                        ast,
                        &mut scopes,
                        scope,
                        &mut existing,
                        &mut taken,
                        &mut recursive,
                    )?);
                }
            }
            new_ctes.extend(ast[scopes[cte_scope].expression].parent);
        }
        let found = &scopes[root];
        let rest: Vec<ScopeId> = [
            &found.set_operation_scopes,
            &found.subquery_scopes,
            &found.table_scopes,
        ]
        .into_iter()
        .flatten()
        .copied()
        .collect();
        for scope in rest {
            for child in scopes.traverse(scope) {
                new_ctes.extend(eliminate(
                    ast,
                    &mut scopes,
                    child,
                    &mut existing,
                    &mut taken,
                    &mut recursive,
                )?);
            }
        }
        if !new_ctes.is_empty() {
            let query = match ast.is(expression, Kind::DDL) {
                true => ast.child(expression, "expression"),
                false => Some(expression),
            };
            // DMLs shouldn't hold the WITH clause: attach it to the root query
            let query = match query.filter(|&query| ast.is(query, Kind::Query)) {
                Some(query) => query,
                None => ast.unnest(root_expression),
            };
            let with = ast.create(Kind::With, [("expressions", new_ctes.into())]);
            if let Some(recursive) = recursive {
                ast.set(with, "recursive", recursive);
            }
            ast.set(query, "with_", with);
        }
        Ok(expression)
    })
}

// py: optimizer/eliminate_subqueries.py::_eliminate
fn eliminate(
    ast: &mut Ast,
    scopes: &mut Scopes,
    scope: ScopeId,
    existing: &mut ExistingCtes,
    taken: &mut Dict<()>,
    recursive: &mut Option<bool>,
) -> Res<Option<NodeId>> {
    match scopes[scope].scope_type {
        ScopeType::DerivedTable => eliminate_derived_table(ast, scopes, scope, existing, taken),
        ScopeType::Cte => eliminate_cte(ast, scopes, scope, existing, taken, recursive),
        _ => Ok(None),
    }
}

// py: optimizer/eliminate_subqueries.py::_eliminate_derived_table
fn eliminate_derived_table(
    ast: &mut Ast,
    scopes: &mut Scopes,
    scope: ScopeId,
    existing: &mut ExistingCtes,
    taken: &mut Dict<()>,
) -> Res<Option<NodeId>> {
    // Neither drop the pivots of a subquery nor eliminate a lateral correlated one
    let parent = scopes[scope].parent;
    if parent.is_some_and(|parent| {
        !scopes.ensure_pivots(ast, parent).is_empty()
            || ast.is(scopes[parent].expression, Kind::Lateral)
    }) {
        return Ok(None);
    }
    // A correlated derived table cannot be hoisted to a top-level CTE.
    let subtree = scopes.traverse(scope);
    for &desc in &subtree {
        for col in scopes.external_columns(ast, desc)? {
            let table = ast.text(col, "table");
            if table.is_empty() {
                continue;
            }
            let in_inner = subtree
                .iter()
                .any(|&d| scopes[d].sources.get(table).is_some());
            if !in_inner {
                let mut outer_bound = false;
                let mut ancestor = scopes[scope].parent;
                while let Some(a) = ancestor {
                    if scopes
                        .ensure_references(ast, a)
                        .iter()
                        .any(|(name, _)| name == table)
                    {
                        outer_bound = true;
                        break;
                    }
                    ancestor = scopes[a].parent;
                }
                if outer_bound {
                    return Ok(None);
                }
            }
        }
    }
    // A wrapper which is the parent scope's root is not one of its derived tables
    let Some(wrapper) = ast[scopes[scope].expression].parent.filter(|wrapper| {
        ast.is(*wrapper, Kind::Subquery)
            && parent.is_some_and(|parent| *wrapper != scopes[parent].expression)
    }) else {
        return Ok(None);
    };
    let to_replace = ast.unwrap_subquery(wrapper);
    let (name, cte) = new_cte(ast, scopes, scope, existing, taken)?;
    let table = ast.table_(Some(Name::Str(&name)), None, None, None, None)?;
    let alias = match ast.alias(to_replace) {
        "" => name.clone(),
        alias => alias.to_owned(),
    };
    let table = ast.alias_(table, Some(Name::Str(&alias)), None, None, true)?;
    let joins = ast.get(to_replace, "joins").clone();
    ast.set(table, "joins", joins);
    ast.replace(to_replace, table);
    Ok(cte)
}

// py: optimizer/eliminate_subqueries.py::_eliminate_cte
fn eliminate_cte(
    ast: &mut Ast,
    scopes: &mut Scopes,
    scope: ScopeId,
    existing: &mut ExistingCtes,
    taken: &mut Dict<()>,
    recursive: &mut Option<bool>,
) -> Res<Option<NodeId>> {
    let Some(parent) = ast[scopes[scope].expression].parent else {
        return Ok(None);
    };
    let (name, cte) = new_cte(ast, scopes, scope, existing, taken)?;
    let with = ast[parent].parent;
    ast.pop(parent);
    if let Some(with) = with {
        if ast.recursive(with) {
            *recursive = Some(true);
        }
        if ast.expressions(with).is_empty() {
            ast.pop(with);
        }
    }
    let outer = scopes[scope].parent;
    for child in outer.map_or_else(Vec::new, |outer| scopes.traverse(outer)) {
        for (argument, source) in scopes.table_argument_sources(ast, child) {
            if source == Source::Scope(scope) {
                let identifier = ast.to_identifier(Name::Str(&name), None, true)?;
                ast.set(argument, "this", identifier);
            }
        }
        let selected = scopes
            .selected_sources(ast, child)?
            .0
            .into_iter()
            .map(|(_, entry)| entry);
        let semi_anti = scopes.semi_anti_sources(ast, child);
        for (table, source) in selected.chain(semi_anti) {
            if source == Source::Scope(scope) {
                let new_table = ast.table_(Some(Name::Str(&name)), None, None, None, None)?;
                let alias = ast.alias_or_name(table).to_owned();
                let alias = Some(Name::Str(&alias));
                let new_table = ast.alias_(new_table, alias, None, None, false)?;
                ast.replace(table, new_table);
            }
        }
    }
    Ok(cte)
}

/// The name of the CTE of `scope`, and the CTE itself unless it duplicates an existing one.
// py: optimizer/eliminate_subqueries.py::_new_cte
fn new_cte(
    ast: &mut Ast,
    scopes: &Scopes,
    scope: ScopeId,
    existing: &mut ExistingCtes,
    taken: &mut Dict<()>,
) -> Res<(String, Option<NodeId>)> {
    let expression = scopes[scope].expression;
    let duplicate = existing
        .find(ast, expression)
        .map(|name| name.clone())
        .filter(|name| !name.is_empty());
    let parent = ast[expression].parent;
    let mut name = parent.map_or("", |parent| ast.alias(parent)).to_owned();
    if name.is_empty() {
        name = find_new_name(taken, "cte");
    }
    if let Some(duplicate) = &duplicate {
        name.clone_from(duplicate);
    } else if taken.contains(&name) {
        name = find_new_name(taken, &name);
    }
    taken.set(&name, ());
    if duplicate.is_some() {
        return Ok((name, None));
    }
    existing.set(ast, expression, name.clone());
    let identifier = ast.to_identifier(Name::Str(&name), None, true)?;
    let alias = ast.create(Kind::TableAlias, [("this", identifier.into())]);
    let args = [("this", expression.into()), ("alias", alias.into())];
    let cte = ast.create(Kind::CTE, args);
    Ok((name, Some(cte)))
}
