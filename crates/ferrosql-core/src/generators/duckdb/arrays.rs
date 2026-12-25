//! Array, map, struct and aggregate functions of `DuckDBGenerator`.

use super::build::*;
use super::transform::call;
use super::*;
use crate::expressions::Convert;

const ARRAY_BAG_TEMPLATE: &str = "CASE WHEN :arr1 IS NULL OR :arr2 IS NULL THEN NULL ELSE \
    LIST_TRANSFORM(LIST_FILTER(LIST_ZIP(:arr1, GENERATE_SERIES(1, LEN(:arr1))), pair -> :cond), \
    pair -> STRUCT_EXTRACT(pair, 1)) END";
const ARRAY_EXCEPT_CONDITION: &str = "LEN(LIST_FILTER(:arr1[1:STRUCT_EXTRACT(pair, 2)], \
    e -> e IS NOT DISTINCT FROM STRUCT_EXTRACT(pair, 1))) > LEN(LIST_FILTER(:arr2, \
    e -> e IS NOT DISTINCT FROM STRUCT_EXTRACT(pair, 1)))";
const ARRAY_INTERSECTION_CONDITION: &str = "LEN(LIST_FILTER(:arr1[1:STRUCT_EXTRACT(pair, 2)], \
    e -> e IS NOT DISTINCT FROM STRUCT_EXTRACT(pair, 1))) <= LEN(LIST_FILTER(:arr2, \
    e -> e IS NOT DISTINCT FROM STRUCT_EXTRACT(pair, 1)))";
const ARRAY_EXCEPT_SET_TEMPLATE: &str = "CASE WHEN :arr1 IS NULL OR :arr2 IS NULL THEN NULL \
    ELSE LIST_FILTER(LIST_DISTINCT(:arr1), \
    e -> LEN(LIST_FILTER(:arr2, x -> x IS NOT DISTINCT FROM e)) = 0) END";

fn slice(g: &mut Generator, from: Option<NodeId>, to: Option<NodeId>) -> NodeId {
    let args = [("this", from.into()), ("expression", to.into())];
    g.ast.create(Kind::Slice, args)
}

fn bracket(g: &mut Generator, this: NodeId, from: Option<NodeId>, to: Option<NodeId>) -> NodeId {
    let slice = slice(g, from, to);
    let args = [("this", this.into()), ("expressions", vec![slice].into())];
    g.ast.create(Kind::Bracket, args)
}

