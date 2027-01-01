//! Merges derived tables and single-use CTEs into their outer query.

use ferrosql_sql::ast::nodes;
use ferrosql_sql::trie::{FastMap as HashMap, FastSet as HashSet};

use super::helpers::{has_implicit_grouping, is_implicit_group_by_all, projection_has_aggregate};
use super::optimize_joins::{is_comma, is_followed_by_right_or_full};
use super::scope::{
    Dict, ScopeId, ScopeType, Scopes, Source, expr_error, find_new_name, traverse_scope,
    walk_in_scope,
};
use crate::ast::{Ast, Kind, NodeId};
use crate::errors::SqlglotError;
use crate::expressions::Name;

type Res<T> = Result<T, SqlglotError>;

/// The arguments of `merge_subqueries`, with their defaults.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Never put two table selects into one query.
    pub leave_tables_isolated: bool,
    /// `None` disables the copy budget.
    pub max_copy_factor: Option<usize>,
    pub min_copy_budget: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            leave_tables_isolated: false,
            max_copy_factor: Some(8),
            min_copy_budget: 1000,
        }
    }
}

/// Merging copies an inner projection into every outer reference to it, so the number of copied
/// nodes is capped per statement, relative to its size.
// py: optimizer/merge_subqueries.py::CopyBudget
struct CopyBudget {
    expression: NodeId,
    options: Options,
    remaining: Option<usize>,
}

impl CopyBudget {
    // py: optimizer/merge_subqueries.py::CopyBudget.consume
    fn consume(
        &mut self,
        ast: &mut Ast,
        scopes: &mut Scopes,
        [outer, inner]: [ScopeId; 2],
        alias: &str,
    ) -> Res<bool> {
        let Some(factor) = self.options.max_copy_factor else {
            return Ok(true);
        };
        // Sized on first use, which precedes any merge
        let mut remaining = match self.remaining {
            Some(remaining) => remaining,
            None => {
                let size = ast.walk(self.expression, true).count();
                (factor * size).max(self.options.min_copy_budget)
            }
        };
        self.remaining = Some(remaining);
        let mut references: HashMap<String, usize> = HashMap::default();
        for column in scopes.columns(ast, outer)? {
            if ast.text(column, "table") == alias {
                *references.entry(ast.name(column).to_owned()).or_default() += 1;
            }
        }
        let mut copies = 0;
        for projection in nodes(ast, scopes[inner].expression, "expressions") {
            // The last reference receives the projection itself rather than a copy
            let referenced = references.get(ast.alias_or_name(projection));
            let count = referenced.map_or(0, |count| count - 1);
            if count > 0 {
                for _ in ast.walk(ast.unalias(projection), true) {
                    copies += count;
                    if copies > remaining {
                        return Ok(false);
                    }
                }
            }
        }
        remaining -= copies;
        self.remaining = Some(remaining);
        Ok(true)
    }
}

/// The scopes of one traversal, and the scope of each query.
struct Tree {
    scopes: Scopes,
    order: Vec<ScopeId>,
    lookup: HashMap<NodeId, ScopeId>,
}

impl Tree {
    fn new(ast: &mut Ast, expression: NodeId) -> Res<Self> {
        let (scopes, order) = traverse_scope(ast, expression)?;
        let lookup = order
            .iter()
            .map(|&scope| (scopes[scope].expression, scope))
            .collect();
        Ok(Self {
            scopes,
            order,
            lookup,
        })
    }
}

/// Merges derived tables into the outer query, and CTEs which are selected from only once.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::merge_subqueries::{Options, merge_subqueries};
///
/// let dialect = Dialect::get_or_raise("")?;
/// let sql = "SELECT a FROM (SELECT x.a FROM x) CROSS JOIN y";
/// let (mut ast, root) = dialect.parse_one(sql, Default::default())?;
/// let root = merge_subqueries(&mut ast, root, Options::default())?;
/// let sql = dialect.generate(&mut ast, root, Default::default())?;
/// assert_eq!(sql, "SELECT x.a FROM x CROSS JOIN y");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/merge_subqueries.py::merge_subqueries
pub fn merge_subqueries(ast: &mut Ast, expression: NodeId, options: Options) -> Res<NodeId> {
    let mut tree = Tree::new(ast, expression)?;
    let mut budget = CopyBudget {
        expression,
        options,
        remaining: None,
    };
    // The scope tree is rebuilt only if merging CTEs changed the tree
    if merge_ctes(ast, &mut tree, &mut budget)? {
        tree = Tree::new(ast, expression)?;
    }
    merge_derived_tables(ast, &mut tree, &mut budget)?;
    Ok(expression)
}

