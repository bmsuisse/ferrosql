//! Rewrites subqueries in predicates and projections into joins.

use ferrosql_sql::ast::nodes;
use ferrosql_sql::trie::{FastMap as HashMap, FastSet as HashSet};

use super::helpers::{
    is_auto_grouping_element, is_implicit_group_by_all, projection_has_aggregate,
};
use super::scope::{ScopeId, ScopeType, Scopes, expr_error, traverse_scope, walk_in_scope};
use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::dialects::helpers::maybe_parse;
use crate::errors::SqlglotError;
use crate::expressions::{Convert, JoinOptions, Name};
use crate::helper::name_sequence;

type Res<T> = Result<T, SqlglotError>;
type Aliases<'a> = dyn FnMut() -> String + 'a;

const INPUT_ROW_CLAUSES: [&str; 5] = ["with_", "from_", "laterals", "joins", "where"];
const SCALAR_AGGREGATES: [Kind; 5] = [Kind::Avg, Kind::Count, Kind::Max, Kind::Min, Kind::Sum];

/// Rewrites some predicates with subqueries into joins: scalar subqueries become cross joins,
/// correlated or vectorized ones a grouped left join.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::unnest_subqueries::unnest_subqueries;
///
/// let dialect = Dialect::get_or_raise("")?;
/// let sql = "SELECT * FROM x AS x WHERE (SELECT SUM(y.a) AS a FROM y AS y WHERE x.a = y.a) = 1";
/// let (mut ast, root) = dialect.parse_one(sql, Default::default())?;
/// let root = unnest_subqueries(&mut ast, root)?;
/// let sql = dialect.generate(&mut ast, root, Default::default())?;
/// assert_eq!(sql, "SELECT * FROM x AS x LEFT JOIN (SELECT SUM(y.a) AS a, y.a AS _u_1 FROM y AS y WHERE TRUE GROUP BY y.a) AS _u_0 ON x.a = _u_0._u_1 WHERE _u_0.a = 1");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/unnest_subqueries.py::unnest_subqueries
pub fn unnest_subqueries(ast: &mut Ast, expression: NodeId) -> Res<NodeId> {
    let mut next_alias = name_sequence("_u_");
    let (mut scopes, order) = traverse_scope(ast, expression)?;
    let outer_aggregates = outer_aggregate_scopes(ast, &mut scopes, &order);

    for scope in order {
        let select = scopes[scope].expression;
        let Some(parent) = ast.parent_select(select) else {
            continue;
        };
        if ast
            .find_ancestor(select, &[Kind::Anonymous, Kind::Select])
            .is_some_and(|node| ast.is(node, Kind::Anonymous))
        {
            continue;
        }
        if is_post_aggregation(ast, select, parent) {
            if has_subquery_key(ast, parent) {
                continue;
            }
            if !has_plain_explicit_group(ast, parent)
                && is_ungrouped(ast, &mut scopes, scope, parent, &outer_aggregates)?
            {
                // An ungrouped aggregate can produce a row even when the joined input is empty.
                continue;
            }
        }
        let external = scopes.ensure_external_columns(ast, scope)?;
        if !external.is_empty() {
            let external = external.to_vec();
            // A correlated set operation branch can't be hoisted out on its own
            if scopes[scope].scope_type != ScopeType::SetOperation {
                decorrelate(ast, select, parent, &external, &mut next_alias)?;
            }
        } else if scopes[scope].scope_type == ScopeType::Subquery {
            unnest(ast, select, parent, &mut next_alias)?;
        }
    }
    Ok(expression)
}

fn is_ungrouped(
    ast: &mut Ast,
    scopes: &mut Scopes,
    scope: ScopeId,
    parent: NodeId,
    outer_aggregates: &HashSet<ScopeId>,
) -> Res<bool> {
    let above = scopes[scope].parent;
    if above.is_some_and(|above| outer_aggregates.contains(&above)) {
        return Ok(true);
    }
    let anonymous = ast.iter_expressions(parent).any(|clause| {
        !ast[clause]
            .arg_key
            .as_deref()
            .is_some_and(|key| INPUT_ROW_CLAUSES.contains(&key))
            && walk_in_scope(ast, clause)
                .into_iter()
                .any(|node| ast.is(node, Kind::Anonymous))
    });
    if anonymous {
        return Ok(true);
    }
    let Some(above) = above.filter(|above| scopes[*above].expression == parent) else {
        return Ok(false);
    };
    Ok(scopes.is_correlated_subquery(ast, above)?
        && (ast.get(parent, "having").truthy() || projection_has_aggregate(ast, parent, &[], None)))
}

fn missing(key: &str) -> SqlglotError {
    SqlglotError::Value(format!("'{key}'"))
}

fn first_select(ast: &mut Ast, select: NodeId) -> Res<NodeId> {
    let selects = ast.selects(select).map_err(expr_error)?;
    selects
        .first()
        .copied()
        .ok_or_else(|| SqlglotError::Value("list index out of range".to_owned()))
}

fn in_scope(ast: &Ast, expression: NodeId, kinds: &[Kind]) -> bool {
    walk_in_scope(ast, expression)
        .into_iter()
        .any(|node| ast.is_any(node, kinds))
}

pub(super) fn truth(ast: &mut Ast) -> NodeId {
    ast.create(Kind::Boolean, [("this", true.into())])
}

fn zero(ast: &mut Ast) -> NodeId {
    ast.number("0")
}

fn alias_column(ast: &mut Ast, name: &str, table: &str) -> Res<NodeId> {
    let table = Some(Name::Str(table));
    Ok(ast.column(Name::Str(name), [table, None, None], &[], None, true)?)
}

