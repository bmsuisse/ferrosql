//! `_array_agg_fold_sql` of `sqlglot/generators/bigquery.py`.

use super::{required, value};
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::expressions::Convert;
use crate::generator::{Generator, Sql};

fn create(g: &mut Generator, kind: Kind, args: Vec<(&'static str, Value)>) -> NodeId {
    g.ast.create(kind, args)
}

fn null(g: &mut Generator) -> NodeId {
    create(g, Kind::Null, Vec::new())
}

fn empty_array(g: &mut Generator) -> NodeId {
    create(g, Kind::Array, vec![("expressions", Vec::<NodeId>::new().into())])
}

fn if_node(g: &mut Generator, this: NodeId, then: NodeId, otherwise: NodeId) -> NodeId {
    let args = vec![
        ("this", this.into()),
        ("true", then.into()),
        ("false", otherwise.into()),
    ];
    create(g, Kind::If, args)
}

/// `value.is_(exp.null())`.
fn is_null(g: &mut Generator, node: NodeId) -> NodeId {
    let null = null(g);
    g.ast.is_(node, &Convert::Node(null))
}

/// Folds `ARRAY_DISTINCT` and `ARRAY_SORT` over an `ARRAY_AGG` into the aggregate.
// py: generators/bigquery.py::_array_agg_fold_sql
pub(super) fn fold_sql(g: &mut Generator, id: NodeId) -> Sql {
    let (mut distinct, mut ignore_nulls) = (false, false);
    let mut sort = None;
    let mut agg = id;
    while g.ast.is_any(agg, &[Kind::ArrayDistinct, Kind::ArraySort])
        && g.ast.child(agg, "expression").is_none()
    {
        if g.ast.is(agg, Kind::ArrayDistinct) {
            distinct = true;
            ignore_nulls |= *g.ast.get(agg, "check_null") == Value::Bool(false);
        } else if sort.is_none() {
            sort = Some(agg);
        }
        let Some(next) = g.ast.child(agg, "this") else {
            break;
        };
        agg = next;
    }

    let order = sort.and_then(|sort| helpers::array_sort_order(&g.ast, sort));

    let mut condition = None;
    if g.ast.is(agg, Kind::Filter) {
        let filter = required(g, agg, "expression")?;
        condition = Some(required(g, filter, "this")?);
        agg = required(g, agg, "this")?;
    }

    // An ARRAY_AGG with its own ORDER BY or LIMIT can't take another
    let ordered = g
        .ast
        .child(agg, "this")
        .is_some_and(|this| g.ast.is_any(this, &[Kind::Order, Kind::Limit]));
    if !g.ast.is(agg, Kind::ArrayAgg) || ordered || (sort.is_some() && order.is_none()) {
        let name = g.ast[id].kind.info().sql_names.first().copied();
        let name = name.unwrap_or_default();
        g.unsupported(&format!(
            "{name} is only supported on an ARRAY_AGG without ORDER BY or LIMIT and with a \
             literal order"
        ))?;
        let args = [value(g, id, "this"), value(g, id, "expression")];
        return g.func(name, &args);
    }

    let mut item = required(g, agg, "this")?;
    if g.ast.is(item, Kind::Distinct) {
        distinct = true;
        let first = g.nodes(item, "expressions").first().copied();
        item = first.ok_or_else(|| crate::not_ported("ARRAY_AGG(DISTINCT) without a value"))?;
    }
    let mut kept_nulls = None;
    if let Some(condition) = condition {
        if !ignore_nulls && !g.ast.get(agg, "nulls_excluded").truthy() {
            // A kept NULL contributes [NULL], a kept value [], and a rejected row no array
            let test = is_null(g, item);
            let copy = g.ast.copy(item);
            let one = create(
                g,
                Kind::Array,
                vec![
                    ("expressions", vec![copy].into()),
                    ("value_constructor", true.into()),
                ],
            );
            let none = empty_array(g);
            let nulls = if_node(g, test, one, none);
            let copy = g.ast.copy(condition);
            let rejected = null(g);
            let branch = if_node(g, copy, nulls, rejected);
            let mut kept = create(g, Kind::ArrayConcatAgg, vec![("this", branch.into())]);
            if distinct {
                let (start, end) = (g.ast.number("0"), g.ast.number("0"));
                let slice = [kept, start, end].map(Value::Node);
                kept = g.ast.from_arg_list(Kind::ArraySlice, slice.into());
            }
            kept_nulls = Some(kept);
        }

        // With DISTINCT, BigQuery only orders by the aggregated value, so the keys take the IF
        let rejected = null(g);
        item = if_node(g, condition, item, rejected);
        g.ast.set(agg, "nulls_excluded", Value::None);
    }

    let mut folded = match distinct {
        true => create(g, Kind::Distinct, vec![("expressions", vec![item].into())]),
        false => item,
    };
    let mut nulls_first = false;
    if let Some((asc, placement)) = order {
        nulls_first = placement.unwrap_or(asc);
        let copy = g.ast.copy(item);
        let descending = (!asc).then_some(true);
        let mut keys = vec![create(
            g,
            Kind::Ordered,
            vec![
                ("this", copy.into()),
                ("desc", descending.into()),
                ("nulls_first", asc.into()),
            ],
        )];
        // Aggregate ORDER BY only puts NULLs first when ascending
        if !ignore_nulls && condition.is_none() && nulls_first != asc {
            if distinct {
                g.unsupported("ARRAY_AGG(DISTINCT) only puts NULLs first when ascending")?;
            } else {
                let copy = g.ast.copy(item);
                let test = is_null(g, copy);
                let descending = nulls_first.then_some(true);
                let key = create(
                    g,
                    Kind::Ordered,
                    vec![
                        ("this", test.into()),
                        ("desc", descending.into()),
                        ("nulls_first", (!nulls_first).into()),
                    ],
                );
                keys.insert(0, key);
            }
        }
        folded = create(
            g,
            Kind::Order,
            vec![("this", folded.into()), ("expressions", keys.into())],
        );
    }
    g.ast.set(agg, "this", folded);
    let mut result = agg;
    if ignore_nulls || condition.is_some() {
        let ignored = create(g, Kind::IgnoreNulls, vec![("this", agg.into())]);
        let empty = empty_array(g);
        result = create(
            g,
            Kind::Coalesce,
            vec![
                ("this", ignored.into()),
                ("expressions", vec![empty].into()),
            ],
        );
    }
    if ignore_nulls {
        // All-NULL input yields [], but an empty input still yields NULL
        let rows = match condition {
            Some(condition) => {
                let copy = g.ast.copy(condition);
                create(g, Kind::CountIf, vec![("this", copy.into())])
            }
            None => {
                let star = create(g, Kind::Star, Vec::new());
                create(g, Kind::Count, vec![("this", star.into())])
            }
        };
        let zero = g.ast.number("0");
        let empty = g.ast.binop(rows, Kind::EQ, &Convert::Node(zero), false);
        let missing = null(g);
        result = if_node(g, empty, missing, result);
    } else if let Some(kept) = kept_nulls {
        let arrays = match nulls_first {
            true => [kept, result],
            false => [result, kept],
        };
        return g.func("ARRAY_CONCAT", &arrays.map(Value::from));
    }
    g.sql(result)
}