// py: optimizer/merge_subqueries.py::merge_ctes
fn merge_ctes(ast: &mut Ast, tree: &mut Tree, budget: &mut CopyBudget) -> Res<bool> {
    type CteSelection = (ScopeId, NodeId, bool);
    // All places where a CTE is selected from, keyed by its scope in the order first seen
    let mut selections: Vec<(ScopeId, Vec<CteSelection>)> = Vec::new();
    let order = std::mem::take(&mut tree.order);
    for &outer in &order {
        let selected = tree
            .scopes
            .ensure_selected_sources(ast, outer)?
            .0
            .iter()
            .map(|(_, (table, source))| (*table, *source, false))
            .collect::<Vec<_>>();
        let arguments = tree
            .scopes
            .table_argument_sources(ast, outer)
            .into_iter()
            .map(|(table, source)| (table, source, false));
        let semi_anti = tree
            .scopes
            .semi_anti_sources(ast, outer)
            .into_iter()
            .map(|(table, source)| (table, source, true));
        for (table, source, semi_anti) in selected.into_iter().chain(arguments).chain(semi_anti) {
            let Source::Scope(inner) = source else {
                continue;
            };
            if tree.scopes[inner].scope_type != ScopeType::Cte {
                continue;
            }
            match selections.iter_mut().find(|(scope, _)| *scope == inner) {
                Some((_, found)) => found.push((outer, table, semi_anti)),
                None => selections.push((inner, vec![(outer, table, semi_anti)])),
            }
        }
    }
    tree.order = order;
    let mut merged = false;
    let mut liftable = HashMap::default();
    for (inner, found) in selections {
        let [(outer, table, false)] = found[..] else {
            continue;
        };
        let kinds = [Kind::From, Kind::Join, Kind::TableArgument];
        let Some(from_or_join) = ast
            .find_ancestor(table, &kinds)
            .filter(|node| ast.is_any(*node, &[Kind::From, Kind::Join]))
        else {
            continue;
        };
        let outer_liftable = match liftable.get(&outer) {
            Some(&known) => known,
            None => {
                let single = budget.options.leave_tables_isolated;
                let known = takes_tables_in_place(ast, &mut tree.scopes, outer, single)?;
                liftable.insert(outer, known);
                known
            }
        };
        if outer_liftable && lift_table(ast, &mut tree.scopes, inner, table) {
            pop_cte(ast, tree.scopes[inner].expression);
            merged = true;
        } else if merge(ast, tree, budget, [outer, inner], from_or_join, table)? {
            pop_cte(ast, tree.scopes[inner].expression);
            tree.scopes[outer].clear_cache();
            merged = true;
        }
    }
    Ok(merged)
}

// py: optimizer/merge_subqueries.py::merge_derived_tables
fn merge_derived_tables(ast: &mut Ast, tree: &mut Tree, budget: &mut CopyBudget) -> Res<()> {
    let order = std::mem::take(&mut tree.order);
    let mut res = Ok(());
    for &outer in &order {
        if tree.scopes.collected(ast, outer).derived_tables.is_empty() {
            continue;
        }
        for subquery in tree.scopes.collected(ast, outer).derived_tables.clone() {
            let Some(from_or_join) = ast.find_ancestor(subquery, &[Kind::From, Kind::Join]) else {
                continue;
            };
            let alias = ast.alias_or_name(subquery).to_owned();
            let Some(&Source::Scope(inner)) = tree.scopes[outer].sources.get(&alias) else {
                if tree.scopes[outer].sources.contains(&alias) {
                    continue;
                }
                res = Err(key_error(&alias));
                break;
            };
            match merge(ast, tree, budget, [outer, inner], from_or_join, subquery) {
                Ok(true) => tree.scopes[outer].clear_cache(),
                Ok(false) => {}
                Err(err) => {
                    res = Err(err);
                    break;
                }
            }
        }
        if res.is_err() {
            break;
        }
    }
    tree.order = order;
    res
}

/// Whether [`lift_table`] may skip `merge`'s checks in `outer`: nothing there can capture a name
/// or pair rows.
fn takes_tables_in_place(
    ast: &mut Ast,
    scopes: &mut Scopes,
    outer: ScopeId,
    isolated: bool,
) -> Res<bool> {
    let select = scopes[outer].expression;
    Ok(ast.is(select, Kind::Select)
        && !ast.is_star(select)
        && scopes.ensure_pivots(ast, outer).is_empty()
        && !(isolated && scopes.ensure_selected_sources(ast, outer)?.0.len() > 1)
        && !walk_in_scope(ast, select).into_iter().any(|node| {
            (node != select && ast.is(node, Kind::Query))
                || (ast.is(node, Kind::Join)
                    && (!ast.join_method(node).is_empty()
                        || ["ASOF", "ANY", "PASTE"]
                            .contains(&ast.text(node, "kind").to_uppercase().as_str())
                        || ast.get(node, "nearest").truthy()))
        }))
}

/// `merge` for a CTE that only projects the columns of one table under the alias it is read by, as
/// `qualify` and `eliminate_subqueries` leave every joined table. No column of the outer query
/// changes, so its scope is not collected again: `merge` does that once per CTE, which is cubic in
/// the length of a `USING` chain.
fn lift_table(ast: &mut Ast, scopes: &mut Scopes, inner: ScopeId, table: NodeId) -> bool {
    let only = |ast: &Ast, node: NodeId, keys: &[&str]| {
        ast[node]
            .args
            .iter()
            .all(|(key, value)| !value.truthy() || keys.contains(&key))
    };
    let query = scopes[inner].expression;
    if !ast.is(table, Kind::Table)
        || !ast.is(query, Kind::Select)
        || !only(ast, table, &["this", "alias"])
        || !only(ast, query, &["expressions", "from_"])
    {
        return false;
    }
    let Some(from) = ast
        .child(query, "from_")
        .and_then(|from| ast.child(from, "this"))
    else {
        return false;
    };
    let alias = ast.alias_or_name(table);
    if !ast.is(from, Kind::Table)
        || !only(ast, from, &["this", "db", "catalog", "alias"])
        || ast.alias_or_name(from) != alias
        || !matches!(scopes[inner].sources.get(alias), Some(Source::Table(_)))
    {
        return false;
    }
    let identity = ast.expressions(query).iter().all(|value| {
        value.as_node().is_some_and(|projection| {
            let column = ast.unalias(projection);
            ast.is(column, Kind::Column)
                && only(ast, column, &["this", "table"])
                && ast.text(column, "table") == alias
                && ast.alias_or_name(projection) == ast.name(column)
        })
    });
    if !identity {
        return false;
    }
    for key in ["this", "db", "catalog", "alias"] {
        if let Some(part) = ast.child(from, key) {
            ast.set(table, key, part);
        }
    }
    ast[table].comments = std::mem::take(&mut ast[from].comments);
    true
}

