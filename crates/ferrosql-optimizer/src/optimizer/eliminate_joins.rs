//! Removes joins whose output is unused and cannot change the row count.

use ferrosql_sql::trie::FastMap;

use super::annotate_types::{TEMPORAL_TYPES, annotate_types};
use super::normalize::normalized;
use super::schema::MappingSchema;
use super::scope::{ScopeId, Scopes, Source, traverse_scope, walk_in_scope};
use crate::ast::{Ast, DType, Kind, NodeId};
use crate::dialects::helpers::{NUMERIC_TYPES, TEXT_TYPES};
use crate::errors::SqlglotError;
use ferrosql_sql::ast::nodes;

type Res<T> = Result<T, SqlglotError>;

/// Removes joins which are unused and cannot produce duplicate rows.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::eliminate_joins::eliminate_joins;
///
/// let dialect = Dialect::get_or_raise("")?;
/// let sql = "SELECT x.a FROM x LEFT JOIN (SELECT DISTINCT y.b FROM y) AS y ON x.b = y.b";
/// let (mut ast, root) = dialect.parse_one(sql, Default::default())?;
/// let root = eliminate_joins(&mut ast, root)?;
/// assert_eq!(dialect.generate(&mut ast, root, Default::default())?, "SELECT x.a FROM x");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/eliminate_joins.py::eliminate_joins
pub fn eliminate_joins(ast: &mut Ast, expression: NodeId) -> Res<NodeId> {
    eliminate_typed_joins(ast, expression, None)
}

/// [`eliminate_joins`] which, given the schema, types the keys of a join before removing it.
pub(super) fn eliminate_typed_joins(
    ast: &mut Ast,
    expression: NodeId,
    mut schema: Option<&mut MappingSchema>,
) -> Res<NodeId> {
    let (mut scopes, order) = traverse_scope(ast, expression)?;
    let mut typed = None;
    for scope in order {
        let joins = nodes(ast, scopes[scope].expression, "joins");
        // Without qualified columns it is hard to tell whether a join is used
        if joins.is_empty() || !scopes.unqualified_columns(ast, scope)?.is_empty() {
            continue;
        }
        // In reverse, so that chains of unused joins go
        for &join in joins.iter().rev() {
            if ast.is_semi_or_anti_join(join)
                || ast.join_method(join) == "POSITIONAL"
                || ast.text(join, "kind").to_uppercase() == "PASTE"
                || ast.get(join, "nearest").truthy()
            {
                continue;
            }
            let alias = ast.alias_or_name(join).to_owned();
            if should_eliminate_join(ast, &mut scopes, scope, join, &alias)? {
                if let Some(schema) = schema.as_deref_mut()
                    && keys_cast_apart(ast, expression, join, schema, &mut typed)?
                {
                    continue;
                }
                ast.pop(join);
                scopes[scope].remove_source(&alias);
            }
        }
    }
    Ok(expression)
}

// py: optimizer/eliminate_joins.py::_should_eliminate_join
fn should_eliminate_join(
    ast: &mut Ast,
    scopes: &mut Scopes,
    scope: ScopeId,
    join: NodeId,
    alias: &str,
) -> Res<bool> {
    let Some(&Source::Scope(inner)) = scopes[scope].sources.get(alias) else {
        return Ok(false);
    };
    if join_is_used(ast, scopes, scope, join, alias)? {
        return Ok(false);
    }
    let side = ast.side(join);
    if side == "LEFT" && is_joined_on_all_unique_outputs(ast, scopes, inner, join)? {
        return Ok(true);
    }
    let unconditional = side.is_empty()
        && ast.join_method(join).is_empty()
        && !["on", "using", "match_condition"]
            .iter()
            .any(|key| ast.get(join, key).truthy());
    Ok(unconditional && has_single_output_row(ast, scopes[inner].expression))
}

// py: optimizer/eliminate_joins.py::_join_is_used
fn join_is_used(
    ast: &mut Ast,
    scopes: &mut Scopes,
    scope: ScopeId,
    join: NodeId,
    alias: &str,
) -> Res<bool> {
    // Columns in the ON clause do not count
    let on_columns: Vec<NodeId> = match ast.child(join, "on") {
        Some(on) => ast.find_all(on, &[Kind::Column], true).collect(),
        None => Vec::new(),
    };
    let columns = scopes.source_columns(ast, scope, alias)?;
    Ok(columns.iter().any(|column| !on_columns.contains(column)))
}