fn aliased(ast: &mut Ast, expression: NodeId, name: &str, quoted: Option<bool>) -> Res<NodeId> {
    Ok(ast.alias_(expression, Some(Name::Str(name)), None, quoted, true)?)
}

fn sql(ast: &mut Ast, node: NodeId) -> Res<String> {
    let base = Dialect::get_or_raise("")?;
    base.generate(ast, node, Default::default())
}

/// `join_type="CROSS"` or `"LEFT"`.
fn join(
    ast: &mut Ast,
    select: NodeId,
    joined: NodeId,
    on: &[NodeId],
    side: &str,
    alias: &str,
) -> Res<()> {
    let (key, value) = match side {
        "CROSS" => ("kind", side),
        _ => ("side", side),
    };
    let join_type = ast.create(Kind::Join, [(key, value.into())]);
    let options = JoinOptions {
        on,
        using: &[],
        join_type: Some(join_type),
        join_alias: Some(Name::Str(alias)),
    };
    ast.join(select, joined, options, true, false)?;
    Ok(())
}

fn is_plain_inner_join(ast: &Ast, join: NodeId, parent_select: NodeId) -> bool {
    ast[join].parent == Some(parent_select)
        && ast.side(join).is_empty()
        && ["", "INNER"].contains(&ast.text(join, "kind").to_uppercase().as_str())
        && ast.join_method(join).is_empty()
        && !ast.get(join, "match_condition").truthy()
}