/// Merges `inner` into `outer` where `source` selects from it, if it can be.
fn merge(
    ast: &mut Ast,
    tree: &mut Tree,
    budget: &mut CopyBudget,
    [outer, inner]: [ScopeId; 2],
    from_or_join: NodeId,
    source: NodeId,
) -> Res<bool> {
    let isolated = budget.options.leave_tables_isolated;
    let alias = ast.alias_or_name(source).to_owned();
    if !mergeable(ast, tree, [outer, inner], isolated, from_or_join, source)?
        || !budget.consume(ast, &mut tree.scopes, [outer, inner], &alias)?
    {
        return Ok(false);
    }
    rename_inner_sources(ast, tree, [outer, inner], &alias)?;
    merge_from(ast, &mut tree.scopes, [outer, inner], source, &alias)?;
    merge_expressions(ast, &mut tree.scopes, [outer, inner], &alias)?;
    merge_order(ast, &mut tree.scopes, [outer, inner], from_or_join)?;
    merge_joins(ast, &mut tree.scopes, [outer, inner], from_or_join)?;
    let select = tree.scopes[outer].expression;
    let inner_select = tree.scopes[inner].expression;
    merge_where(ast, select, inner_select, from_or_join)?;
    merge_hints(ast, select, inner_select);
    Ok(true)
}

fn key_error(key: &str) -> SqlglotError {
    SqlglotError::Value(format!("'{key}'"))
}

// py: optimizer/merge_subqueries.py::_is_numeric_literal
fn is_numeric_literal(ast: &Ast, mut expression: NodeId) -> bool {
    // `canonicalize` may drop a `CAST` later, and a bare number in GROUP BY is positional
    while ast.is_any(expression, &[Kind::Paren, Kind::Neg, Kind::Cast])
        && let Some(this) = ast.child(expression, "this")
    {
        expression = this;
    }
    ast.is_number(expression)
}

/// Whether `column` reads one of `names` from the source `table`.
fn reads(ast: &Ast, column: NodeId, table: &str, names: &HashSet<String>) -> bool {
    ast.text(column, "table") == table && names.contains(ast.name(column))
}

/// What `mergeable` learns about the inner projections.
#[derive(Default)]
struct Projections {
    by_name: Vec<(String, NodeId)>,
    window: HashSet<String>,
    volatile: HashSet<String>,
    number_literal: HashSet<String>,
    column_free: HashSet<String>,
}

/// The query being merged into.
struct Outer<'a> {
    scope: ScopeId,
    select: NodeId,
    inner_name: &'a str,
    from_or_join: NodeId,
    source: NodeId,
}