// py: optimizer/eliminate_joins.py::_is_joined_on_all_unique_outputs
fn is_joined_on_all_unique_outputs(
    ast: &mut Ast,
    scopes: &Scopes,
    scope: ScopeId,
    join: NodeId,
) -> Res<bool> {
    let unique = unique_outputs(ast, scopes[scope].expression)?;
    if unique.is_empty() {
        return Ok(false);
    }
    let (_, join_keys, _) = join_condition(ast, join)?;
    // Only columns: transformations can map distinct values to the same join key
    Ok(unique.iter().all(|output| {
        join_keys
            .iter()
            .any(|&key| ast.is(key, Kind::Column) && ast.name(key) == output)
    }))
}

/// Whether a join key compares values of different type families: the engine then casts one side,
/// and distinct keys such as '1' and '01' can all match one row (sqlglot #8910).
fn keys_cast_apart(
    ast: &mut Ast,
    expression: NodeId,
    join: NodeId,
    schema: &mut MappingSchema,
    typed: &mut Option<FastMap<NodeId, NodeId>>,
) -> Res<bool> {
    if ast.side(join) != "LEFT" {
        return Ok(false);
    }
    // Typed on a copy, as the types are no part of this rule's result, and once for all joins
    let typed = match typed {
        Some(typed) => typed,
        None => {
            let copy = ast.copy(expression);
            let joins = ast
                .walk(expression, true)
                .zip(ast.walk(copy, true))
                .filter(|&(node, _)| ast.is(node, Kind::Join))
                .collect();
            annotate_types(ast, copy, schema, false)?;
            typed.insert(joins)
        }
    };
    let Some(&join) = typed.get(&join) else {
        return Ok(false);
    };
    let (source_keys, join_keys, _) = join_condition(ast, join)?;
    let family = |key: NodeId| {
        let types = [TEXT_TYPES, NUMERIC_TYPES, TEMPORAL_TYPES];
        match ast.this(ast.type_of(key)?).as_dtype()? {
            DType::UNKNOWN => None,
            dtype => Some(types.iter().position(|family| family.contains(&dtype))),
        }
    };
    Ok(source_keys.iter().zip(&join_keys).any(
        |(&source, &key)| matches!((family(source), family(key)), (Some(a), Some(b)) if a != b),
    ))
}

/// The output columns which have a unique combination per row.
// py: optimizer/eliminate_joins.py::_unique_outputs
fn unique_outputs(ast: &mut Ast, query: NodeId) -> Res<Vec<String>> {
    // Set operations store a bool here, which is False for UNION ALL and the like
    let distinct = ast.get(query, "distinct");
    let distinct_on = distinct
        .as_node()
        .is_some_and(|node| ast.is(node, Kind::Distinct) && ast.get(node, "on").truthy());
    if distinct.truthy() && !distinct_on {
        return ast.named_selects(query).map_err(super::scope::expr_error);
    }
    if let Some(group) = ast.child(query, "group") {
        if ["grouping_sets", "rollup", "cube", "totals", "all"]
            .iter()
            .any(|key| ast.get(group, key).truthy())
        {
            return Ok(Vec::new());
        }
        let grouped = nodes(ast, group, "expressions");
        if grouped
            .iter()
            .any(|&key| ast.is_any(key, &[Kind::Rollup, Kind::Cube, Kind::GroupingSets]))
        {
            return Ok(Vec::new());
        }
        let mut grouped_outputs = Vec::new();
        let mut unique = Vec::new();
        let returning = [Kind::UDTF, Kind::ExplodingGenerateSeries];
        for select in ast.selects(query).map_err(super::scope::expr_error)? {
            if walk_in_scope(ast, select)
                .iter()
                .any(|&node| ast.is_any(node, &returning))
            {
                return Ok(Vec::new());
            }
            let output = ast.unalias(select);
            if grouped.iter().any(|&key| ast.eq(key, output)) {
                grouped_outputs.push(output);
                unique.push(ast.alias_or_name(select).to_owned());
            }
        }
        let all = grouped
            .iter()
            .all(|&key| grouped_outputs.iter().any(|&output| ast.eq(key, output)));
        return Ok(if all { unique } else { Vec::new() });
    }
    if is_limit_1(ast, query) || has_single_output_row(ast, query) {
        return ast.named_selects(query).map_err(super::scope::expr_error);
    }
    Ok(Vec::new())
}