// py: optimizer/unnest_subqueries.py::unnest
fn unnest(
    ast: &mut Ast,
    mut select: NodeId,
    parent_select: NodeId,
    next_alias: &mut Aliases<'_>,
) -> Res<()> {
    if ast.selects(select).map_err(expr_error)?.len() > 1 {
        return Ok(());
    }
    let Some(mut predicate) = ast.find_ancestor(select, &[Kind::Condition]) else {
        return Ok(());
    };
    // EXISTS tests row presence, scalar IN-list elements cannot replace the whole predicate, and
    // subqueries inside table valued functions stay to keep the join order
    if ast.is(predicate, Kind::Exists)
        || (ast.is(predicate, Kind::In) && !ast.expressions(predicate).is_empty())
        || (ast.is(predicate, Kind::Func)
            && ast[predicate]
                .parent
                .is_some_and(|p| ast.is_any(p, &[Kind::Table, Kind::From, Kind::Join])))
        || ast.parent_select(predicate) != Some(parent_select)
        || !ast.get(parent_select, "from_").truthy()
    {
        return Ok(());
    }
    let member = ast.is_any(predicate, &[Kind::In, Kind::Any]);
    let clauses = [Kind::Having, Kind::Where, Kind::Join, Kind::Select];
    let clause = ast
        .find_ancestor(predicate, &clauses)
        .ok_or_else(|| missing("clause"))?;
    if ast.is(clause, Kind::Join) && (!is_plain_inner_join(ast, clause, parent_select) || !member) {
        return Ok(());
    }
    if ast.is(select, Kind::SetOperation) {
        let inner_alias = next_alias();
        let mut columns = Vec::new();
        for s in ast.selects(select).map_err(expr_error)? {
            let name = ast.alias_or_name(s).to_owned();
            let column = alias_column(ast, &name, &inner_alias)?;
            columns.push(aliased(ast, column, &name, None)?);
        }
        let union = ast.select(&columns, true)?;
        let subquery = ast.subquery(select, Some(Name::Str(&inner_alias)), true)?;
        select = ast.from_(union, subquery, true);
    }
    let value = first_select(ast, select)?;
    if member
        && !ast.get(select, "group").truthy()
        && !in_scope(ast, value, &[Kind::AggFunc])
        && in_scope(ast, value, &[Kind::Anonymous])
    {
        return Ok(());
    }
    let alias = next_alias();

    // This subquery returns a scalar and can just be converted to a cross join
    if !member {
        let name = ast.alias_or_name(value).to_owned();
        let mut column = alias_column(ast, &name, &alias)?;
        // ARRAY(SELECT ...), ALL (SELECT ...) and set operations are left in place
        let Some(wrapper) = ast[select]
            .parent
            .filter(|parent| ast.is(*parent, Kind::Subquery))
        else {
            return Ok(());
        };
        if !returns_single_row(ast, select)? {
            return Ok(());
        }
        if is_post_aggregation(ast, select, parent_select) {
            // Aggregates aren't allowed in a window function's FILTER
            let outside_where = !ast
                .find_ancestor(select, &[Kind::Where, Kind::Select])
                .is_some_and(|node| ast.is(node, Kind::Where));
            if has_plain_explicit_group(ast, parent_select) && outside_where {
                column = ast.create(Kind::Max, [("this", column.into())]);
            } else if ast.get(parent_select, "group").truthy()
                || ast.get(parent_select, "having").truthy()
                || projection_has_aggregate(ast, parent_select, &[], None)
            {
                // Any other aggregation can return a row for no input rows
                return Ok(());
            }
        }
        let column = ast.copy(column);
        ast.replace(wrapper, column);
        join(ast, parent_select, select, &[], "CROSS", &alias)?;
        return Ok(());
    }
    if in_scope(ast, select, &[Kind::Limit, Kind::Offset]) {
        return Ok(());
    }
    if ast.is(predicate, Kind::Any) {
        let Some(equals) = ast[predicate].parent.filter(|p| ast.is(*p, Kind::EQ)) else {
            return Ok(());
        };
        if ast.parent_select(equals) != Some(parent_select) {
            return Ok(());
        }
        predicate = equals;
    }

    // Filters and searched CASE conditions treat UNKNOWN like FALSE, including through AND/OR.
    let in_join = ast.is(clause, Kind::Join);
    let mut child = predicate;
    let mut ancestor = ast[predicate].parent;
    while let Some(node) =
        ancestor.filter(|node| ast.is_any(*node, &[Kind::And, Kind::Or, Kind::Paren]))
    {
        // Moving a predicate from ON to WHERE is only safe for an inner-join conjunct.
        if ast.is(node, Kind::Or) && in_join {
            return Ok(());
        }
        child = node;
        ancestor = ast[node].parent;
    }
    let searched_case = ancestor.is_some_and(|node| {
        ast.is(node, Kind::If)
            && ast.child(node, "this") == Some(child)
            && ast[node]
                .parent
                .is_some_and(|case| ast.is(case, Kind::Case) && !ast.get(case, "this").truthy())
    });
    if searched_case {
        // ON hoisting would discard ELSE rows
        if !ast.is(clause, Kind::Where) {
            return Ok(());
        }
    } else if !ancestor.is_some_and(|node| ast.is_any(node, &[Kind::Where, Kind::Join]))
        || ancestor != Some(clause)
    {
        return Ok(());
    }
    if in_join {
        // Later joins can pad or pair rows before the hoisted WHERE filters them.
        let joins = nodes(ast, parent_select, "joins");
        let at = joins.iter().position(|&join| ast.eq(join, clause));
        let at = at.ok_or_else(|| missing("join"))?;
        if joins[at + 1..].iter().any(|&join| {
            ["RIGHT", "FULL"].contains(&ast.side(join).as_str())
                || ast.join_method(join) == "POSITIONAL"
                || ast.text(join, "kind").to_uppercase() == "PASTE"
        }) {
            return Ok(());
        }
    }
    let Some(column) = other_operand(ast, Some(predicate))
        .filter(|column| ast.find(*column, &[Kind::Subquery], true).is_none())
    else {
        return Ok(());
    };
    let value = first_select(ast, select)?;
    let name = ast.alias(value).to_owned();
    let join_key = alias_column(ast, &name, &alias)?;
    let null = ast.create(Kind::Null, []);
    let is_null = ast.is_(join_key, &Convert::Node(null));
    let not_null = ast.not_(is_null, true);
    if in_join {
        let replacement = truth(ast);
        ast.replace(predicate, replacement);
        ast.where_(parent_select, &[not_null], true, false)?;
    } else {
        let replacement = ast.copy(not_null);
        ast.replace(predicate, replacement);
    }
    let value_this = ast.child(value, "this");
    let windows = nodes(ast, select, "windows");
    let has_having = ast.get(select, "having").truthy();
    let wrap_value = ast.get(select, "qualify").truthy()
        || value_this.is_some_and(|this| {
            in_scope(
                ast,
                this,
                &[Kind::Window, Kind::UDTF, Kind::ExplodingGenerateSeries],
            )
        });
    let group = ast.child(select, "group");
    let need_wrap = if let Some(group) = group {
        let keys = nodes(ast, group, "expressions");
        let complex_group = ["grouping_sets", "rollup", "cube", "totals", "all"]
            .iter()
            .any(|key| ast.get(group, key).truthy())
            || keys
                .iter()
                .any(|&key| ast.is_any(key, &[Kind::Rollup, Kind::Cube, Kind::GroupingSets]));
        let only_value = !wrap_value
            && !complex_group
            && value_this
                .is_some_and(|this| !keys.is_empty() && keys.iter().all(|&key| ast.eq(key, this)));
        !only_value
    } else {
        has_having || wrap_value
    };
    if need_wrap {
        let column = alias_column(ast, &name, "_q")?;
        let column = aliased(ast, column, &name, None)?;
        let outer = ast.select(&[column], true)?;
        let subquery = ast.subquery(select, Some(Name::Str("_q")), false)?;
        let outer = ast.from_(outer, subquery, false);
        let key = alias_column(ast, &name, "_q")?;
        select = ast.group_by(outer, Kind::Group, &[key], true, false)?;
    } else if group.is_none()
        && let Some(mut key) =
            value_this.filter(|this| !projection_has_aggregate(ast, *this, &windows, None))
    {
        if ast.is(key, Kind::Expression) && ast.is_int(key) {
            let number = zero(ast);
            key = ast.binop(key, Kind::Add, &Convert::Node(number), false);
        }
        select = ast.group_by(select, Kind::Group, &[key], true, false)?;
    }
    let on = ast.binop(column, Kind::EQ, &Convert::Node(join_key), false);
    join(ast, parent_select, select, &[on], "LEFT", &alias)
}

/// The index of the join owning `on_clause`, if every external column it reads is already available.
fn on_clause_join(
    ast: &Ast,
    parent_select: NodeId,
    on_clause: NodeId,
    external: &[NodeId],
) -> Option<usize> {
    if !is_plain_inner_join(ast, on_clause, parent_select) || !ast.get(on_clause, "on").truthy() {
        return None;
    }
    let mut available: Vec<&str> = ast
        .child(parent_select, "from_")
        .and_then(|from| ast.child(from, "this"))
        .map(|this| ast.alias_or_name(this))
        .into_iter()
        .collect();
    let joins = nodes(ast, parent_select, "joins");
    let index = joins.iter().position(|&join| join == on_clause)?;
    for &join in &joins[..index] {
        if !ast.is_semi_or_anti_join(join) {
            available.push(ast.alias_or_name(join));
        }
    }
    let all = external
        .iter()
        .all(|&column| available.contains(&ast.text(column, "table")));
    all.then_some(index)
}

/// Finds the position of a key by structural equality.
fn alias_of(ast: &Ast, aliases: &[(NodeId, String)], key: NodeId) -> Option<usize> {
    aliases.iter().position(|(known, _)| ast.eq(*known, key))
}

