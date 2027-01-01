//! Rewrites an annotated expression tree into a standard form.

use super::annotate_types::annotate_types;
use super::schema::MappingSchema;
use super::simplify::{TEMPORAL_TYPES, TEXT_TYPES, is_date_unit};
use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::expressions::Convert;
use crate::helper::{is_iso_date, is_iso_datetime};

const COERCIBLE_DATE_OPS: [Kind; 10] = [
    Kind::Add,
    Kind::Sub,
    Kind::EQ,
    Kind::NEQ,
    Kind::GT,
    Kind::GTE,
    Kind::LT,
    Kind::LTE,
    Kind::NullSafeEQ,
    Kind::NullSafeNEQ,
];

/// All expression types that any of the functions below can act on.
const CANONICALIZE_TYPES: [Kind; 16] = [
    Kind::Date,
    Kind::TsOrDsToDate,
    Kind::Timestamp,
    Kind::Between,
    Kind::Extract,
    Kind::DateAdd,
    Kind::DateSub,
    Kind::DateTrunc,
    Kind::DateDiff,
    Kind::Cast,
    Kind::Connector,
    Kind::Not,
    Kind::If,
    Kind::Where,
    Kind::Having,
    Kind::Ordered,
];

// py: expressions/datatypes.py::DataType.INTEGER_TYPES
const INTEGER_TYPES: [DType; 16] = [
    DType::BIGINT,
    DType::BIGNUM,
    DType::INT,
    DType::INT128,
    DType::INT256,
    DType::MEDIUMINT,
    DType::SMALLINT,
    DType::TINYINT,
    DType::UBIGINT,
    DType::UINT,
    DType::UINT128,
    DType::UINT256,
    DType::UMEDIUMINT,
    DType::USMALLINT,
    DType::UTINYINT,
    DType::BIT,
];

/// Converts a sql expression into a standard form. It expects an annotated tree.
// py: optimizer/canonicalize.py::canonicalize
pub fn canonicalize(
    ast: &mut Ast,
    expression: NodeId,
    dialect: &Dialect,
) -> Result<NodeId, SqlglotError> {
    let mut failed = None;
    let new = ast.replace_tree(
        expression,
        |ast, node| match canonicalize_node(ast, node, dialect) {
            Ok(new) => Value::Node(new),
            Err(error) => {
                failed.get_or_insert(error);
                Value::Node(node)
            }
        },
        |_| false,
    );
    match failed {
        Some(error) => Err(error),
        None => Ok(new.as_node().unwrap_or(expression)),
    }
}

// py: optimizer/canonicalize.py::canonicalize._canonicalize
fn canonicalize_node(
    ast: &mut Ast,
    mut expression: NodeId,
    dialect: &Dialect,
) -> Result<NodeId, SqlglotError> {
    if !ast.is_any(expression, &CANONICALIZE_TYPES) && !ast.is_any(expression, &COERCIBLE_DATE_OPS)
    {
        return Ok(expression);
    }
    expression = add_text_to_concat(ast, expression);
    expression = replace_date_funcs(ast, expression, dialect)?;
    expression = coerce_type(ast, expression, dialect.promote_to_inferred_datetime_type)?;
    expression = remove_redundant_casts(ast, expression);
    expression = ensure_bools(ast, expression, replace_int_predicate);
    Ok(remove_ascending_order(ast, expression))
}

/// `node.type.this` of an annotated node.
fn dtype(ast: &Ast, node: NodeId) -> Option<DType> {
    ast.type_of(node)
        .and_then(|data_type| ast.this(data_type).as_dtype())
}

fn has_type(ast: &Ast, node: NodeId, types: &[DType]) -> bool {
    dtype(ast, node).is_some_and(|dtype| types.contains(&dtype))
}

// py: optimizer/canonicalize.py::add_text_to_concat
fn add_text_to_concat(ast: &mut Ast, node: NodeId) -> NodeId {
    let operands = ast.child(node, "this").zip(ast.child(node, "expression"));
    let Some((left, right)) = operands else {
        return node;
    };
    if !(ast.is(node, Kind::Add) && has_type(ast, node, &TEXT_TYPES)) {
        return node;
    }
    // Dialects that concatenate strings with + do not coalesce NULLs
    let args = [
        ("expressions", Value::List(vec![left.into(), right.into()])),
        ("coalesce", false.into()),
    ];
    ast.create(Kind::Concat, args)
}

fn cast(ast: &mut Ast, node: NodeId, to: DType) -> Result<NodeId, SqlglotError> {
    Ok(ast.cast(node, &Value::DType(to), &[], true)?)
}