/// `CASE WHEN this IS NULL THEN NULL ELSE result END`, as an `IF`.
fn null_guard(g: &mut Generator, this: NodeId, result: NodeId) -> Sql {
    let missing = null(&mut g.ast);
    let condition = node2(&mut g.ast, Kind::Is, this, missing);
    let then = null(&mut g.ast);
    let node = if_(&mut g.ast, condition, then, result);
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.arrayslice_sql
pub(super) fn array_slice(g: &mut Generator, id: NodeId) -> Sql {
    let mut start = g.ast.child(id, "start");
    let mut end = g.ast.child(id, "end");
    let is_length = g.flag(id, "is_length");
    if g.flag(id, "zero_based") {
        if let Some(value) = start {
            let zero = num(&mut g.ast, 0);
            let one = num(&mut g.ast, 1);
            let left = g.ast.copy(value);
            let condition = node2(&mut g.ast, Kind::GTE, left, zero);
            let copy = g.ast.copy(value);
            let then = node2(&mut g.ast, Kind::Add, copy, one);
            start = Some(case(&mut g.ast, None, &[(condition, then)], Some(value))?);
        }
        if let Some(value) = end
            && !is_length
        {
            let zero = num(&mut g.ast, 0);
            let one = num(&mut g.ast, 1);
            let left = g.ast.copy(value);
            let condition = node2(&mut g.ast, Kind::LT, left, zero);
            let copy = g.ast.copy(value);
            let then = node2(&mut g.ast, Kind::Sub, copy, one);
            end = Some(case(&mut g.ast, None, &[(condition, then)], Some(value))?);
        }
    }
    let this = required(&mut g.ast, id, "this")?;
    if is_length && let (Some(mut from), Some(length)) = (start, end) {
        if int_of(&g.ast, from).is_none_or(|n| n < 0) {
            let copy = g.ast.copy(this);
            let size = node1(&mut g.ast, Kind::ArraySize, copy);
            let negated = node1(&mut g.ast, Kind::Neg, size);
            let before = op(&mut g.ast, from, Kind::LT, negated);
            let past = op_n(&mut g.ast, size, Kind::Add, 1);
            let negative = op_n(&mut g.ast, from, Kind::LT, 0);
            let shifted = op(&mut g.ast, size, Kind::Add, from);
            let shifted = op_n(&mut g.ast, shifted, Kind::Add, 1);
            let branches = [(before, past), (negative, shifted)];
            from = case(&mut g.ast, None, &branches, Some(from))?;
            start = Some(from);
        }
        end = Some(match (int_of(&g.ast, from), int_of(&g.ast, length)) {
            (Some(a), Some(b)) => num(&mut g.ast, a + b - 1),
            _ => {
                let length = cast(&mut g.ast, length, DType::BIGINT)?;
                let sum = op(&mut g.ast, from, Kind::Add, length);
                op_n(&mut g.ast, sum, Kind::Sub, 1)
            }
        });
    }
    let step = arg(&g.ast, id, "step");
    g.func("ARRAY_SLICE", &[this.into(), start.into(), end.into(), step])
}

// py: generators/duckdb.py::_array_insert_sql
pub(super) fn array_insert(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let position = g.ast.child(id, "position");
    let element = required(&mut g.ast, id, "expression")?;
    let elements = g
        .ast
        .create(Kind::Array, [("expressions", vec![element].into())]);
    let offset = g.ast.get(id, "offset").as_int().unwrap_or(0);
    // Python does arithmetic with whatever `offset` is, so a node gives `position - offset`
    let offset_node = g.ast.child(id, "offset");
    let Some(mut at) = position.and_then(|p| int_of(&g.ast, p)) else {
        g.unsupported("ARRAY_INSERT can only be transpiled with a literal position")?;
        return g.func("ARRAY_INSERT", &[this.into(), position.into(), element.into()]);
    };
    let append = offset == 1 && at == -1;
    if at > 0 {
        at -= offset;
    } else if at < 0 {
        at += offset;
    }
    let shifted = match offset_node {
        Some(node) if at != 0 => {
            let position = num(&mut g.ast, at);
            let kind = if at > 0 { Kind::Sub } else { Kind::Add };
            Some(op(&mut g.ast, position, kind, node))
        }
        _ => None,
    };
    let parts = if append {
        vec![this, elements]
    } else if at == 0 {
        vec![elements, this]
    } else if at > 0 || shifted.is_some() {
        // `Sub(..) > 0` is a node, which is truthy
        let one = num(&mut g.ast, 1);
        let to = match shifted {
            Some(node) => node,
            None => num(&mut g.ast, at),
        };
        let next = match shifted {
            Some(node) => op_n(&mut g.ast, node, Kind::Add, 1),
            None => num(&mut g.ast, at + 1),
        };
        let head = bracket(g, this, Some(one), Some(to));
        vec![head, elements, bracket(g, this, Some(next), None)]
    } else {
        let length = node1(&mut g.ast, Kind::Length, this);
        let at = num(&mut g.ast, at);
        let end = op(&mut g.ast, length, Kind::Add, at);
        let start = op_n(&mut g.ast, end, Kind::Add, 1);
        let one = num(&mut g.ast, 1);
        let head = bracket(g, this, Some(one), Some(end));
        vec![head, elements, bracket(g, this, Some(start), None)]
    };
    let parts: Vec<Value> = parts.into_iter().map(Value::from).collect();
    let joined = g.func("LIST_CONCAT", &parts)?;
    let joined = var(&mut g.ast, &joined);
    null_guard(g, this, joined)
}

// py: generators/duckdb.py::_array_remove_at_sql
pub(super) fn array_remove_at(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let position = g.ast.child(id, "position");
    let Some(at) = position.and_then(|p| int_of(&g.ast, p)) else {
        g.unsupported("ARRAY_REMOVE_AT can only be transpiled with a literal position")?;
        return g.func("ARRAY_REMOVE_AT", &[this.into(), position.into()]);
    };
    let concat = |g: &mut Generator, head: NodeId, tail: NodeId| -> Res {
        let sql = g.func("LIST_CONCAT", &[head.into(), tail.into()])?;
        Ok(var(&mut g.ast, &sql))
    };
    let result = if at == 0 {
        let two = num(&mut g.ast, 2);
        bracket(g, this, Some(two), None)
    } else if at > 0 {
        let one = num(&mut g.ast, 1);
        let to = num(&mut g.ast, at);
        let head = bracket(g, this, Some(one), Some(to));
        let next = num(&mut g.ast, at + 2);
        let tail = bracket(g, this, Some(next), None);
        concat(g, head, tail)?
    } else {
        let length = node1(&mut g.ast, Kind::Length, this);
        let offset = num(&mut g.ast, at);
        let end = op(&mut g.ast, length, Kind::Add, offset);
        let one = num(&mut g.ast, 1);
        let head = bracket(g, this, Some(one), Some(end));
        match at {
            -1 => head,
            _ => {
                let start = op_n(&mut g.ast, end, Kind::Add, 2);
                let tail = bracket(g, this, Some(start), None);
                concat(g, head, tail)?
            }
        }
    };
    null_guard(g, this, result)
}

/// `exp.NEQ(ArraySize(array), LIST_COUNT(array))`: the array holds a `NULL`.
fn holds_null(g: &mut Generator, array: NodeId) -> Res {
    let size = g.ast.copy(array);
    let size = node1(&mut g.ast, Kind::ArraySize, size);
    let copy = g.ast.copy(array);
    let count = template(&mut g.ast, "LIST_COUNT(:a)", &[("a", copy)])?;
    Ok(node2(&mut g.ast, Kind::NEQ, size, count))
}

// py: generators/duckdb.py::_array_contains_sql
pub(super) fn array_contains(g: &mut Generator, id: NodeId) -> Sql {
    let func = call(g, id, "ARRAY_CONTAINS", &["this", "expression"])?;
    if !g.flag(id, "check_null") {
        return Ok(func);
    }
    let this = required(&mut g.ast, id, "this")?;
    let value = required(&mut g.ast, id, "expression")?;
    let different = holds_null(g, this)?;
    let no = boolean(&mut g.ast, false);
    let checked = node2(&mut g.ast, Kind::Nullif, different, no);
    let missing = is_null(&mut g.ast, value);
    let func = var(&mut g.ast, &func);
    let node = if_(&mut g.ast, missing, checked, func);
    g.sql(node)
}

// py: generators/duckdb.py::_array_overlaps_sql
pub(super) fn array_overlaps(g: &mut Generator, id: NodeId) -> Sql {
    if !g.flag(id, "null_safe") {
        return g.binary(id, "&&");
    }
    let first = required(&mut g.ast, id, "this")?;
    let second = required(&mut g.ast, id, "expression")?;
    let a = holds_null(g, first)?;
    let b = holds_null(g, second)?;
    let both = g.ast.and_(&[a, b], false, true)?;
    let first = g.ast.copy(first);
    let second = g.ast.copy(second);
    let overlap = node2(&mut g.ast, Kind::ArrayOverlaps, first, second);
    let overlap = g.ast.paren(overlap, false);
    let both = g.ast.paren(both, false);
    let node = g.ast.or_(&[overlap, both], false, false)?;
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.arraydistinct_sql
pub(super) fn array_distinct(g: &mut Generator, id: NodeId) -> Sql {
    let array = required(&mut g.ast, id, "this")?;
    let func = g.func("LIST_DISTINCT", &[array.into()])?;
    if !g.flag(id, "check_null") {
        return Ok(func);
    }
    let compact = g.ast.copy(array);
    let compact = node1(&mut g.ast, Kind::ArrayCompact, compact);
    let appended = template(
        &mut g.ast,
        "LIST_APPEND(LIST_DISTINCT(:a), NULL)",
        &[("a", compact)],
    )?;
    let copy = g.ast.copy(array);
    let size = node1(&mut g.ast, Kind::ArraySize, copy);
    let copy = g.ast.copy(array);
    let count = template(&mut g.ast, "LIST_COUNT(:a)", &[("a", copy)])?;
    let condition = node2(&mut g.ast, Kind::NEQ, size, count);
    let func = var(&mut g.ast, &func);
    let node = if_(&mut g.ast, condition, appended, func);
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator._array_bag_sql
fn array_bag(g: &mut Generator, condition: &str, first: NodeId, second: NodeId) -> Sql {
    let args = [("arr1", first), ("arr2", second)];
    let condition = fill(&mut g.ast, condition, &args)?;
    let condition = g.ast.paren(condition, false);
    let args = [("arr1", first), ("arr2", second), ("cond", condition)];
    sql_of(g, ARRAY_BAG_TEMPLATE, &args)
}

// py: generators/duckdb.py::DuckDBGenerator.arrayintersect_sql
pub(super) fn array_intersect(g: &mut Generator, id: NodeId) -> Sql {
    let items = helpers::nodes(&g.ast, id, "expressions");
    if g.flag(id, "is_multiset")
        && let [first, second] = items[..]
    {
        return array_bag(g, ARRAY_INTERSECTION_CONDITION, first, second);
    }
    g.function_fallback_sql(id)
}

// py: generators/duckdb.py::DuckDBGenerator.arrayexcept_sql
pub(super) fn array_except(g: &mut Generator, id: NodeId) -> Sql {
    let first = required(&mut g.ast, id, "this")?;
    let second = required(&mut g.ast, id, "expression")?;
    if g.flag(id, "is_multiset") {
        return array_bag(g, ARRAY_EXCEPT_CONDITION, first, second);
    }
    let args = [("arr1", first), ("arr2", second)];
    sql_of(g, ARRAY_EXCEPT_SET_TEMPLATE, &args)
}

/// `this.copy().is_(exp.null()).not_()` wrapped in a `WHERE`.
fn where_not_null(g: &mut Generator, value: NodeId) -> NodeId {
    let copy = g.ast.copy(value);
    let missing = is_null(&mut g.ast, copy);
    let present = g.ast.not_(missing, true);
    node1(&mut g.ast, Kind::Where, present)
}

// py: generators/duckdb.py::DuckDBGenerator.arrayuniqueagg_sql
pub(super) fn array_unique_agg(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let condition = where_not_null(g, this);
    let distinct = g
        .ast
        .create(Kind::Distinct, [("expressions", vec![this].into())]);
    let list = template(&mut g.ast, "LIST(:x)", &[("x", distinct)])?;
    let node = node2(&mut g.ast, Kind::Filter, list, condition);
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.arrayconcatagg_sql
pub(super) fn array_concat_agg(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = required(&mut g.ast, id, "this")?;
    if g.ast.is(this, Kind::Limit) {
        g.unsupported("LIMIT in ARRAY_CONCAT_AGG cannot be transpiled to DuckDB")?;
        this = required(&mut g.ast, this, "this")?;
    }
    let inner = match g.ast.is(this, Kind::Order) {
        true => required(&mut g.ast, this, "this")?,
        false => this,
    };
    let condition = where_not_null(g, inner);
    let list = node1(&mut g.ast, Kind::ArrayAgg, this);
    let node = node2(&mut g.ast, Kind::Filter, list, condition);
    g.func("FLATTEN", &[node.into()])
}

// py: generators/duckdb.py::DuckDBGenerator.arrayall_sql
pub(super) fn array_all(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let predicate = required(&mut g.ast, id, "expression")?;
    let transform = node2(&mut g.ast, Kind::Transform, this, predicate);
    let [a, b] = ["_a", "_b"].map(|name| g.ast.identifier(name, None));
    let both = g.ast.and_(&[a, b], true, true)?;
    let args = [("this", both.into()), ("expressions", vec![a, b].into())];
    let reduce = g.ast.create(Kind::Lambda, args);
    let yes = boolean(&mut g.ast, true);
    g.func("LIST_REDUCE", &[transform.into(), reduce.into(), yes.into()])
}

// py: generators/duckdb.py::DuckDBGenerator.arraytostring_sql
pub(super) fn array_to_string(g: &mut Generator, id: NodeId) -> Sql {
    let null_value = g.ast.child(id, "null");
    let this = required(&mut g.ast, id, "this")?;
    let delimiter = required(&mut g.ast, id, "expression")?;
    let empty = g.flag(id, "null_is_empty");
    if !empty && null_value.is_none() {
        return g.func("ARRAY_TO_STRING", &[this.into(), delimiter.into()]);
    }
    let x = g.ast.identifier("x", None);
    let source = match empty {
        true => g.ast.copy(this),
        false => this,
    };
    let text = cast(&mut g.ast, x, DType::TEXT)?;
    let fallback = match null_value.filter(|_| !empty) {
        Some(value) => value,
        None => g.ast.string(""),
    };
    let args = [("this", text.into()), ("expressions", vec![fallback].into())];
    let coalesce = g.ast.create(Kind::Coalesce, args);
    let args = [("this", coalesce.into()), ("expressions", vec![x].into())];
    let lambda = g.ast.create(Kind::Lambda, args);
    let transform = node2(&mut g.ast, Kind::Transform, source, lambda);
    let joined = node2(&mut g.ast, Kind::ArrayToString, transform, delimiter);
    if empty && g.flag(id, "null_delim_is_null") {
        let copy = g.ast.copy(delimiter);
        let missing = is_null(&mut g.ast, copy);
        let then = null(&mut g.ast);
        let node = case(&mut g.ast, None, &[(missing, then)], Some(joined))?;
        return g.sql(node);
    }
    g.sql(joined)
}

// py: generators/duckdb.py::DuckDBGenerator.groupconcat_sql
pub(super) fn group_concat(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "null_separator_is_empty")
        && let Some(separator) = g.ast.child(id, "separator")
        && !g.ast.is_string(separator)
    {
        let empty = g.ast.string("");
        let args = [("this", separator.into()), ("expressions", vec![empty].into())];
        let coalesce = g.ast.create(Kind::Coalesce, args);
        g.ast.set(id, "separator", coalesce);
    }
    let options = helpers::GroupConcat {
        within_group: false,
        ..Default::default()
    };
    helpers::groupconcat_sql(g, id, options)
}

// py: generators/duckdb.py::DuckDBGenerator.withingroup_sql
pub(super) fn within_group(g: &mut Generator, id: NodeId) -> Sql {
    let func = required(&mut g.ast, id, "this")?;
    if g.ast.is(func, Kind::ArrayAgg) {
        let Some(order) = g
            .ast
            .child(id, "expression")
            .filter(|&o| g.ast.is(o, Kind::Order))
        else {
            return g.sql(func);
        };
        let original = required(&mut g.ast, func, "this")?;
        let copy = g.ast.copy(original);
        let orders = helpers::nodes(&g.ast, order, "expressions");
        let args = [("this", copy.into()), ("expressions", orders.into())];
        let ordered = g.ast.create(Kind::Order, args);
        g.ast.set(func, "this", ordered);
        let sql = g.function_fallback_sql(func)?;
        return g.add_arrayagg_null_filter(sql, func, Some(original));
    }
    let expression = g.sql_key(id, "expression")?;
    if g.ast.is_any(func, &[Kind::PercentileCont, Kind::PercentileDisc])
        && let Some(ordered) = g.ast.find(id, &[Kind::Ordered], true)
    {
        let fraction = arg(&g.ast, func, "this");
        let column = arg(&g.ast, ordered, "this");
        g.ast.set(func, "expression", fraction);
        g.ast.set(func, "this", column);
    }
    let this = g.sql_key(id, "this")?;
    let this = this.strip_suffix(')').unwrap_or(&this);
    Ok(format!("{this}{expression})"))
}

/// `IGNORE_RESPECT_NULLS_WINDOW_FUNCTIONS`.
fn takes_nulls_clause(g: &Generator, id: NodeId) -> bool {
    g.ast.is_any(
        id,
        &[
            Kind::FirstValue,
            Kind::Lag,
            Kind::LastValue,
            Kind::Lead,
            Kind::NthValue,
        ],
    )
}

// py: generators/duckdb.py::DuckDBGenerator.ignorenulls_sql
pub(super) fn ignore_nulls(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = required(&mut g.ast, id, "this")?;
    if takes_nulls_clause(g, this) {
        return g.nulls_sql(id);
    }
    if g.ast.is(this, Kind::ArrayAgg) {
        g.ast.set(this, "nulls_excluded", true);
        return g.sql(this);
    }
    if g.ast.is(this, Kind::First) {
        let value = required(&mut g.ast, this, "this")?;
        this = node1(&mut g.ast, Kind::AnyValue, value);
    }
    if !g.ast.is_any(this, &[Kind::AnyValue, Kind::ApproxQuantiles]) {
        g.unsupported("IGNORE NULLS is not supported for non-window functions.")?;
    }
    g.sql(this)
}

// py: generators/duckdb.py::DuckDBGenerator.respectnulls_sql
pub(super) fn respect_nulls(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    if takes_nulls_clause(g, this) {
        return g.nulls_sql(id);
    }
    g.unsupported("RESPECT NULLS is not supported for non-window functions.")?;
    g.sql(this)
}

// py: generators/duckdb.py::DuckDBGenerator.countif_sql
pub(super) fn count_if(g: &mut Generator, id: NodeId) -> Sql {
    if g.dialect.version < (1, 2, 0) {
        return helpers::count_if_to_sum(g, id);
    }
    let this = required(&mut g.ast, id, "this")?;
    let mut node = id;
    if g.flag(id, "zero_on_all_null") && !g.ast.is(this, Kind::Distinct) {
        given(&g.ast, [this])?;
        let paren = g.ast.paren(this, true);
        let yes = boolean(&mut g.ast, true);
        let checked = g.ast.is_(paren, &Convert::Node(yes));
        node = node1(&mut g.ast, Kind::CountIf, checked);
    }
    g.function_fallback_sql(node)
}

// py: generators/duckdb.py::_arg_max_or_min_sql
pub(super) fn arg_max_or_min(g: &mut Generator, id: NodeId) -> Sql {
    if !g.flag(id, "include_nulls") {
        return g.function_fallback_sql(id);
    }
    if let Some(sql) = super::methods::wrapped_aggregate(g, id)? {
        return Ok(sql);
    }
    let name = match g.ast[id].kind {
        Kind::ArgMax => "ARG_MAX_NULL",
        _ => "ARG_MIN_NULL",
    };
    call(g, id, name, &["this", "expression"])
}

// py: generators/duckdb.py::_boolxor_agg_sql
pub(super) fn bool_xor_agg(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = required(&mut g.ast, id, "this")?;
    if !is_missing(&g.ast, this) && !g.ast.is_type(this, &[DType::BOOLEAN]) {
        this = cast(&mut g.ast, this, DType::BOOLEAN)?;
    }
    let count = node1(&mut g.ast, Kind::CountIf, this);
    let one = num(&mut g.ast, 1);
    let node = node2(&mut g.ast, Kind::EQ, count, one);
    g.sql(node)
}

// py: generators/duckdb.py::_regr_val_sql
pub(super) fn regr_val(g: &mut Generator, id: NodeId) -> Sql {
    let y = required(&mut g.ast, id, "this")?;
    let x = required(&mut g.ast, id, "expression")?;
    let (checked, returned) = match g.ast.is(id, Kind::RegrValx) {
        true => (y, x),
        false => (x, y),
    };
    let checked = g.ast.copy(checked);
    let missing = null(&mut g.ast);
    let condition = node2(&mut g.ast, Kind::Is, checked, missing);
    let then = null(&mut g.ast);
    let returned = g.ast.copy(returned);
    let node = if_(&mut g.ast, condition, then, returned);
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.mapcontainskey_sql
pub(super) fn map_contains_key(g: &mut Generator, id: NodeId) -> Sql {
    let key = required(&mut g.ast, id, "key")?;
    let keys = template(&mut g.ast, "MAP_KEYS(:m)", &[("m", key)])?;
    let this = arg(&g.ast, id, "this");
    g.func("ARRAY_CONTAINS", &[keys.into(), this])
}

// py: generators/duckdb.py::DuckDBGenerator.objectinsert_sql
pub(super) fn object_insert(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let key = g
        .ast
        .child(id, "key")
        .map_or_else(String::new, |k| g.ast.name(k).to_owned());
    let value = g.sql_key(id, "value")?;
    let pair = format!("{key} := {value}");
    if g.ast.is(this, Kind::Struct) && g.ast.expressions(this).is_empty() {
        return g.func("STRUCT_PACK", &[pair.into()]);
    }
    g.func("STRUCT_INSERT", &[this.into(), pair.into()])
}

// py: generators/duckdb.py::DuckDBGenerator.split_sql
pub(super) fn split(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let delimiter = required(&mut g.ast, id, "expression")?;
    let args = [("a", this), ("b", delimiter)];
    let base = template(&mut g.ast, "STR_SPLIT(:a, :b)", &args)?;
    let mut branches = Vec::new();
    if g.flag(id, "null_returns_null") {
        let missing = is_null(&mut g.ast, delimiter);
        branches.push((missing, null(&mut g.ast)));
    }
    if g.flag(id, "empty_delimiter_returns_whole") {
        let copy = g.ast.copy(this);
        let whole = g
            .ast
            .create(Kind::Array, [("expressions", vec![copy].into())]);
        let empty = g.ast.string("");
        let condition = g
            .ast
            .binop(delimiter, Kind::EQ, &Convert::Node(empty), false);
        branches.push((condition, whole));
    }
    if branches.is_empty() {
        return g.sql(base);
    }
    let node = case(&mut g.ast, None, &branches, Some(base))?;
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.splitpart_sql
pub(super) fn split_part(g: &mut Generator, id: NodeId) -> Sql {
    let text = required(&mut g.ast, id, "this")?;
    let (Some(delimiter), Some(mut index)) = (
        g.ast.child(id, "delimiter"),
        g.ast.child(id, "part_index"),
    ) else {
        return g.function_fallback_sql(id);
    };
    if g.flag(id, "part_index_zero_as_one") {
        let zero = num(&mut g.ast, 0);
        let condition = g.ast.binop(index, Kind::EQ, &Convert::Node(zero), false);
        let one = num(&mut g.ast, 1);
        let chosen = case(&mut g.ast, None, &[(condition, one)], Some(index))?;
        index = g.ast.paren(chosen, false);
    }
    let base = helpers::anonymous(&mut g.ast, "SPLIT_PART", vec![text, delimiter, index].into());
    if !g.flag(id, "empty_delimiter_returns_whole") {
        return g.sql(base);
    }
    let one = num(&mut g.ast, 1);
    let first = g.ast.binop(index, Kind::EQ, &Convert::Node(one), false);
    let minus = num(&mut g.ast, -1);
    let last = g.ast.binop(index, Kind::EQ, &Convert::Node(minus), false);
    let either = g.ast.or_(&[first, last], true, true)?;
    let empty = g.ast.string("");
    let whole = case(&mut g.ast, None, &[(either, text)], Some(empty))?;
    let whole = g.ast.paren(whole, false);
    let empty = g.ast.string("");
    let condition = g
        .ast
        .binop(delimiter, Kind::EQ, &Convert::Node(empty), false);
    let node = case(&mut g.ast, None, &[(condition, whole)], Some(base))?;
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.unnest_sql
pub(super) fn unnest(g: &mut Generator, id: NodeId) -> Sql {
    // Python appends to a fresh list when there are no expressions, which is lost
    if g.flag(id, "explode_array") {
        let depth = var(&mut g.ast, "max_depth");
        let two = num(&mut g.ast, 2);
        let option = node2(&mut g.ast, Kind::Kwarg, depth, two);
        if !g.ast.expressions(id).is_empty() {
            g.ast.append(id, "expressions", option);
        }
        let mut alias = g.ast.child(id, "alias");
        if let Some(table) = alias
            && g.ast.is(table, Kind::TableAlias)
        {
            g.ast.set(id, "alias", Value::None);
            if let Some(&column) = helpers::nodes(&g.ast, table, "columns").first() {
                alias = Some(node1(&mut g.ast, Kind::TableAlias, column));
            }
        }
        let sql = g.unnest_sql(id)?;
        let sql = var(&mut g.ast, &sql);
        let select = g.ast.create(Kind::Select, [("expressions", vec![sql].into())]);
        let args = [("this", select.into()), ("alias", alias.into())];
        let subquery = g.ast.create(Kind::Subquery, args);
        return g.sql(subquery);
    }
    if let Some(query) = transforms::unnest_with_offset(&mut g.ast, id, false, None)? {
        return g.sql(query);
    }
    g.unnest_sql(id)
}