fn contains(ast: &Ast, keys: &[NodeId], key: NodeId) -> bool {
    keys.iter().any(|&known| known == key || ast.eq(known, key))
}

/// Whether the value of a scalar subquery can be rewritten, and then whether to zero fill it.
fn scalar_value(ast: &mut Ast, select: NodeId, parent: Option<NodeId>) -> Res<Option<bool>> {
    let value = first_select(ast, select)?;
    let group = ast.get(select, "group").truthy();
    if group && !has_plain_explicit_group(ast, select) {
        return Ok(None);
    }
    if !group
        && (ast.get(select, "having").truthy()
            || ast.get(select, "qualify").truthy()
            || has_order_aggregate(ast, select))
    {
        return Ok(None);
    }
    if ast.is(ast.unalias(value), Kind::Subquery) || in_scope(ast, value, &[Kind::Window]) {
        return Ok(None);
    }
    if in_scope(ast, value, &[Kind::AggFunc, Kind::Anonymous]) {
        let projection = ast.unnest(ast.unalias(value));
        if ast.alias(value).is_empty()
            || ast.selects(select).map_err(expr_error)?.len() != 1
            || !is_supported_scalar_aggregate(ast, projection)
            || ast.get(select, "qualify").truthy()
        {
            return Ok(None);
        }
        // Key-grouped COUNT returns scalar NULL when no group matches.
        return Ok(Some(!group && ast.is(projection, Kind::Count)));
    }
    // Grouping non-aggregate scalar values can suppress multiple-row errors.
    Ok(parent.is_none().then_some(false))
}