/// Whether the inner select can be merged into the outer query.
// py: optimizer/merge_subqueries.py::_mergeable
fn mergeable(
    ast: &mut Ast,
    tree: &mut Tree,
    [outer_scope, inner_scope]: [ScopeId; 2],
    leave_tables_isolated: bool,
    from_or_join: NodeId,
    source: NodeId,
) -> Res<bool> {
    let scopes = &mut tree.scopes;
    let inner_select = ast.unnest(scopes[inner_scope].expression);
    let inner_name = ast.alias_or_name(source).to_owned();
    let outer = Outer {
        scope: outer_scope,
        select: scopes[outer_scope].expression,
        inner_name: &inner_name,
        from_or_join,
        source,
    };
    let inner_from = ast.child(inner_select, "from_");
    let joins = nodes(ast, inner_select, "joins");
    let where_ = ast.child(inner_select, "where");
    let unmergable = |ast: &Ast| {
        let allowed = ["expressions", "from_", "joins", "where", "order", "hint"];
        ast[inner_select]
            .args
            .iter()
            .any(|(key, value)| value.truthy() && !allowed.contains(&key))
    };
    if !ast.is(outer.select, Kind::Select)
        || ast.is_star(outer.select)
        || !ast.is(inner_select, Kind::Select)
        || unmergable(ast)
    {
        return Ok(false);
    }
    // A parenthesized join exposes its members, not a single source to lift.
    let Some(inner_from) = inner_from else {
        return Ok(false);
    };
    let sources = &scopes[inner_scope].sources;
    if !sources.contains(ast.alias_or_name(inner_from))
        || joins
            .iter()
            .any(|&join| !sources.contains(ast.alias_or_name(join)))
        || !scopes.ensure_pivots(ast, outer_scope).is_empty()
    {
        return Ok(false);
    }
    // Merging can move filters and projections across row pairing and padding.
    for scope in [outer_scope, inner_scope] {
        let pairing = walk_in_scope(ast, scopes[scope].expression)
            .into_iter()
            .any(|join| {
                ast.is(join, Kind::Join)
                    && (["ASOF", "POSITIONAL"].contains(&ast.join_method(join).as_str())
                        || ["ASOF", "ANY", "PASTE"]
                            .contains(&ast.text(join, "kind").to_uppercase().as_str())
                        || ast.get(join, "nearest").truthy())
            });
        if pairing {
            return Ok(false);
        }
    }
    if leave_tables_isolated && scopes.ensure_selected_sources(ast, outer_scope)?.0.len() > 1 {
        return Ok(false);
    }
    // merge_joins and merge_where's ON placement assume the outer SELECT's join list.
    let is_join = ast.is(from_or_join, Kind::Join);
    if (!joins.is_empty() || (where_.is_some() && is_join))
        && (ast[source].parent != Some(from_or_join)
            || ast[from_or_join].parent != Some(outer.select))
    {
        return Ok(false);
    }
    if is_join
        && (!joins.is_empty()
            || (where_.is_some()
                && (["FULL", "LEFT", "RIGHT"].contains(&ast.side(from_or_join).as_str())
                    || ast.is_semi_or_anti_join(from_or_join)
                    // the filter would turn the comma into a JOIN, which binds tighter
                    || (is_comma(ast, from_or_join)
                        && is_followed_by_right_or_full(ast, from_or_join)))))
    {
        return Ok(false);
    }
    // A comma binds looser than the outer joins: an outer RIGHT or FULL one would regroup the
    // tables, and the `ON` of any would not see the one before the comma
    if !is_join
        && joins.iter().any(|&join| is_comma(ast, join))
        && !nodes(ast, outer.select, "joins")
            .iter()
            .all(|&join| is_comma(ast, join))
    {
        return Ok(false);
    }
    if (ast.get(inner_select, "order").truthy()
        && scopes[outer_scope].scope_type == ScopeType::SetOperation)
        || nodes(ast, inner_select, "expressions")
            .first()
            .is_some_and(|&first| ast.is(first, Kind::QueryTransform))
    {
        return Ok(false);
    }

    // A window without ORDER BY reads the rows in the subquery's order.
    let unordered_window = |ast: &Ast| {
        walk_in_scope(ast, outer.select)
            .into_iter()
            .any(|node| ast.is(node, Kind::Window) && !ast.get(node, "order").truthy())
    };
    if ast.get(inner_select, "order").truthy() && unordered_window(ast) {
        return Ok(false);
    }

    // A merged WHERE or join would change what a window in the inner ORDER BY ranks.
    if (ast.get(outer.select, "where").truthy() || ast.get(outer.select, "joins").truthy())
        && ast
            .child(inner_select, "order")
            .is_some_and(|order| ast.find(order, &[Kind::Window], true).is_some())
    {
        return Ok(false);
    }

    let mut projections = Projections::default();
    let barred = [
        Kind::AggFunc,
        Kind::Select,
        Kind::Anonymous,
        Kind::UDTF,
        Kind::ExplodingGenerateSeries,
    ];
    for projection in ast.selects(inner_select).map_err(expr_error)? {
        let name = ast.alias_or_name(projection).to_owned();
        match projections.by_name.iter_mut().find(|(k, _)| *k == name) {
            Some(entry) => entry.1 = projection,
            None => projections.by_name.push((name.clone(), projection)),
        }
        if is_numeric_literal(ast, ast.unalias(projection)) {
            projections.number_literal.insert(name.clone());
        }
        let mut has_column = false;
        for node in ast.walk(projection, true) {
            if ast.is_any(node, &barred) {
                return Ok(false);
            }
            if ast.is(node, Kind::Window) {
                projections.window.insert(name.clone());
            } else if ast.is_any(node, &[Kind::Rand, Kind::Randn, Kind::Uuid]) {
                projections.volatile.insert(name.clone());
            }
            has_column |= ast.is(node, Kind::Column);
        }
        if !has_column {
            projections.column_free.insert(name);
        }
    }

    if !projections.volatile.is_empty() {
        let mut seen = HashSet::default();
        for column in scopes.source_columns(ast, outer_scope, &inner_name)? {
            let name = ast.name(column);
            if projections.volatile.contains(name) {
                let boundary = ast.find_ancestor(column, &[Kind::Lambda, Kind::Select]);
                if seen.contains(name) || boundary != Some(outer.select) {
                    return Ok(false);
                }
                seen.insert(name.to_owned());
            }
        }
        // Even one reference may be evaluated repeatedly if the outer query multiplies rows.
        if !seen.is_empty() {
            let multiplies = walk_in_scope(ast, outer.select)
                .into_iter()
                .any(|node| ast.is_any(node, &[Kind::Join, Kind::Lateral]));
            let returning = [Kind::Anonymous, Kind::UDTF, Kind::ExplodingGenerateSeries];
            let generates = ast
                .selects(outer.select)
                .map_err(expr_error)?
                .into_iter()
                .any(|select| {
                    walk_in_scope(ast, select)
                        .into_iter()
                        .any(|node| ast.is_any(node, &returning))
                });
            if multiplies || generates {
                return Ok(false);
            }
        }
    }

    let external = scopes.external_columns(ast, inner_scope)?;
    let external_sources: HashSet<String> = external
        .iter()
        .map(|&column| ast.text(column, "table").to_owned())
        .collect();
    if !external_sources.is_empty() {
        // Ancestor sources cannot be renamed here, so skip merges that would capture them.
        if scopes
            .references(ast, outer_scope)
            .iter()
            .any(|(name, _)| *name != inner_name && external_sources.contains(name))
        {
            return Ok(false);
        }
        let outer_columns = scopes.source_columns(ast, outer_scope, &inner_name)?;
        for (name, projection) in &projections.by_name {
            let used: Vec<String> = ast
                .find_all(*projection, &[Kind::Column], true)
                .map(|column| ast.text(column, "table"))
                .filter(|table| external_sources.contains(*table))
                .map(str::to_owned)
                .collect();
            if used.is_empty() {
                continue;
            }
            let columns: Vec<NodeId> = outer_columns
                .iter()
                .copied()
                .filter(|&column| ast.name(column) == name)
                .collect();
            let nested = nested_source_names(ast, scopes, outer_scope, &columns, &tree.lookup);
            if used.iter().any(|table| nested.contains(table)) {
                return Ok(false);
            }
        }
    }

    Ok(
        !constant_projection_empties_group_by_all(ast, &outer, &projections.column_free)?
            && !joins_on_inner_join(ast, scopes, &outer, inner_scope, &projections)?
            && !window_projection_blocks_merge(ast, scopes, &outer, &projections.window)?
            && !literal_group_unmergeable(ast, &outer, &projections.number_literal)?
            && !literal_in_order_by(ast, &outer, &projections.column_free)
            && !outer_join_blocks_merge(ast, scopes, &outer, inner_scope, &projections)?
            && !(scopes[inner_scope].scope_type == ScopeType::Cte
                && is_recursive(ast, &outer, scopes[inner_scope].expression)),
    )
}