// py: optimizer/eliminate_joins.py::_has_single_output_row
fn has_single_output_row(ast: &Ast, query: NodeId) -> bool {
    if !ast.is(query, Kind::Select)
        || ["group", "having", "qualify", "limit", "offset"]
            .iter()
            .any(|key| ast.get(query, key).truthy())
    {
        return false;
    }
    let selects = nodes(ast, query, "expressions");
    if ast.get(query, "from_").truthy() || ast.get(query, "where").truthy() {
        return selects
            .iter()
            .all(|&select| ast.is(ast.unalias(select), Kind::AggFunc));
    }
    let returning = [Kind::Anonymous, Kind::UDTF, Kind::ExplodingGenerateSeries];
    !selects.iter().any(|&select| {
        walk_in_scope(ast, select)
            .iter()
            .any(|&node| ast.is_any(node, &returning))
    })
}

// py: optimizer/eliminate_joins.py::_is_limit_1
fn is_limit_1(ast: &Ast, query: NodeId) -> bool {
    let Some(limit) = ast
        .child(query, "limit")
        .filter(|limit| ast.is(*limit, Kind::Limit))
    else {
        return false;
    };
    if ast.get(limit, "expressions").truthy() {
        return false;
    }
    if ast.child(limit, "limit_options").is_some_and(|opts| {
        ast.get(opts, "percent").truthy() || ast.get(opts, "with_ties").truthy()
    }) {
        return false;
    }
    ast.child(limit, "expression")
        .is_some_and(|count| ast.is_int(count) && ast.this(count).as_str() == Some("1"))
}

/// The source keys, the join keys and the remaining predicate of a join condition.
// py: optimizer/eliminate_joins.py::join_condition
pub fn join_condition(ast: &mut Ast, join: NodeId) -> Res<(Vec<NodeId>, Vec<NodeId>, NodeId)> {
    let name = ast.alias_or_name(join).to_owned();
    let mut on = match ast.child(join, "on") {
        Some(on) => ast.copy(on),
        None => ast.create(Kind::Boolean, [("this", true.into())]),
    };
    let mut source_key = Vec::new();
    let mut join_key = Vec::new();
    let mut extract = |ast: &mut Ast, condition: NodeId| -> Res<()> {
        let [left, right] = ast.unnest_operands(condition)[..] else {
            return Err(SqlglotError::Value(
                "not enough values to unpack (expected 2)".to_owned(),
            ));
        };
        if ast.is_any(left, &[Kind::Any, Kind::All]) || ast.is_any(right, &[Kind::Any, Kind::All]) {
            return Ok(());
        }
        let in_left = ast.column_table_names(left, "").contains(&&*name);
        let in_right = ast.column_table_names(right, "").contains(&&*name);
        let (own, other) = match (in_left, in_right) {
            (true, false) => (left, right),
            (false, true) => (right, left),
            _ => return Ok(()),
        };
        join_key.push(own);
        source_key.push(other);
        let truth = ast.create(Kind::Boolean, [("this", true.into())]);
        ast.replace(condition, truth);
        Ok(())
    };
    if normalized(ast, on, false) {
        if !ast.is(on, Kind::And) {
            let truth = ast.create(Kind::Boolean, [("this", true.into())]);
            on = ast.and_(&[on, truth], false, true)?;
        }
        let conditions: Vec<_> = ast.flatten(on, true).collect();
        for condition in conditions {
            if ast.is(condition, Kind::EQ) {
                extract(ast, condition)?;
            }
        }
    } else if normalized(ast, on, true) {
        let mut conditions: Vec<NodeId> = Vec::new();
        for (index, arm) in ast
            .flatten(on, true)
            .collect::<Vec<_>>()
            .into_iter()
            .enumerate()
        {
            // Only an AND makes its operands hold; flatten on `NOT`, `IS` and the like yields theirs (#9710).
            let parts: Vec<_> = ast
                .flatten(arm, true)
                .filter(|part| ast.is(arm, Kind::And) && ast.is(*part, Kind::EQ))
                .collect();
            // Not `conditions.is_empty()`: an emptied intersection must stay empty (sqlglot #9710).
            if index == 0 {
                conditions = parts;
                continue;
            }
            let mut kept = Vec::new();
            for part in parts {
                let same: Vec<_> = conditions
                    .iter()
                    .copied()
                    .filter(|&c| ast.eq(part, c))
                    .collect();
                if !same.is_empty() {
                    kept.push(part);
                    kept.extend(same);
                }
            }
            conditions = kept;
        }
        for condition in conditions {
            extract(ast, condition)?;
        }
    }
    Ok((source_key, join_key, on))
}