// py: optimizer/unnest_subqueries.py::decorrelate
fn decorrelate(
    ast: &mut Ast,
    select: NodeId,
    parent_select: NodeId,
    external: &[NodeId],
    next_alias: &mut Aliases<'_>,
) -> Res<()> {
    // Without FROM there is nothing to join to (docs/fixes.md)
    if !ast.get(parent_select, "from_").truthy() {
        return Ok(());
    }
    let Some(where_) = ast.child(select, "where") else {
        return Ok(());
    };
    if ast.find(where_, &[Kind::Or], true).is_some()
        || ast
            .find(select, &[Kind::Limit, Kind::Offset, Kind::Fetch], true)
            .is_some()
    {
        return Ok(());
    }
    let mut parent_predicate = ast.find_ancestor(select, &[Kind::Predicate]);
    // find_ancestor crosses query boundaries, so the predicate can belong to another query
    if parent_predicate.is_some_and(|p| ast.parent_select(p) != Some(parent_select)) {
        return Ok(());
    }
    let other = other_operand(ast, parent_predicate);
    let exists = parent_predicate.is_some_and(|p| ast.is(p, Kind::Exists));
    let all = parent_predicate.is_some_and(|p| ast.is(p, Kind::All));
    let any = parent_predicate.is_some_and(|p| ast.is(p, Kind::Any));
    let is_in = parent_predicate.is_some_and(|p| ast.is(p, Kind::In));
    if (is_in || any || all)
        && (ast.get(select, "group").truthy()
            || ast.get(select, "having").truthy()
            || ast.get(select, "qualify").truthy()
            || in_scope(
                ast,
                select,
                &[Kind::AggFunc, Kind::Anonymous, Kind::Window, Kind::UDTF],
            )
            || (is_in
                && parent_predicate.and_then(|p| ast.child(p, "query")) != ast[select].parent)
            // Hoisting the other operand can suppress scalar errors
            || other.is_some_and(|other| ast.find(other, &[Kind::Subquery], true).is_some()))
    {
        return Ok(());
    }
    // A missing join match makes IN / ANY NULL instead of FALSE, only safe in AND/OR filters
    if let Some(predicate) = parent_predicate.filter(|_| is_in || any) {
        let mut ancestor = ast[predicate].parent;
        if any {
            ancestor = ancestor.and_then(|node| ast[node].parent);
        }
        while let Some(node) =
            ancestor.filter(|node| ast.is_any(*node, &[Kind::And, Kind::Or, Kind::Paren]))
        {
            ancestor = ast[node].parent;
        }
        let filters = [Kind::Where, Kind::Having, Kind::Qualify, Kind::Join];
        if !ancestor.is_some_and(|node| ast.is_any(node, &filters)) {
            return Ok(());
        }
    }
    // The join which owns the ON clause whose subquery is decorrelated
    let mut on_clause_index = None;
    let on_clause = ast
        .find_ancestor(select, &[Kind::Join, Kind::Select])
        .filter(|node| ast.is(*node, Kind::Join));
    if let Some(on_clause) = on_clause {
        on_clause_index = on_clause_join(ast, parent_select, on_clause, external);
        if on_clause_index.is_none() {
            return Ok(());
        }
    }

    let mut zero_fill = false;
    if exists {
        if ast.get(select, "having").truthy() || ast.get(select, "qualify").truthy() {
            return Ok(());
        }
        let group = ast.child(select, "group");
        // GROUP BY ALL groups by the non-aggregate projections, so without any it's a no-op
        let ungrouped = match group {
            None => true,
            Some(_) => {
                is_implicit_group_by_all(ast, select)
                    && ast
                        .selects(select)
                        .map_err(expr_error)?
                        .into_iter()
                        .all(|projection| in_scope(ast, projection, &[Kind::AggFunc]))
            }
        };
        if ungrouped {
            if has_aggregate_projection(ast, select)? {
                if let Some(predicate) = parent_predicate {
                    let replacement = truth(ast);
                    ast.replace(predicate, replacement);
                }
                return Ok(());
            }
        } else if let Some(group) = group
            && !is_plain_group(ast, group)
        {
            return Ok(());
        }
        let anonymous = ast
            .selects(select)
            .map_err(expr_error)?
            .into_iter()
            .any(|projection| in_scope(ast, projection, &[Kind::Anonymous]));
        if anonymous {
            return Ok(());
        }
    } else if !(all || any || is_in) {
        match scalar_value(ast, select, parent_predicate)? {
            Some(fill) => zero_fill = fill,
            None => return Ok(()),
        }
    }

    // Joined columns may not be grouped, so keep post-group subqueries correlated.
    if ast.get(parent_select, "group").truthy() && is_post_aggregation(ast, select, parent_select) {
        return Ok(());
    }

    let table_alias = next_alias();
    let mut keys: Vec<(NodeId, NodeId)> = Vec::new();
    let mut eq_count = 0;
    let external_ids: HashSet<NodeId> = external.iter().copied().collect();

    for &column in external {
        if ast.find_ancestor(column, &[Kind::Where]) != Some(where_) {
            return Ok(());
        }
        // The predicate is replaced with TRUE, which is only sound under conjunctions
        let predicate = ast.find_ancestor(column, &[Kind::Predicate]);
        let mut ancestor = predicate.and_then(|p| ast[p].parent);
        while let Some(node) = ancestor.filter(|node| ast.is_any(*node, &[Kind::And, Kind::Paren]))
        {
            ancestor = ast[node].parent;
        }
        if ancestor != Some(where_) {
            return Ok(());
        }
        // IS only accepts NULL, TRUE or FALSE on its right, so that side can't be a key
        let Some(predicate) =
            predicate.filter(|p| ast.is(*p, Kind::Binary) && !ast.is(*p, Kind::Is))
        else {
            return Ok(());
        };
        let left = ast
            .child(predicate, "this")
            .ok_or_else(|| missing("this"))?;
        let right = ast
            .child(predicate, "expression")
            .ok_or_else(|| missing("expression"))?;
        let key = match ast.walk(left, true).any(|node| node == column) {
            true => right,
            false => left,
        };
        keys.push((key, predicate));
        eq_count += usize::from(ast.is(predicate, Kind::EQ));
    }

    // Keys of other predicates are collected per EQ group and checked again in the outer query,
    // which is only correct for EXISTS
    if eq_count == 0 || (keys.len() > eq_count && !exists) {
        return Ok(());
    }

    let is_subquery_projection = ast
        .selects(parent_select)
        .map_err(expr_error)?
        .into_iter()
        .map(|s| ast.unalias(s))
        .any(|node| ast.is(node, Kind::Subquery) && ast[select].parent == Some(node));

    let value = first_select(ast, select)?;
    let value_this = ast.child(value, "this");
    let value_alias = ast.alias(value).to_owned();
    let mut key_aliases: Vec<(NodeId, String)> = Vec::new();
    let mut group_by: Vec<NodeId> = Vec::new();

    for &(key, predicate) in &keys {
        // The key is projected by the subquery and the other side is moved out of it, so
        // neither can reference columns of the opposite scope
        let left = ast.child(predicate, "this");
        let other_key = match left == Some(key) {
            true => ast.child(predicate, "expression"),
            false => left,
        };
        let outer_key = ast
            .find_all(key, &[Kind::Column], true)
            .any(|c| external_ids.contains(&c));
        let inner_other = other_key.is_some_and(|other| {
            ast.find_all(other, &[Kind::Column], true)
                .any(|c| !external_ids.contains(&c))
        });
        if outer_key || inner_other {
            return Ok(());
        }
        let equals = ast.is(predicate, Kind::EQ);
        // A filter on the value of the subquery needs it to be unique
        if equals && value_this.is_some_and(|this| ast.eq(key, this)) {
            match alias_of(ast, &key_aliases, key) {
                Some(at) => key_aliases[at].1.clone_from(&value_alias),
                None => key_aliases.push((key, value_alias.clone())),
            }
            group_by.push(key);
        } else {
            if alias_of(ast, &key_aliases, key).is_none() {
                key_aliases.push((key, next_alias()));
            }
            // Equalities must be in the unique too, so that the join is not many to many
            if equals && !contains(ast, &group_by, key) {
                group_by.push(key);
            }
        }
    }

    // A subquery embedded in a function of the SELECT list has neither
    if parent_predicate.is_none() && !is_subquery_projection {
        return Ok(());
    }

    // A value which is neither an aggregate nor a key is collected so that it can be grouped
    if !ast.is(value, Kind::Subquery)
        && !in_scope(ast, value, &[Kind::AggFunc])
        && !value_this.is_some_and(|this| contains(ast, &group_by, this))
    {
        let aggregate = match is_subquery_projection {
            true => Kind::Max,
            false => Kind::ArrayAgg,
        };
        let aggregate = ast.create(aggregate, [("this", value_this.into())]);
        let column = aliased(ast, aggregate, &value_alias, Some(false))?;
        ast.query_select(select, &[column], false, false)?;
    }

    // EXISTS only checks for rows: all selects are added later and are only join keys
    if exists {
        ast.set(select, "expressions", Vec::<NodeId>::new());
        // These can't change whether any row is returned, but a GROUP BY would break the
        // uniqueness of the join keys, which prevents the join from fanning out
        for key in ["group", "distinct", "order"] {
            ast.set(select, key, Value::None);
        }
    }

    for &key in &group_by {
        if exists || !value_this.is_some_and(|this| ast.eq(key, this)) {
            let at = alias_of(ast, &key_aliases, key).ok_or_else(|| missing("key"))?;
            let name = key_aliases[at].1.clone();
            let column = aliased(ast, key, &name, None)?;
            ast.query_select(select, &[column], true, false)?;
        }
    }

    let array_keys: Vec<(NodeId, String)> = key_aliases
        .iter()
        .filter(|(key, _)| !contains(ast, &group_by, *key))
        .cloned()
        .collect();
    let use_struct = array_keys.len() > 1;
    let mut array_alias = String::new();
    if let Some((first, first_alias)) = array_keys.first() {
        // Several keys are collected as one struct per row, so that all of their predicates
        // are checked against the same row
        array_alias = match use_struct {
            true => next_alias(),
            false => first_alias.clone(),
        };
        let item = if use_struct {
            let mut fields = Vec::new();
            for (key, name) in &array_keys {
                let this = ast.to_identifier(Name::Str(name), None, true)?;
                let copy = ast.copy(*key);
                let args = [("this", this.into()), ("expression", copy.into())];
                fields.push(ast.create(Kind::PropertyEQ, args));
            }
            ast.create(Kind::Struct, [("expressions", fields.into())])
        } else {
            ast.copy(*first)
        };
        let aggregate = ast.create(Kind::ArrayAgg, [("this", item.into())]);
        let column = aliased(ast, aggregate, &array_alias, Some(false))?;
        ast.query_select(select, &[column], true, false)?;
    }

    let mut alias = alias_column(ast, &value_alias, &table_alias)?;
    let outer = parent_predicate.and_then(|p| ast[p].parent);
    let op = outer.map(|node| ast[node].kind);
    let other_value = || other.map_or(Value::None, Value::Node);
    let value_grouped = value_this.is_some_and(|this| contains(ast, &group_by, this));

    if exists {
        let mut aliased = group_by
            .iter()
            .filter_map(|&key| alias_of(ast, &key_aliases, key));
        let at = aliased.next().ok_or_else(|| missing("key"))?;
        let name = key_aliases[at].1.clone();
        let column = alias_column(ast, &name, &table_alias)?;
        let condition = format!("NOT {} IS NULL", sql(ast, column)?);
        parent_predicate = replace(ast, parent_predicate, &condition)?;
    } else if all || any {
        let compared = outer.zip(op).filter(|(_, op)| op.is_subclass(Kind::Binary));
        let (target, op) =
            compared.ok_or_else(|| SqlglotError::Value("AssertionError".to_owned()))?;
        if all {
            let predicate = if value_grouped {
                ast.create(op, [("this", other_value()), ("expression", alias.into())])
            } else {
                let item = ast.column(Name::Str("_x"), [None, None, None], &[], None, true)?;
                let body = ast.create(op, [("this", other_value()), ("expression", item.into())]);
                let parameter = ast.to_identifier(Name::Str("_x"), None, true)?;
                let args = [
                    ("this", body.into()),
                    ("expressions", vec![parameter].into()),
                ];
                let lambda = ast.create(Kind::Lambda, args);
                let args = [("this", alias.into()), ("expression", lambda.into())];
                ast.create(Kind::ArrayAll, args)
            };
            // ALL is true over an empty set, represented by a missing LEFT JOIN match.
            let null = ast.create(Kind::Null, []);
            let is_null = ast.is_(alias, &Convert::Node(null));
            let either = ast.or_(&[is_null, predicate], true, true)?;
            let wrapped = ast.paren(either, true);
            let wrapped = ast.copy(wrapped);
            ast.replace(target, wrapped);
            parent_predicate = Some(wrapped);
        } else if value_grouped {
            let predicate = ast.create(op, [("this", other_value()), ("expression", alias.into())]);
            let predicate = ast.copy(predicate);
            ast.replace(target, predicate);
            parent_predicate = Some(predicate);
        } else {
            let item = ast.column(Name::Str("_x"), [None, None, None], &[], None, true)?;
            let predicate = ast.create(op, [("this", other_value()), ("expression", item.into())]);
            let (alias, predicate) = (sql(ast, alias)?, sql(ast, predicate)?);
            let condition = format!("ARRAY_ANY({alias}, _x -> {predicate})");
            parent_predicate = replace(ast, Some(target), &condition)?;
        }
    } else if is_in {
        let alias = sql(ast, alias)?;
        let condition = if value_grouped {
            let other = other.map_or_else(|| Ok("None".to_owned()), |other| sql(ast, other))?;
            format!("{other} = {alias}")
        } else {
            let this = parent_predicate.and_then(|p| ast.child(p, "this"));
            let this = sql(ast, this.ok_or_else(|| missing("this"))?)?;
            format!("ARRAY_ANY({alias}, _x -> _x = {this})")
        };
        parent_predicate = replace(ast, parent_predicate, &condition)?;
    } else {
        if zero_fill {
            let number = zero(ast);
            let args = [("this", alias.into()), ("expressions", vec![number].into())];
            alias = ast.create(Kind::Coalesce, args);
        }
        let wrapper = ast[select].parent.ok_or_else(|| missing("parent"))?;
        if is_subquery_projection && !ast.alias(wrapper).is_empty() {
            let name = ast.alias(wrapper).to_owned();
            alias = aliased(ast, alias, &name, None)?;
        }
        ast.replace(wrapper, alias);
    }

    let mut array_predicates = Vec::new();
    for &(key, predicate) in &keys {
        let replacement = truth(ast);
        ast.replace(predicate, replacement);
        let at = alias_of(ast, &key_aliases, key);
        let name = at.map(|at| key_aliases[at].1.clone());
        let name = name.ok_or_else(|| missing("key"))?;
        if contains(ast, &group_by, key) {
            let column = alias_column(ast, &name, &table_alias)?;
            ast.replace(key, column);
        } else {
            let item = match use_struct {
                true => alias_column(ast, &name, "_x")?,
                false => ast.to_identifier(Name::Str("_x"), None, true)?,
            };
            ast.replace(key, item);
            array_predicates.push(predicate);
        }
    }

    if !array_predicates.is_empty() {
        // Built as a tree, since dialect specific operators can't be round tripped as SQL
        let array = alias_column(ast, &array_alias, &table_alias)?;
        let body = ast.and_(&array_predicates, false, true)?;
        let parameter = ast.to_identifier(Name::Str("_x"), None, true)?;
        let args = [
            ("this", body.into()),
            ("expressions", vec![parameter].into()),
        ];
        let lambda = ast.create(Kind::Lambda, args);
        let args = [("this", array.into()), ("expression", lambda.into())];
        let right = ast.create(Kind::ArrayAny, args);
        let predicate = parent_predicate.ok_or_else(|| missing("predicate"))?;
        let copy = ast.copy(predicate);
        let both = ast.and_(&[copy, right], false, true)?;
        let wrapped = ast.paren(both, true);
        let wrapped = ast.copy(wrapped);
        ast.replace(predicate, wrapped);
    }

    let grouped = match ast.child(select, "group") {
        Some(group) => nodes(ast, group, "expressions"),
        None => Vec::new(),
    };
    let added: Vec<NodeId> = group_by
        .iter()
        .copied()
        .filter(|&key| !contains(ast, &grouped, key))
        .collect();
    let joined = ast.group_by(select, Kind::Group, &added, true, false)?;
    // A grouped key is constant per group, so any predicate on it can be checked in the join
    let on: Vec<NodeId> = keys
        .iter()
        .filter(|(key, _)| contains(ast, &group_by, *key))
        .map(|&(_, predicate)| predicate)
        .collect();
    join(ast, parent_select, joined, &on, "LEFT", &table_alias)?;

    if let Some(index) = on_clause_index {
        let mut joins = nodes(ast, parent_select, "joins");
        if let Some(moved) = joins.pop() {
            ast.set(parent_select, "joins", joins);
            ast.set_at(parent_select, "joins", moved, index as isize, false);
        }
    }
    Ok(())
}