// py: optimizer/canonicalize.py::replace_date_funcs
fn replace_date_funcs(
    ast: &mut Ast,
    node: NodeId,
    dialect: &Dialect,
) -> Result<NodeId, SqlglotError> {
    let Some(this) = ast.child(node, "this") else {
        return Ok(node);
    };
    if ast.is_any(node, &[Kind::Date, Kind::TsOrDsToDate])
        && ast.expressions(node).is_empty()
        && !ast.get(node, "zone").truthy()
        && ast.is_string(this)
        && is_iso_date(ast.name(this))
    {
        return cast(ast, this, DType::DATE);
    }
    if ast.is(node, Kind::Timestamp) && !ast.get(node, "zone").truthy() {
        if ast.type_of(node).is_none() {
            let mut schema = MappingSchema::empty(dialect.clone())?;
            annotate_types(ast, node, &mut schema, true)?;
        }
        let data_type = ast.type_of(node);
        let to = data_type.map_or(Value::DType(DType::TIMESTAMP), Value::Node);
        return Ok(ast.cast(this, &to, &[], true)?);
    }
    Ok(node)
}

// py: optimizer/canonicalize.py::coerce_type
fn coerce_type(
    ast: &mut Ast,
    node: NodeId,
    promote_to_inferred_datetime_type: bool,
) -> Result<NodeId, SqlglotError> {
    let this = ast.child(node, "this");
    let other = ast.child(node, "expression");
    if ast.is_any(node, &COERCIBLE_DATE_OPS) {
        if let Some((left, right)) = this.zip(other) {
            coerce_date(ast, left, right, promote_to_inferred_datetime_type)?;
        }
    } else if ast.is(node, Kind::Between) {
        if let Some((this, low)) = this.zip(ast.child(node, "low")) {
            coerce_date(ast, this, low, promote_to_inferred_datetime_type)?;
        }
    } else if ast.is(node, Kind::Extract)
        && let Some(other) = other
        && !ast.is_type(other, &TEMPORAL_TYPES)
    {
        replace_cast(ast, other, &Value::DType(DType::DATETIME))?;
    } else if ast.is_any(node, &[Kind::DateAdd, Kind::DateSub, Kind::DateTrunc]) {
        let (unit, promote) = (ast.child(node, "unit"), ast.is(node, Kind::DateTrunc));
        if let Some(this) = this {
            coerce_timeunit_arg(ast, this, unit, promote)?;
        }
    } else if ast.is(node, Kind::DateDiff) {
        coerce_datediff_args(ast, node)?;
    }
    Ok(node)
}

// py: optimizer/canonicalize.py::remove_redundant_casts
fn remove_redundant_casts(ast: &mut Ast, expression: NodeId) -> NodeId {
    let Some(this) = ast.child(expression, "this") else {
        return expression;
    };
    let Some(this_type) = ast.type_of(this) else {
        return expression;
    };
    let is_redundant = (ast.is(expression, Kind::Cast)
        && ast
            .child(expression, "to")
            .is_some_and(|to| ast.eq(to, this_type))
        // A literal's cast is not redundant: `0.3` is typed DOUBLE but read as a decimal, `3` adapts
        // to a smaller column where `CAST(3 AS INT)` does not, and `ORDER BY 1` is a position
        && !ast.is_number(ast.unnest(this)))
        || (ast.is_any(expression, &[Kind::Date, Kind::TsOrDsToDate])
            && has_type(ast, this, &[DType::DATE])
            && ast.expressions(this_type).is_empty());
    match is_redundant {
        true => ast.paren(this, false),
        false => expression,
    }
}

// py: optimizer/canonicalize.py::ensure_bools
pub fn ensure_bools(
    ast: &mut Ast,
    expression: NodeId,
    replace_func: fn(&mut Ast, NodeId),
) -> NodeId {
    let this = ast.child(expression, "this");
    let is_case_value = |ast: &Ast| {
        ast[expression]
            .parent
            .is_some_and(|parent| ast.is(parent, Kind::Case) && ast.get(parent, "this").truthy())
    };
    let mut targets = Vec::new();
    if ast.is(expression, Kind::Connector) {
        targets.extend(this);
        targets.extend(ast.child(expression, "expression"));
    } else if ast.is_any(expression, &[Kind::Not, Kind::Where, Kind::Having])
        // We can't replace num in CASE x WHEN num ..., because it's not the full predicate
        || (ast.is(expression, Kind::If) && !is_case_value(ast))
    {
        targets.extend(this);
    }
    for target in targets {
        replace_func(ast, target);
    }
    expression
}

// py: optimizer/canonicalize.py::remove_ascending_order
fn remove_ascending_order(ast: &mut Ast, expression: NodeId) -> NodeId {
    if ast.is(expression, Kind::Ordered) && ast.get(expression, "desc") == &Value::Bool(false) {
        ast.set(expression, "desc", Value::None);
    }
    expression
}