/// GROUP BY ALL infers its keys from the SELECT list, but engines drop column free items.
// py: optimizer/merge_subqueries.py::_constant_projection_empties_group_by_all
fn constant_projection_empties_group_by_all(
    ast: &mut Ast,
    outer: &Outer<'_>,
    column_free: &HashSet<String>,
) -> Res<bool> {
    if column_free.is_empty() || !is_implicit_group_by_all(ast, outer.select) {
        return Ok(false);
    }
    let windows = nodes(ast, outer.select, "windows");
    for select in ast.selects(outer.select).map_err(expr_error)? {
        if projection_has_aggregate(ast, select, &windows, None) {
            continue;
        }
        let kept = walk_in_scope(ast, select).into_iter().any(|column| {
            ast.is(column, Kind::Column) && !reads(ast, column, outer.inner_name, column_free)
        });
        if kept {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A window function's result depends on the full row set it sees.
// py: optimizer/merge_subqueries.py::_window_projection_blocks_merge
fn window_projection_blocks_merge(
    ast: &mut Ast,
    scopes: &mut Scopes,
    outer: &Outer<'_>,
    window: &HashSet<String>,
) -> Res<bool> {
    if window.is_empty() {
        return Ok(false);
    }
    if ast.get(outer.select, "where").truthy()
        || ast.get(outer.select, "joins").truthy()
        || ast.get(outer.select, "laterals").truthy()
        || has_implicit_grouping(ast, outer.select)
    {
        return Ok(true);
    }
    let kinds = [
        Kind::Query,
        Kind::Group,
        Kind::Order,
        Kind::Having,
        Kind::AggFunc,
        Kind::Window,
    ];
    Ok(scopes.columns(ast, outer.scope)?.into_iter().any(|column| {
        reads(ast, column, outer.inner_name, window)
            && ast.find_ancestor(column, &kinds) != Some(outer.select)
    }))
}

/// A numeric literal projection referenced in GROUP BY can't be inlined, unless each reference
/// is a top level item which can become the ordinal of the outer projection.
// py: optimizer/merge_subqueries.py::_literal_group_unmergeable
fn literal_group_unmergeable(
    ast: &mut Ast,
    outer: &Outer<'_>,
    number_literal: &HashSet<String>,
) -> Res<bool> {
    let Some(group) = ast.child(outer.select, "group") else {
        return Ok(false);
    };
    if number_literal.is_empty() {
        return Ok(false);
    }
    let top_level: Vec<NodeId> = nodes(ast, group, "expressions")
        .into_iter()
        .map(|key| ast.unnest(key))
        .collect();
    let mut grouped = HashSet::default();
    for column in ast.find_all(group, &[Kind::Column], true) {
        if !reads(ast, column, outer.inner_name, number_literal) {
            continue;
        }
        if !top_level.contains(&column) {
            return Ok(true);
        }
        grouped.insert(ast.name(column).to_owned());
    }
    if grouped.is_empty() {
        return Ok(false);
    }
    let mut projected = HashSet::default();
    for select in ast.selects(outer.select).map_err(expr_error)? {
        let column = ast.unalias(select);
        if ast.is(column, Kind::Column) && ast.text(column, "table") == outer.inner_name {
            projected.insert(ast.name(column).to_owned());
        }
    }
    Ok(!grouped.is_subset(&projected))
}

/// All columns from the inner select in the ON clause must be from its first FROM table.
// py: optimizer/merge_subqueries.py::_outer_select_joins_on_inner_select_join
fn joins_on_inner_join(
    ast: &mut Ast,
    scopes: &Scopes,
    outer: &Outer<'_>,
    inner_scope: ScopeId,
    projections: &Projections,
) -> Res<bool> {
    if !ast.is(outer.from_or_join, Kind::Join) {
        return Ok(false);
    }
    let Some(on) = ast.child(outer.from_or_join, "on") else {
        return Ok(false);
    };
    let selections: Vec<String> = walk_in_scope(ast, on)
        .into_iter()
        .filter(|&column| {
            ast.is(column, Kind::Column) && ast.text(column, "table") == outer.inner_name
        })
        .map(|column| ast.name(column).to_owned())
        .collect();
    let Some(inner_from) = ast.child(scopes[inner_scope].expression, "from_") else {
        return Ok(false);
    };
    let inner_table = ast.alias_or_name(inner_from).to_owned();
    for selection in selections {
        let projection = projections.by_name.iter().find(|(k, _)| *k == selection);
        let &(_, projection) = projection.ok_or_else(|| key_error(&selection))?;
        if ast
            .find_all(projection, &[Kind::Column], true)
            .any(|column| ast.text(column, "table") != inner_table)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

// py: optimizer/merge_subqueries.py::_is_recursive
fn is_recursive(ast: &Ast, outer: &Outer<'_>, inner: NodeId) -> bool {
    let cte = ast[inner].parent;
    ast.ancestors(outer.select).any(|node| Some(node) == cte)
}

/// A constant under a bare ORDER BY key would be positional, or a literal DuckDB refuses.
// py: optimizer/merge_subqueries.py::_literal_in_order_by
fn literal_in_order_by(ast: &Ast, outer: &Outer<'_>, constants: &HashSet<String>) -> bool {
    let Some(order) = ast.child(outer.select, "order") else {
        return false;
    };
    nodes(ast, order, "expressions").into_iter().any(|ordered| {
        ast.child(ordered, "this").is_some_and(|this| {
            let mut key = ast.unnest(this);
            // DuckDB reads `-(1)` as the position -1
            while let Some(inner) = ast
                .child(key, "this")
                .filter(|_| ast.is_any(key, &[Kind::Neg, Kind::Collate]))
            {
                key = ast.unnest(inner);
            }
            ast.is(key, Kind::Column) && reads(ast, key, outer.inner_name, constants)
        })
    })
}

/// Whether the projection is NULL when all inner sources are NULL, conservatively.
// py: optimizer/merge_subqueries.py::_is_null_propagating
fn is_null_propagating(ast: &Ast, expression: NodeId, inner_sources: &[String]) -> bool {
    // Binary classes which are opaque to the check
    let exceptions = [
        Kind::Func,
        Kind::Is,
        Kind::NullSafeEQ,
        Kind::NullSafeNEQ,
        Kind::Match,
        Kind::DPipe,
        Kind::NestedJSONSelect,
        Kind::Operator,
        Kind::PropertyEQ,
        Kind::Kwarg,
    ];
    let mut stack = vec![expression];
    while let Some(node) = stack.pop() {
        let node = ast.unnest(ast.unalias(node));
        if ast.is(node, Kind::Null)
            || (ast.is(node, Kind::Column)
                && inner_sources.iter().any(|s| s == ast.text(node, "table")))
        {
            return true;
        }
        if ast.is(node, Kind::Dot) {
            if ast
                .child(node, "expression")
                .is_some_and(|field| ast.is(field, Kind::Identifier))
            {
                stack.extend(ast.child(node, "this"));
            }
        } else if ast.is_any(node, &[Kind::Cast, Kind::Unary]) {
            stack.extend(ast.child(node, "this"));
        } else if ast.is(node, Kind::Binary) && !ast.is_any(node, &exceptions) {
            let left = ast.child(node, "this");
            let right = ast.child(node, "expression");
            let quantified = [left, right]
                .into_iter()
                .flatten()
                .any(|side| ast.is_any(side, &[Kind::Any, Kind::All]));
            if !quantified {
                stack.extend(right);
                stack.extend(left);
            }
        }
    }
    false
}

// py: optimizer/merge_subqueries.py::_outer_join_blocks_merge
fn outer_join_blocks_merge(
    ast: &mut Ast,
    scopes: &mut Scopes,
    outer: &Outer<'_>,
    inner_scope: ScopeId,
    projections: &Projections,
) -> Res<bool> {
    let right = |ast: &Ast, join: &NodeId| ["RIGHT", "FULL"].contains(&ast.side(*join).as_str());
    let mut node = outer.source;
    let mut joins = nodes(ast, node, "joins");
    loop {
        if (ast.is(node, Kind::Join) && ["LEFT", "FULL"].contains(&ast.side(node).as_str()))
            || joins.iter().any(|join| right(ast, join))
        {
            break;
        }
        let Some(parent) = ast[node].parent.filter(|_| node != outer.select) else {
            return Ok(false);
        };
        // Include later joins and enclosing parenthesized joins that null-extend this source.
        let start = match ast[node].index {
            Some(index) if ast[node].arg_key.as_deref() == Some("joins") => index + 1,
            _ => 0,
        };
        joins = nodes(ast, parent, "joins");
        joins.drain(..start.min(joins.len()));
        node = parent;
    }
    // Merging applies the filter too late if it lands in the enclosing ON or the outer WHERE
    let inner_select = ast.unnest(scopes[inner_scope].expression);
    if let Some(where_) = ast.child(inner_select, "where")
        && (node == outer.source
            || ast.is(outer.from_or_join, Kind::From)
            || !scopes.ensure_external_columns(ast, inner_scope)?.is_empty()
            || ast.find(where_, &[Kind::Query], true).is_some())
    {
        return Ok(true);
    }
    let referenced: HashSet<String> = scopes
        .columns(ast, outer.scope)?
        .into_iter()
        .filter(|&column| ast.text(column, "table") == outer.inner_name)
        .map(|column| ast.name(column).to_owned())
        .collect();
    let inner_sources: Vec<String> = scopes
        .selected_sources(ast, inner_scope)?
        .0
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    Ok(projections.by_name.iter().any(|(name, projection)| {
        referenced.contains(name) && !is_null_propagating(ast, *projection, &inner_sources)
    }))
}

// py: optimizer/merge_subqueries.py::_nested_source_names
fn nested_source_names(
    ast: &mut Ast,
    scopes: &mut Scopes,
    scope: ScopeId,
    columns: &[NodeId],
    lookup: &HashMap<NodeId, ScopeId>,
) -> HashSet<String> {
    let mut names = HashSet::default();
    let mut seen: HashSet<NodeId> = [scopes[scope].expression].into_iter().collect();
    for &column in columns {
        if scopes.collected(ast, scope).column_index.contains(&column) {
            continue;
        }
        // Only scopes on a reference's path can capture it. Shared paths are visited once.
        let mut node = ast[column].parent;
        while let Some(at) = node.filter(|at| !seen.contains(at)) {
            seen.insert(at);
            if let Some(&nested) = lookup.get(&at) {
                let references = scopes.references(ast, nested);
                names.extend(references.into_iter().map(|(name, _)| name));
            }
            node = ast[at].parent;
        }
    }
    names
}

/// Renames any sources in the inner query that conflict with names in the outer query.
// py: optimizer/merge_subqueries.py::_rename_inner_sources
fn rename_inner_sources(
    ast: &mut Ast,
    tree: &mut Tree,
    [outer, inner]: [ScopeId; 2],
    alias: &str,
) -> Res<()> {
    let scopes = &mut tree.scopes;
    let inner_refs = scopes.references(ast, inner);
    let mut outer_taken: HashSet<String> = scopes
        .references(ast, outer)
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| name != alias)
        .collect();
    let external = scopes.external_columns(ast, outer)?;
    outer_taken.extend(external.iter().map(|&c| ast.text(c, "table").to_owned()));
    let columns = scopes.source_columns(ast, outer, alias)?;
    outer_taken.extend(nested_source_names(
        ast,
        scopes,
        outer,
        &columns,
        &tree.lookup,
    ));

    let mut conflicts: Vec<&str> = Vec::new();
    for (name, _) in &inner_refs {
        if outer_taken.contains(name.as_str()) && !conflicts.contains(&name.as_str()) {
            conflicts.push(name.as_str());
        }
    }
    if conflicts.is_empty() {
        return Ok(());
    }
    let is_conflict = |name: &str| conflicts.contains(&name);

    let mut taken: Dict<()> = Dict::default();
    let references = scopes.references(ast, inner);
    let external = scopes.external_columns(ast, inner)?;
    for name in outer_taken
        .iter()
        .map(String::as_str)
        .chain(references.iter().map(|(name, _)| name.as_str()))
        .chain(external.iter().map(|&column| ast.text(column, "table")))
    {
        taken.set(name, ());
    }
    let mut table_columns = Vec::new();
    for scope in scopes.traverse(inner) {
        for column in scopes.collected(ast, scope).table_columns.clone() {
            if is_conflict(ast.name(column)) {
                let nested = nested_source_names(ast, scopes, inner, &[column], &tree.lookup);
                if !nested.contains(ast.name(column)) {
                    table_columns.push(column);
                }
            }
        }
    }
    let mut columns: Vec<NodeId> = scopes
        .columns(ast, inner)?
        .into_iter()
        .filter(|&column| is_conflict(ast.text(column, "table")))
        .collect();
    columns.extend(&table_columns);
    for name in nested_source_names(ast, scopes, inner, &columns, &tree.lookup) {
        taken.set(&name, ());
    }

    for conflict in conflicts {
        let new_name = find_new_name(&taken, conflict);
        taken.set(&new_name, ());

        let source = inner_refs
            .iter()
            .find(|(name, _)| name == conflict)
            .map(|&(_, node)| node)
            .ok_or_else(|| key_error(conflict))?;
        let holder = ast[source]
            .parent
            .filter(|parent| ast.is(*parent, Kind::Subquery))
            .unwrap_or(source);
        let table_alias = match ast.child(holder, "alias") {
            Some(table_alias) => table_alias,
            None => ast.create(Kind::TableAlias, []),
        };
        let identifier = identifier(ast, &new_name)?;
        ast.set(table_alias, "this", identifier);
        ast.set(holder, "alias", table_alias);

        for hint in scopes.collected(ast, inner).join_hints.clone() {
            rename_tables(ast, hint, conflict, &new_name)?;
        }
        for column in scopes.source_columns(ast, inner, conflict)? {
            let identifier = self::identifier(ast, &new_name)?;
            ast.set(column, "table", identifier);
        }
        for &column in &table_columns {
            if ast.name(column) == conflict {
                let identifier = self::identifier(ast, &new_name)?;
                ast.set(column, "this", identifier);
            }
        }
        scopes[inner].rename_source(conflict, &new_name);
    }
    Ok(())
}

fn identifier(ast: &mut Ast, name: &str) -> Res<NodeId> {
    Ok(ast.to_identifier(Name::Str(name), None, true)?)
}

/// Renames the tables of a join hint which are called `old`.
fn rename_tables(ast: &mut Ast, hint: NodeId, old: &str, new: &str) -> Res<()> {
    let tables: Vec<NodeId> = ast.find_all(hint, &[Kind::Table], true).collect();
    for table in tables {
        if ast.alias_or_name(table) == old {
            let identifier = identifier(ast, new)?;
            ast.set(table, "this", identifier);
        }
    }
    Ok(())
}

// py: optimizer/merge_subqueries.py::_merge_from
fn merge_from(
    ast: &mut Ast,
    scopes: &mut Scopes,
    [outer, inner]: [ScopeId; 2],
    node_to_replace: NodeId,
    alias: &str,
) -> Res<()> {
    let subquery = ast
        .child(scopes[inner].expression, "from_")
        .and_then(|from| ast.child(from, "this"))
        .ok_or_else(|| key_error("from_"))?;
    let joins = ast.get(node_to_replace, "joins").clone();
    ast.set(subquery, "joins", joins);
    ast.replace(node_to_replace, subquery);
    let replaced = ast.alias_or_name(node_to_replace).to_owned();
    let name = ast.alias_or_name(subquery).to_owned();
    for hint in scopes.collected(ast, outer).join_hints.clone() {
        rename_tables(ast, hint, &replaced, &name)?;
    }
    scopes[outer].remove_source(alias);
    let &source = scopes[inner]
        .sources
        .get(&name)
        .ok_or_else(|| key_error(&name))?;
    scopes[outer].add_source(&name, source);
    Ok(())
}

// py: optimizer/merge_subqueries.py::_merge_joins
fn merge_joins(
    ast: &mut Ast,
    scopes: &mut Scopes,
    [outer, inner]: [ScopeId; 2],
    from_or_join: NodeId,
) -> Res<()> {
    let joins = nodes(ast, scopes[inner].expression, "joins");
    for &join in &joins {
        let name = ast.alias_or_name(join).to_owned();
        let &source = scopes[inner]
            .sources
            .get(&name)
            .ok_or_else(|| key_error(&name))?;
        scopes[outer].add_source(&name, source);
    }
    if joins.is_empty() {
        return Ok(());
    }
    let select = scopes[outer].expression;
    let mut outer_joins = nodes(ast, select, "joins");
    // Maintain the join order
    let is_from = ast.is(from_or_join, Kind::From);
    let after = outer_joins
        .iter()
        .position(|&join| ast.eq(join, from_or_join));
    let position = if is_from {
        Some(0)
    } else {
        after.map(|at| at + 1)
    };
    let position = position.ok_or_else(|| SqlglotError::Value("join is not in list".to_owned()))?;
    outer_joins.splice(position..position, joins);
    ast.set(select, "joins", outer_joins);
    Ok(())
}

/// Replaces the outer columns of `alias` with the inner projections.
// py: optimizer/merge_subqueries.py::_merge_expressions
fn merge_expressions(
    ast: &mut Ast,
    scopes: &mut Scopes,
    [outer, inner]: [ScopeId; 2],
    alias: &str,
) -> Res<()> {
    let mut outer_columns: HashMap<String, Vec<NodeId>> = HashMap::default();
    for column in scopes.columns(ast, outer)? {
        if ast.text(column, "table") == alias {
            let name = ast.name(column).to_owned();
            outer_columns.entry(name).or_default().push(column);
        }
    }
    let select = scopes[outer].expression;
    let group = ast.child(select, "group");
    for projection in nodes(ast, scopes[inner].expression, "expressions") {
        let projection_name = ast.alias_or_name(projection).to_owned();
        if projection_name.is_empty() {
            continue;
        }
        let Some(columns) = outer_columns.get(&projection_name) else {
            continue;
        };
        let expression = ast.unalias(projection);
        let is_number = is_numeric_literal(ast, expression);
        let mut ordinal = None;
        if is_number && ast.is(select, Kind::Select) {
            // The ordinal of the outer SELECT that references this inner projection.
            for (j, s) in nodes(ast, select, "expressions").into_iter().enumerate() {
                let column = ast.unalias(s);
                if ast.is(column, Kind::Column)
                    && ast.text(column, "table") == alias
                    && ast.name(column) == projection_name
                {
                    ordinal = Some(j + 1);
                    break;
                }
            }
        }
        for (i, &column) in columns.iter().enumerate() {
            let parent = ast[column].parent;
            // A numeric literal can't be inlined into a top level GROUP BY item, which is
            // positional: use the ordinal of the projection, as qualify does
            if is_number && let Some(group) = group {
                let keys = nodes(ast, group, "expressions");
                if let Some(item) = keys.into_iter().find(|&key| ast.unnest(key) == column) {
                    let text = ordinal.map_or_else(|| "None".to_owned(), |o| o.to_string());
                    let number = ast.number(&text);
                    ast.replace(item, number);
                    continue;
                }
            }
            // The inner query is about to go, so the last reference takes the expression itself
            let mut replacement = match i + 1 < columns.len() {
                true => ast.copy(expression),
                false => expression,
            };
            if must_wrap(ast, expression, column) {
                replacement = ast.paren(replacement, false);
            }
            // Do not change the name of the column by accident
            if parent.is_some_and(|parent| ast.is(parent, Kind::Select))
                && ast.name(column) != ast.name(expression)
            {
                let name = ast.name(column).to_owned();
                let name = Some(Name::Str(&name));
                replacement = ast.alias_(replacement, name, None, None, false)?;
            }
            ast.replace(column, replacement);
        }
    }
    if !outer_columns.is_empty() {
        for scope in scopes.traverse(outer) {
            scopes[scope].clear_cache();
        }
    }
    Ok(())
}

// py: optimizer/merge_subqueries.py::_must_wrap
fn must_wrap(ast: &Ast, expression: NodeId, column: NodeId) -> bool {
    let Some(parent) = ast[column].parent else {
        return false;
    };
    if ast.is(parent, Kind::Paren)
        || !(ast.is_any(parent, &[Kind::Unary, Kind::Binary, Kind::Between])
            || (ast.is(parent, Kind::In) && ast[column].arg_key.as_deref() == Some("this")))
    {
        return false;
    }
    // AND / OR are Funcs, but they bind looser than any operator they can be nested in
    if ast.is(expression, Kind::Connector) {
        return true;
    }
    // = and <> are safe under AND / OR, but Postgres binds IN and BETWEEN tighter than them
    if ast.is_any(expression, &[Kind::EQ, Kind::NEQ]) {
        return !ast.is(parent, Kind::Connector);
    }
    !ast.is_any(expression, &[Kind::Column, Kind::Func, Kind::Paren])
}

// py: optimizer/merge_subqueries.py::_merge_where
fn merge_where(ast: &mut Ast, select: NodeId, inner: NodeId, from_or_join: NodeId) -> Res<()> {
    let Some(condition) = ast
        .child(inner, "where")
        .and_then(|where_| ast.child(where_, "this"))
    else {
        return Ok(());
    };
    if ast.is(from_or_join, Kind::Join) {
        // Predicates of a join go to its ON clause if it only reads joined sources
        let mut sources: Vec<String> = ast
            .child(select, "from_")
            .map(|from| ast.alias_or_name(from).to_owned())
            .into_iter()
            .collect();
        let target = ast.alias_or_name(from_or_join).to_owned();
        for join in nodes(ast, select, "joins") {
            let source = ast.alias_or_name(join).to_owned();
            let found = source == target;
            sources.push(source);
            if found {
                break;
            }
        }
        if ast
            .column_table_names(condition, "")
            .iter()
            .all(|table| sources.iter().any(|source| source == table))
        {
            ast.on(from_or_join, &[condition], true, false)?;
            return Ok(());
        }
    }
    ast.where_(select, &[condition], true, false)?;
    Ok(())
}

// py: optimizer/merge_subqueries.py::_merge_order
fn merge_order(
    ast: &mut Ast,
    scopes: &mut Scopes,
    [outer, inner]: [ScopeId; 2],
    from_or_join: NodeId,
) -> Res<()> {
    let Some(order) = ast.child(scopes[inner].expression, "order") else {
        return Ok(());
    };
    let select = scopes[outer].expression;
    let windows = nodes(ast, select, "windows");
    if !ast.is(from_or_join, Kind::From)
        || ["group", "distinct", "having", "order"]
            .iter()
            .any(|key| ast.get(select, key).truthy())
        || scopes.ensure_selected_sources(ast, outer)?.0.len() != 1
        || nodes(ast, select, "expressions")
            .into_iter()
            .any(|expression| projection_has_aggregate(ast, expression, &windows, None))
    {
        return Ok(());
    }
    ast.set(select, "order", order);
    Ok(())
}

// py: optimizer/merge_subqueries.py::_merge_hints
fn merge_hints(ast: &mut Ast, select: NodeId, inner: NodeId) {
    let Some(inner_hint) = ast.child(inner, "hint") else {
        return;
    };
    match ast.child(select, "hint") {
        Some(hint) => {
            for expression in nodes(ast, inner_hint, "expressions") {
                ast.append(hint, "expressions", expression);
            }
        }
        None => ast.set(select, "hint", inner_hint),
    }
}

/// Removes the CTE of `query` from the tree.
// py: optimizer/merge_subqueries.py::_pop_cte
fn pop_cte(ast: &mut Ast, query: NodeId) {
    if let Some(cte) = ast[query].parent
        && let Some(with) = ast[cte].parent
    {
        let alone = ast.expressions(with).len() == 1;
        ast.pop(if alone { with } else { cte });
    }
}