// py: optimizer/unnest_subqueries.py::_replace
fn replace(ast: &mut Ast, expression: Option<NodeId>, condition: &str) -> Res<Option<NodeId>> {
    let condition = maybe_parse(ast, condition)?;
    if let Some(expression) = expression {
        ast.replace(expression, condition);
    }
    Ok(Some(condition))
}

// Grouping sets can produce a grand total on empty input. AUTO can infer no keys at all.
// py: optimizer/unnest_subqueries.py::_is_plain_group
fn is_plain_group(ast: &Ast, group: NodeId) -> bool {
    !["grouping_sets", "cube", "rollup", "totals"]
        .iter()
        .any(|key| ast.get(group, key).truthy())
        && !nodes(ast, group, "expressions").into_iter().any(|key| {
            ast.is_any(key, &[Kind::Rollup, Kind::Cube, Kind::GroupingSets])
                || is_auto_grouping_element(ast, key)
                || (ast.is(key, Kind::Tuple) && ast.expressions(key).is_empty())
        })
}

// py: optimizer/unnest_subqueries.py::_has_plain_explicit_group
fn has_plain_explicit_group(ast: &Ast, select: NodeId) -> bool {
    ast.child(select, "group").is_some_and(|group| {
        ast.is(group, Kind::Group) && !ast.get(group, "all").truthy() && is_plain_group(ast, group)
    })
}