// py: optimizer/annotate_types.py::_build_coerces_to
/// Whether temporal type `from` coerces to `to`, i.e. `to` ranks earlier in `TIMELIKE`.
fn coerces_to(from: DType, to: DType) -> bool {
    const TIMELIKE: [DType; 5] = [
        DType::TIMESTAMPLTZ,
        DType::TIMESTAMPTZ,
        DType::TIMESTAMP,
        DType::DATETIME,
        DType::DATE,
    ];
    let rank = |dtype| TIMELIKE.iter().position(|item| *item == dtype);
    rank(from).zip(rank(to)).is_some_and(|(from, to)| to < from)
}

// py: optimizer/canonicalize.py::_coerce_date
fn coerce_date(
    ast: &mut Ast,
    a: NodeId,
    b: NodeId,
    promote_to_inferred_datetime_type: bool,
) -> Result<(), SqlglotError> {
    for (mut a, b) in [(a, b), (b, a)] {
        if ast.is(b, Kind::Interval) {
            let unit = ast.child(b, "unit");
            a = coerce_timeunit_arg(ast, a, unit, false)?;
        }
        let temporal = ast.type_of(a).zip(dtype(ast, a));
        let Some((data_type, a_type)) = temporal.filter(|(_, t)| TEMPORAL_TYPES.contains(t)) else {
            continue;
        };
        if !has_type(ast, b, &TEXT_TYPES) {
            continue;
        }
        // `a.type` itself, unless the other side decides
        let mut target_type = Value::Node(data_type);
        if promote_to_inferred_datetime_type {
            // A non-datetime string operand is promoted to DATETIME to avoid truncation
            let mut b_type = DType::DATETIME;
            if ast.is_string(b) {
                let date_text = ast.name(b);
                b_type = if is_iso_date(date_text) {
                    DType::DATE
                } else if is_iso_datetime(date_text) {
                    DType::DATETIME
                } else {
                    a_type
                };
            }
            if coerces_to(a_type, b_type) {
                target_type = Value::DType(b_type);
            }
        }
        if matches!(target_type, Value::DType(_)) {
            replace_cast(ast, a, &target_type)?;
        }
        replace_cast(ast, b, &target_type)?;
    }
    Ok(())
}

// py: optimizer/canonicalize.py::_coerce_timeunit_arg
fn coerce_timeunit_arg(
    ast: &mut Ast,
    arg: NodeId,
    unit: Option<NodeId>,
    promote_date: bool,
) -> Result<NodeId, SqlglotError> {
    if ast.type_of(arg).is_none() {
        return Ok(arg);
    }
    let to = if has_type(ast, arg, &TEXT_TYPES) {
        let date_text = ast.name(arg);
        let is_date = is_iso_date(date_text);
        if is_date && is_date_unit(ast, unit) {
            Some(DType::DATE)
        } else {
            // An ISO date is also an ISO datetime, but not vice versa
            (is_date || is_iso_datetime(date_text)).then_some(DType::DATETIME)
        }
    } else {
        let promote = promote_date && ast.is_type(arg, &[DType::DATE]) && !is_date_unit(ast, unit);
        promote.then_some(DType::DATETIME)
    };
    match to {
        Some(to) => replace_cast(ast, arg, &Value::DType(to)),
        None => Ok(arg),
    }
}

// py: optimizer/canonicalize.py::_coerce_datediff_args
fn coerce_datediff_args(ast: &mut Ast, node: NodeId) -> Result<(), SqlglotError> {
    let args = [ast.child(node, "this"), ast.child(node, "expression")];
    for e in args.into_iter().flatten() {
        if !has_type(ast, e, &TEMPORAL_TYPES) {
            replace_cast(ast, e, &Value::DType(DType::DATETIME))?;
        }
    }
    Ok(())
}

// py: optimizer/canonicalize.py::_replace_cast
fn replace_cast(ast: &mut Ast, node: NodeId, to: &Value) -> Result<NodeId, SqlglotError> {
    let copy = ast.copy(node);
    let new = ast.cast(copy, to, &[], true)?;
    ast.replace(node, new);
    Ok(new)
}

/// Turns an integer predicate into `x <> 0`, as Presto needs.
// py: optimizer/canonicalize.py::_replace_int_predicate
fn replace_int_predicate(ast: &mut Ast, expression: NodeId) {
    ferrosql_sql::helper::maybe_grow(|| {
        if ast.is(expression, Kind::Coalesce) {
            let children: Vec<_> = ast.iter_expressions(expression).collect();
            for child in children {
                replace_int_predicate(ast, child);
            }
        } else if has_type(ast, expression, &INTEGER_TYPES) {
            let zero = Convert::Node(ast.literal_number("0"));
            let new = ast.binop(expression, Kind::NEQ, &zero, false);
            ast.replace(expression, new);
        }
    })
}