/// GROUP BY and DISTINCT can require the same expression in two clauses, which hoisting would
/// turn into different columns.
// py: optimizer/unnest_subqueries.py::_has_subquery_key
fn has_subquery_key(ast: &Ast, select: NodeId) -> bool {
    if let Some(group) = ast.child(select, "group")
        && (ast.find(group, &[Kind::Subquery], true).is_some()
            || nodes(ast, group, "expressions").into_iter().any(|key| {
                ast.is_int(key) || (ast.is(key, Kind::Column) && ast.text(key, "table").is_empty())
            }))
    {
        return true;
    }
    ast.get(select, "distinct").truthy()
        && ast
            .child(select, "order")
            .is_some_and(|order| ast.find(order, &[Kind::Subquery], true).is_some())
}

/// A scalar subquery yields NULL on empty input, where a CROSS JOIN would drop the outer row.
// py: optimizer/unnest_subqueries.py::_returns_single_row
fn returns_single_row(ast: &mut Ast, select: NodeId) -> Res<bool> {
    let allowed = ["expressions", "with_", "from_", "joins", "where"];
    if ast[select]
        .args
        .iter()
        .any(|(key, value)| value.truthy() && !allowed.contains(&key))
    {
        return Ok(false);
    }
    let mut has_aggregate = false;
    let first = first_select(ast, select)?;
    let mut pending = vec![ast.unalias(first)];
    while let Some(node) = pending.pop() {
        if ast.is_any(node, &SCALAR_AGGREGATES) && ast.expressions(node).is_empty() {
            has_aggregate = true;
        } else if ast.is_any(node, &[Kind::Binary, Kind::Neg, Kind::Paren]) {
            pending.extend(ast.iter_expressions(node));
        } else if !ast.is_any(
            node,
            &[Kind::Subquery, Kind::Literal, Kind::Null, Kind::Boolean],
        ) {
            // A projection can itself generate rows, e.g. UNNEST or a user-defined function.
            return Ok(false);
        }
    }
    Ok(has_aggregate
        || !["from_", "joins", "where"]
            .iter()
            .any(|key| ast.get(select, key).truthy()))
}

/// The scopes an aggregate of a subquery groups, through references to their rows.
// py: optimizer/unnest_subqueries.py::_outer_aggregate_scopes
fn outer_aggregate_scopes(
    ast: &mut Ast,
    scopes: &mut Scopes,
    order: &[ScopeId],
) -> HashSet<ScopeId> {
    let mut owners = HashSet::default();
    let mut names: HashMap<ScopeId, HashSet<String>> = HashMap::default();
    for &other in order {
        let references = scopes.references(ast, other);
        names.insert(
            other,
            references.into_iter().map(|(name, _)| name).collect(),
        );
    }
    for &scope in order {
        let Some(parent) = scopes[scope].parent else {
            continue;
        };
        let expression = scopes[scope].expression;
        for column in walk_in_scope(ast, expression) {
            let table = if ast.is(column, Kind::Column) {
                ast.text(column, "table")
            } else if ast.is(column, Kind::TableColumn) {
                ast.name(column)
            } else {
                continue;
            };
            if !table.is_empty() && names[&scope].contains(table) {
                continue;
            }
            let kinds = [
                Kind::AggFunc,
                Kind::Anonymous,
                Kind::Filter,
                Kind::WithinGroup,
            ];
            let Some(aggregate) = ast.find_ancestor(column, &kinds) else {
                continue;
            };
            let aggregate_select = ast.parent_select(aggregate);
            let mut current = Some(parent);
            let mut nested = Some(expression) == aggregate_select;
            while let Some(at) = current {
                let known = names.get(&at);
                if known
                    .is_some_and(|known| known.iter().any(|name| table.is_empty() || table == name))
                {
                    if nested {
                        owners.insert(at);
                    }
                    if !table.is_empty() {
                        break;
                    }
                }
                nested = nested || Some(scopes[at].expression) == aggregate_select;
                current = scopes[at].parent;
            }
        }
    }
    owners
}

/// The nearest ordinary aggregate consumes input rows, even inside a window; a window aggregate
/// consumes post group rows.
// py: optimizer/unnest_subqueries.py::_is_post_aggregation
fn is_post_aggregation(ast: &Ast, expression: NodeId, select: NodeId) -> bool {
    let kinds = [Kind::AggFunc, Kind::Filter, Kind::Select];
    let mut ancestor = ast.find_ancestor(expression, &kinds);
    if let Some(filter) = ancestor.filter(|node| ast.is(*node, Kind::Filter)) {
        ancestor = ast.child(filter, "this").map(|this| ast.unnest(this));
    }
    if let Some(mut node) = ancestor.filter(|node| ast.is(*node, Kind::AggFunc)) {
        // Look through FILTER, IGNORE NULLS and parentheses for an enclosing window.
        while let Some(parent) = ast[node].parent.filter(|parent| {
            *parent != select
                && ast[node].arg_key.as_deref() == Some("this")
                && !ast.is_any(*parent, &[Kind::Func, Kind::Window])
        }) {
            node = parent;
        }
        let windowed = ast[node].arg_key.as_deref() == Some("this")
            && ast[node]
                .parent
                .is_some_and(|parent| ast.is(parent, Kind::Window));
        if !windowed {
            return false;
        }
    }
    let mut node = Some(expression);
    while let Some(at) = node.filter(|at| ast[*at].parent != Some(select)) {
        node = ast[at].parent;
    }
    node.is_some_and(|node| {
        !ast[node]
            .arg_key
            .as_deref()
            .is_some_and(|key| INPUT_ROW_CLAUSES.contains(&key))
    })
}

// py: optimizer/unnest_subqueries.py::_is_supported_scalar_aggregate
fn is_supported_scalar_aggregate(ast: &Ast, expression: NodeId) -> bool {
    ferrosql_sql::helper::maybe_grow(|| {
        let expression = ast.unnest(expression);
        if ast.is_any(expression, &SCALAR_AGGREGATES) {
            return true;
        }
        if ast.is(expression, Kind::Literal) {
            return ast.is_number(expression);
        }
        let arithmetic = [
            Kind::Add,
            Kind::Sub,
            Kind::Mul,
            Kind::Div,
            Kind::IntDiv,
            Kind::Mod,
            Kind::Pow,
        ];
        let keys: &[&str] = if ast.is(expression, Kind::Neg) {
            &["this"]
        } else if ast.is_any(expression, &arithmetic) {
            &["this", "expression"]
        } else {
            return false;
        };
        // COUNT inside arithmetic would need a non-NULL default for missing keys
        keys.iter().all(|key| {
            ast.child(expression, key).is_some_and(|operand| {
                !ast.is(ast.unnest(operand), Kind::Count)
                    && is_supported_scalar_aggregate(ast, operand)
            })
        })
    })
}

// py: optimizer/unnest_subqueries.py::_has_aggregate_projection
fn has_aggregate_projection(ast: &mut Ast, select: NodeId) -> Res<bool> {
    let windows = nodes(ast, select, "windows");
    let selects = ast.selects(select).map_err(expr_error)?;
    Ok(selects
        .into_iter()
        .any(|projection| projection_has_aggregate(ast, projection, &windows, None)))
}

// py: optimizer/unnest_subqueries.py::_has_order_aggregate
fn has_order_aggregate(ast: &mut Ast, select: NodeId) -> bool {
    let windows = nodes(ast, select, "windows");
    ast.child(select, "order")
        .is_some_and(|order| projection_has_aggregate(ast, order, &windows, None))
}

// py: optimizer/unnest_subqueries.py::_other_operand
fn other_operand(ast: &Ast, expression: Option<NodeId>) -> Option<NodeId> {
    let mut expression = expression?;
    if ast.is_any(expression, &[Kind::Any, Kind::All]) {
        expression = ast[expression].parent?;
    }
    ast.is_any(expression, &[Kind::In, Kind::Binary])
        .then(|| ast.child(expression, "this"))
        .flatten()
}
