//! The functions `data.rs` names: the lambdas of `typing/__init__.py` that are not data, and the
//! named annotators of the dialect files.

use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::expressions::Name;
use crate::optimizer::annotate_types::{
    BINARY_TYPES, FLOAT_TYPES, Res, TEMPORAL_TYPES, TEXT_TYPES, Ty, TypeAnnotator, integer_types,
    numeric_types,
};
use crate::optimizer::scope::expr_error;

type A<'a, 'b> = &'a mut TypeAnnotator<'b>;

const DATE_PARTS: [&str; 5] = ["DAY", "WEEK", "MONTH", "QUARTER", "YEAR"];

fn union(types: &[DType], more: &[DType]) -> Vec<DType> {
    [types, more].concat()
}

fn is_literal(a: &TypeAnnotator<'_>, node: NodeId) -> bool {
    a.ast.is(node, Kind::Literal)
}

/// `expression.this.is_type(...)`.
fn this_is(a: &TypeAnnotator<'_>, e: NodeId, dtypes: &[DType]) -> Res<bool> {
    Ok(a.is_type(a.this(e)?, dtypes))
}

fn set_this_type(a: A, e: NodeId) -> Res<()> {
    let ty = Ty::from(a.ty(a.this(e)?));
    a.set_type(e, ty)
}

fn by_this(a: A, e: NodeId) -> Res<()> {
    a.annotate_by_args(e, &["this"], false, false)
}

fn from_str_type(a: A, e: NodeId, sql: &str) -> Res<()> {
    let dialect = a.dialect.clone();
    let dtype = a.from_str(sql, &dialect)?;
    a.set_type(e, Ty::N(dtype))
}

/// `int(node.to_py())` of a signed number literal.
fn int_value(a: &TypeAnnotator<'_>, mut node: NodeId) -> Option<i128> {
    let mut negated = false;
    while a.ast.is(node, Kind::Neg) {
        negated = !negated;
        node = a.ast.child(node, "this")?;
    }
    Some(TypeAnnotator::int_of(a.ast.name(node), negated))
}

// ---- methods ----

pub(super) use methods::*;

mod methods {
    use super::{A, NodeId, Res};

    macro_rules! methods {
        ($($name:ident => $method:ident),* $(,)?) => {
            $(pub(in crate::optimizer::typing) fn $name(a: A, e: NodeId) -> Res<()> {
                a.$method(e)
            })*
        };
    }

    methods!(
        binary => annotate_binary,
        unary => annotate_unary,
        by_array_element => annotate_by_array_element,
        timeunit => annotate_timeunit,
        map => annotate_map,
        bracket => annotate_bracket,
        dot => annotate_dot,
        explode => annotate_explode,
        extract => annotate_extract,
        literal => annotate_literal,
        r#struct => annotate_struct,
        to_map => annotate_to_map,
        unnest => annotate_unnest,
        within_group => annotate_within_group,
        subquery => annotate_subquery,
    );
}

pub(super) fn div(a: A, e: NodeId) -> Res<()> {
    a.annotate_div(e, false)
}

pub(super) fn coercing_div(a: A, e: NodeId) -> Res<()> {
    a.annotate_div(e, true)
}

pub(super) fn literal_type(a: A, e: NodeId) -> Res<()> {
    let dtype = a.ast.literal_type(e);
    a.set_type(e, dtype)
}

pub(super) fn udf(a: A, e: NodeId) -> Res<()> {
    let found = a.schema.get_udf_type(a.ast, e)?;
    let found = found.map(|node| a.ast.copy_from(&a.schema.types, node));
    a.set_type(e, Ty::from(found))
}

pub(super) fn to_type(a: A, e: NodeId) -> Res<()> {
    let to = a.ast.child(e, "to");
    a.set_type(e, Ty::from(to))
}

pub(super) fn case(a: A, e: NodeId) -> Res<()> {
    let ifs = a.nodes(e, "ifs");
    let mut branches: Vec<NodeId> = ifs
        .into_iter()
        .filter_map(|branch| a.ast.child(branch, "true"))
        .collect();
    branches.extend(a.ast.child(e, "default"));
    a.annotate_by_nodes(e, &branches, false, false)
}

pub(super) fn min_max(a: A, e: NodeId) -> Res<()> {
    let array = *a.ast.get(e, "count") != Value::None;
    a.annotate_by_args(e, &["this", "expressions"], false, array)
}

// ---- typing/__init__.py ----

// py: typing/__init__.py::annotate_signed_integer_literal
fn signed_integer_literal(a: A, e: NodeId, negated_operand: Option<NodeId>) -> Res<()> {
    let mut operand = negated_operand.unwrap_or(e);
    let mut negated = negated_operand.is_some();
    while a.ast.is(operand, Kind::Neg) {
        negated = !negated;
        operand = a.ast.unnest(a.this(operand)?);
    }
    if is_literal(a, operand) && !a.ast.is_string(operand) {
        let text = a.ast.name(operand);
        let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
        if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
            let value = TypeAnnotator::int_of(text, negated);
            a.set_meta(e, "nonnull", true);
            let dtype = a.integer_type_for_value(value);
            return a.set_type(e, dtype);
        }
    }
    match is_literal(a, e) {
        true => a.annotate_literal(e),
        false => a.annotate_unary(e),
    }
}

pub(super) fn typing_annotate_signed_integer_literal(a: A, e: NodeId) -> Res<()> {
    signed_integer_literal(a, e, None)
}

// py: typing/__init__.py::annotate_negated_literal
fn negated_literal(a: A, e: NodeId, promote_to_bigint: &[DType]) -> Res<()> {
    if is_literal(a, a.this(e)?) {
        return signed_integer_literal(a, e, None);
    }
    a.annotate_unary(e)?;
    if !promote_to_bigint.is_empty() && a.is_type(e, promote_to_bigint) {
        return a.set_type(e, DType::BIGINT);
    }
    Ok(())
}

pub(super) fn typing_annotate_negated_literal(a: A, e: NodeId) -> Res<()> {
    negated_literal(a, e, &[])
}

pub(super) fn doris_neg(a: A, e: NodeId) -> Res<()> {
    negated_literal(a, e, &[DType::TINYINT, DType::SMALLINT, DType::INT])
}

pub(super) fn singlestore_neg(a: A, e: NodeId) -> Res<()> {
    negated_literal(a, e, &[DType::UBIGINT])
}

// py: typing/__init__.py::_array_type
fn set_array_of(a: A, e: NodeId, element: Ty) -> Res<()> {
    let element = a.build(element);
    let array = a.nested(DType::ARRAY, vec![element]);
    a.set_type(e, Ty::N(array))
}

// py: typing/__init__.py::annotate_array_transform
fn array_transform(a: A, e: NodeId, lambda_arg: &str) -> Res<()> {
    let func = a.ast.child(e, lambda_arg);
    let body = func
        .filter(|&f| a.ast.is(f, Kind::Lambda))
        .and_then(|f| a.ast.child(f, "this"));
    let element = Ty::from(body.and_then(|body| a.ty(body)));
    set_array_of(a, e, element)
}

pub(super) fn typing_annotate_array_transform(a: A, e: NodeId) -> Res<()> {
    array_transform(a, e, "expression")
}

pub(super) fn zip_with(a: A, e: NodeId) -> Res<()> {
    array_transform(a, e, "function")
}

// py: typing/__init__.py::coerce_element_types
#[recursive::recursive]
fn coerce_element_types(a: A, type1: Ty, type2: Ty) -> Ty {
    let first = a.data_type(type1);
    let second = a.data_type(type2);
    let null = Some(DType::NULL);
    let member = |a: &TypeAnnotator<'_>, t| a.ast.this(t).as_dtype();
    if a.ast.eq(first, second) || member(a, second) == null {
        return Ty::N(first);
    }
    if member(a, first) == null {
        return Ty::N(second);
    }
    if a.is_type(first, &[DType::ARRAY]) && a.is_type(second, &[DType::ARRAY]) {
        let element1 = Ty::from(a.type_arg(first, 0));
        let element2 = Ty::from(a.type_arg(second, 0));
        let element = coerce_element_types(a, element1, element2);
        let element = a.build(element);
        return Ty::N(a.nested(DType::ARRAY, vec![element]));
    }
    if !a.ast.expressions(first).is_empty() || !a.ast.expressions(second).is_empty() {
        return Ty::D(DType::UNKNOWN);
    }
    let pair = member(a, first).zip(member(a, second));
    match pair {
        Some((t1, t2)) if a.coerces_into(t1, t2) => Ty::N(second),
        Some((t1, t2)) if a.coerces_into(t2, t1) => Ty::N(first),
        _ => Ty::D(DType::UNKNOWN),
    }
}

// py: typing/__init__.py::_common_element_type
fn common_element_type(a: A, types: Vec<Ty>) -> Ty {
    let mut common = None;
    for ty in types {
        common = Some(match common {
            None => ty,
            Some(common) => coerce_element_types(a, common, ty),
        });
    }
    common.unwrap_or(Ty::D(DType::UNKNOWN))
}

// py: typing/__init__.py::annotate_array_args
fn array_args(a: A, e: NodeId, args: &[NodeId]) -> Res<()> {
    let types = args
        .iter()
        .map(|&arg| a.element_type(arg, DType::ARRAY, 0))
        .collect();
    let element = common_element_type(a, types);
    set_array_of(a, e, element)
}

pub(super) fn array_union(a: A, e: NodeId) -> Res<()> {
    let args = [a.this(e)?, a.arg(e, "expression")?];
    array_args(a, e, &args)
}

pub(super) fn presto_array_args(a: A, e: NodeId) -> Res<()> {
    let args: Vec<NodeId> = a.ast.iter_expressions(e).collect();
    array_args(a, e, &args)
}

pub(super) fn array_distinct(a: A, e: NodeId) -> Res<()> {
    let element = a.element_type(a.this(e)?, DType::ARRAY, 0);
    set_array_of(a, e, element)
}

pub(super) fn array_unique_agg(a: A, e: NodeId) -> Res<()> {
    let element = Ty::from(a.ty(a.this(e)?));
    set_array_of(a, e, element)
}

pub(super) fn map_keys(a: A, e: NodeId) -> Res<()> {
    let element = a.element_type(a.this(e)?, DType::MAP, 0);
    set_array_of(a, e, element)
}

pub(super) fn map_values(a: A, e: NodeId) -> Res<()> {
    let element = a.element_type(a.this(e)?, DType::MAP, 1);
    set_array_of(a, e, element)
}

// py: typing/__init__.py::_annotate_array_with_value
pub(super) fn typing_annotate_array_with_value(a: A, e: NodeId) -> Res<()> {
    let element = a.element_type(a.this(e)?, DType::ARRAY, 0);
    let value = a.arg(e, "expression")?;
    let value = Ty::from(a.ty(value));
    let element = coerce_element_types(a, element, value);
    set_array_of(a, e, element)
}

// py: typing/__init__.py::_annotate_array
pub(super) fn typing_annotate_array(a: A, e: NodeId) -> Res<()> {
    let elements = a.expressions(e);
    if elements.len() > 1 && elements.iter().all(|&x| a.is_type(x, &[DType::ARRAY])) {
        let types = elements.iter().map(|&x| Ty::from(a.ty(x))).collect();
        let element = common_element_type(a, types);
        return set_array_of(a, e, element);
    }
    a.annotate_by_args(e, &["expressions"], false, true)
}

// py: typing/__init__.py::_annotate_flatten
pub(super) fn typing_annotate_flatten(a: A, e: NodeId) -> Res<()> {
    let element = match a.element_type(a.this(e)?, DType::ARRAY, 0) {
        Ty::N(inner) if a.is_type(inner, &[DType::ARRAY]) => Ty::from(a.type_arg(inner, 0)),
        _ => Ty::D(DType::UNKNOWN),
    };
    set_array_of(a, e, element)
}

// py: typing/__init__.py::annotate_binary_concat
pub(super) fn typing_annotate_binary_concat(a: A, e: NodeId) -> Res<()> {
    let binary = a
        .ast
        .iter_expressions(e)
        .any(|arg| a.is_type(arg, BINARY_TYPES));
    let dtype = if binary {
        DType::BINARY
    } else {
        DType::VARCHAR
    };
    a.set_type(e, dtype)
}

// py: typing/__init__.py::annotate_by_numeric_arg
pub(super) fn typing_annotate_by_numeric_arg(a: A, e: NodeId) -> Res<()> {
    let kept = union(&numeric_types(), &[DType::UNKNOWN]);
    match this_is(a, e, &kept)? {
        true => set_this_type(a, e),
        false => a.set_type(e, DType::INT),
    }
}

// py: typing/__init__.py::annotate_int_as_double
pub(super) fn typing_annotate_int_as_double(a: A, e: NodeId) -> Res<()> {
    match this_is(a, e, &union(&integer_types(), TEXT_TYPES))? {
        true => a.set_type(e, DType::DOUBLE),
        false => set_this_type(a, e),
    }
}

// ---- typing/hive.py, spark2.py ----

// py: typing/hive.py::_annotate_floor_ceil
pub(super) fn hive_annotate_floor_ceil(a: A, e: NodeId) -> Res<()> {
    let this = a.this(e)?;
    let unknown = *a.ast.get(e, "decimals") != Value::None
        || a.is_type(this, &[DType::DECIMAL, DType::UNKNOWN])
        || a.ast.is_number(a.ast.unnest(this));
    let dtype = if unknown {
        DType::UNKNOWN
    } else {
        DType::BIGINT
    };
    a.set_type(e, dtype)
}

// py: typing/spark2.py::_annotate_by_similar_args
fn by_similar_args(a: A, e: NodeId, keys: &[&str]) -> Res<()> {
    let mut args = Vec::new();
    for key in keys {
        match a.ast.get(e, key) {
            Value::Node(node) => args.push(*node),
            Value::List(items) => args.extend(items.iter().filter_map(Value::as_node)),
            _ => {}
        }
    }
    let skipped = [DType::UNKNOWN, DType::ARRAY, DType::BINARY];
    let dtype = if !args.is_empty() && args.iter().all(|&x| a.is_type(x, &[DType::BINARY])) {
        DType::BINARY
    } else if args
        .iter()
        .any(|&x| a.ty(x).is_some() && !a.is_type(x, &skipped))
    {
        DType::TEXT
    } else {
        DType::UNKNOWN
    };
    a.set_type(e, dtype)
}

pub(super) fn spark2_pad(a: A, e: NodeId) -> Res<()> {
    by_similar_args(a, e, &["this", "fill_pattern"])
}

pub(super) fn spark2_concat(a: A, e: NodeId) -> Res<()> {
    let args = a.expressions(e);
    if args.iter().all(|&x| a.is_type(x, &[DType::ARRAY])) {
        return array_args(a, e, &args);
    }
    by_similar_args(a, e, &["expressions"])
}

pub(super) fn spark2_approx_quantile(a: A, e: NodeId) -> Res<()> {
    let array = a.is_type(a.arg(e, "quantile")?, &[DType::ARRAY]);
    a.annotate_by_args(e, &["this"], false, array)
}

// ---- typing/presto.py ----

// py: typing/presto.py::_annotate_approx_percentile
pub(super) fn presto_annotate_approx_percentile(a: A, e: NodeId) -> Res<()> {
    let value = if this_is(a, e, &union(&integer_types(), &[DType::NULL]))? {
        DType::BIGINT
    } else if this_is(a, e, &[DType::FLOAT, DType::DECIMAL])? {
        DType::FLOAT
    } else {
        DType::DOUBLE
    };
    if a.is_type(a.arg(e, "quantile")?, &[DType::ARRAY]) {
        return set_array_of(a, e, Ty::D(value));
    }
    a.set_type(e, value)
}

// py: typing/presto.py::_array_depth
fn array_depth(a: &TypeAnnotator<'_>, mut dtype: Option<NodeId>) -> i64 {
    let mut depth = 0;
    while let Some(node) = dtype.filter(|&node| a.is_type(node, &[DType::ARRAY])) {
        dtype = a.type_arg(node, 0);
        depth += 1;
    }
    depth
}

// py: typing/presto.py::_annotate_concat
pub(super) fn presto_annotate_concat(a: A, e: NodeId) -> Res<()> {
    let args = a.expressions(e);
    if args.iter().any(|&x| a.is_type(x, &[DType::ARRAY])) {
        let depth = match args[..] {
            [first, second] => array_depth(a, a.ty(first)) - array_depth(a, a.ty(second)),
            _ => 0,
        };
        if depth.abs() == 1 {
            let (array, element) = match depth == 1 {
                true => (args[0], args[1]),
                false => (args[1], args[0]),
            };
            let first = a.element_type(array, DType::ARRAY, 0);
            let second = Ty::from(a.ty(element));
            let common = coerce_element_types(a, first, second);
            set_array_of(a, e, common)?;
        } else {
            array_args(a, e, &args)?;
        }
        if let Some(found) = a.ty(e)
            && !a
                .ast
                .find_all(found, &[Kind::DataType], true)
                .any(|t| matches!(a.ast.this(t).as_dtype(), Some(DType::UNKNOWN | DType::NULL)))
        {
            return Ok(());
        }
    }
    if !args.is_empty() && args.iter().all(|&x| a.is_type(x, BINARY_TYPES)) {
        return a.set_type(e, DType::VARBINARY);
    }
    if args.len() == 2 && args.iter().all(|&x| a.is_type(x, &[DType::CHAR])) {
        let widths: Vec<i128> = args
            .iter()
            .filter_map(|&x| a.ast.find(a.ty(x)?, &[Kind::Literal], true))
            .filter(|&w| a.ast.is_int(w))
            .filter_map(|w| int_value(a, w))
            .collect();
        if widths.len() == args.len() {
            let width = widths.iter().fold(0i128, |sum, w| sum.saturating_add(*w));
            let base = Dialect::get_or_raise("")?;
            let dtype = a.from_str(&format!("CHAR({width})"), &base)?;
            return a.set_type(e, Ty::N(dtype));
        }
    }
    a.set_type(e, DType::VARCHAR)
}

pub(super) fn presto_rand(a: A, e: NodeId) -> Res<()> {
    match a.ast.child(e, "this") {
        Some(_) => by_this(a, e),
        None => a.set_type(e, DType::DOUBLE),
    }
}

// ---- typing/mysql.py ----

// py: typing/mysql.py::_annotate_neg
pub(super) fn mysql_annotate_neg(a: A, e: NodeId) -> Res<()> {
    let operand = a.ast.unnest(a.this(e)?);
    if is_literal(a, operand) {
        return signed_integer_literal(a, e, Some(operand));
    }
    a.annotate_unary(e)?;
    if a.ast.is(operand, Kind::Neg) && a.is_type(operand, &[DType::BIGINT]) {
        let literal = a.ast.unnest(a.this(operand)?);
        let nonzero = a
            .ast
            .name(literal)
            .chars()
            .take_while(|c| !matches!(c, 'e' | 'E'))
            .any(|c| matches!(c, '1'..='9'));
        if is_literal(a, literal) && a.ast.is_number(literal) && nonzero {
            return a.set_type(e, DType::DECIMAL);
        }
    }
    Ok(())
}

// py: typing/mysql.py::_annotate_integer_arithmetic
pub(super) fn mysql_annotate_integer_arithmetic(a: A, e: NodeId) -> Res<()> {
    a.annotate_binary(e)?;
    let (left, right) = (a.this(e)?, a.arg(e, "expression")?);
    let integers = integer_types();
    let widens = |x, y| a.is_type(x, &[DType::UBIGINT]) && a.is_type(y, &integers);
    if widens(left, right) || widens(right, left) {
        return a.set_type(e, DType::UBIGINT);
    }
    Ok(())
}

// py: typing/mysql.py::_annotate_reverse
pub(super) fn mysql_annotate_reverse(a: A, e: NodeId) -> Res<()> {
    match this_is(a, e, &[DType::BINARY, DType::VARBINARY, DType::UNKNOWN])? {
        true => by_this(a, e),
        false => a.set_type(e, DType::VARCHAR),
    }
}

// py: typing/mysql.py::_annotate_truncate
pub(super) fn mysql_annotate_truncate(a: A, e: NodeId) -> Res<()> {
    match this_is(a, e, TEXT_TYPES)? {
        true => a.set_type(e, DType::DOUBLE),
        false => by_this(a, e),
    }
}

// py: typing/mysql.py::_annotate_regexp_replace
pub(super) fn mysql_annotate_regexp_replace(a: A, e: NodeId) -> Res<()> {
    let mut has_binary = false;
    for key in ["this", "expression", "replacement"] {
        if let Some(arg) = a.ast.child(e, key) {
            if a.is_type(arg, &[DType::UNKNOWN]) {
                return a.set_type(e, DType::UNKNOWN);
            }
            has_binary = has_binary || a.is_type(arg, BINARY_TYPES);
        }
    }
    let dtype = if has_binary {
        DType::LONGBLOB
    } else {
        DType::LONGTEXT
    };
    a.set_type(e, dtype)
}

// py: typing/mysql.py::_annotate_compress
pub(super) fn mysql_annotate_compress(a: A, e: NodeId) -> Res<()> {
    use DType as D;
    let varbinary = [
        D::CHAR,
        D::VARCHAR,
        D::BINARY,
        D::VARBINARY,
        D::TINYBLOB,
        D::ENUM,
        D::INT,
        D::BIGINT,
        D::DECIMAL,
        D::DOUBLE,
        D::DATE,
        D::DATETIME,
    ];
    let longblob = [
        D::TEXT,
        D::MEDIUMTEXT,
        D::LONGTEXT,
        D::BLOB,
        D::MEDIUMBLOB,
        D::LONGBLOB,
        D::JSON,
    ];
    let dtype = if this_is(a, e, &varbinary)? {
        DType::VARBINARY
    } else if this_is(a, e, &longblob)? {
        DType::LONGBLOB
    } else if this_is(a, e, &[DType::TINYTEXT])? {
        DType::BLOB
    } else {
        DType::UNKNOWN
    };
    a.set_type(e, dtype)
}

// py: typing/mysql.py::_annotate_bit_func
pub(super) fn mysql_annotate_bit_func(a: A, e: NodeId) -> Res<()> {
    let dtype = if this_is(a, e, &[DType::UNKNOWN])? {
        DType::UNKNOWN
    } else if this_is(a, e, BINARY_TYPES)? {
        DType::VARBINARY
    } else {
        DType::UBIGINT
    };
    a.set_type(e, dtype)
}

// ---- typing/postgres.py ----

// py: typing/postgres.py::_annotate_extract
pub(super) fn postgres_annotate_extract(a: A, e: NodeId) -> Res<()> {
    let version = [
        a.dialect.version.0,
        a.dialect.version.1,
        a.dialect.version.2,
    ];
    let double = a.ast.get(e, "date_part").truthy()
        || version.as_slice() < a.dialect.extract_decimal_min_version;
    let dtype = if double {
        DType::DOUBLE
    } else {
        DType::DECIMAL
    };
    a.set_type(e, dtype)
}

// py: typing/postgres.py::_annotate_math_function
pub(super) fn postgres_annotate_math_function(a: A, e: NodeId) -> Res<()> {
    match this_is(a, e, &[DType::FLOAT])? {
        true => a.set_type(e, DType::DOUBLE),
        false => typing_annotate_int_as_double(a, e),
    }
}

/// `left` and `right` of `Add`/`Sub`, an interval added first swapped to the right.
fn date_arithmetic_operands(a: A, e: NodeId) -> Res<(NodeId, NodeId)> {
    a.annotate_binary(e)?;
    let (left, right) = (a.this(e)?, a.arg(e, "expression")?);
    let swap = a.ast.is(e, Kind::Add) && a.is_type(left, &[DType::INTERVAL]);
    Ok(if swap { (right, left) } else { (left, right) })
}

// py: typing/postgres.py::_annotate_add_sub
pub(super) fn postgres_annotate_add_sub(a: A, e: NodeId) -> Res<()> {
    let (left, right) = date_arithmetic_operands(a, e)?;
    if a.is_type(right, &[DType::INTERVAL]) {
        if a.is_type(left, &[DType::DATE]) {
            a.set_type(e, DType::TIMESTAMP)?;
        } else if a.is_type(left, TEMPORAL_TYPES) {
            let ty = Ty::from(a.ty(left));
            a.set_type(e, ty)?;
        }
    }
    Ok(())
}

// ---- typing/sqlite.py, tsql.py, redshift.py ----

// py: typing/sqlite.py::_annotate_neg
pub(super) fn sqlite_annotate_neg(a: A, e: NodeId) -> Res<()> {
    let mut operand = a.ast.unnest(a.this(e)?);
    while a.ast.is(operand, Kind::Pos) {
        operand = a.ast.unnest(a.this(operand)?);
    }
    if a.ast.is(operand, Kind::Neg) {
        if a.is_type(operand, &[DType::INT]) && this_is(a, operand, &[DType::DOUBLE])? {
            a.set_meta(e, "nonnull", true);
            return a.set_type(e, DType::DOUBLE);
        }
        return a.annotate_unary(e);
    }
    signed_integer_literal(a, e, Some(operand))
}

// py: typing/tsql.py::_annotate_math_function
pub(super) fn tsql_annotate_math_function(a: A, e: NodeId) -> Res<()> {
    let double = union(&union(&[DType::BIT], FLOAT_TYPES), TEXT_TYPES);
    let dtype = if this_is(a, e, &[DType::UTINYINT, DType::SMALLINT])? {
        DType::INT
    } else if this_is(a, e, &double)? {
        DType::DOUBLE
    } else if this_is(a, e, &[DType::SMALLMONEY])? {
        DType::MONEY
    } else if this_is(a, e, &[DType::DECIMAL])? && !a.ast.is(e, Kind::Sign) {
        DType::UNKNOWN
    } else {
        return typing_annotate_by_numeric_arg(a, e);
    };
    a.set_type(e, dtype)
}

// py: typing/redshift.py::_annotate_at_time_zone
pub(super) fn redshift_annotate_at_time_zone(a: A, e: NodeId) -> Res<()> {
    let naive = [DType::DATE, DType::TIMESTAMP, DType::TIMESTAMPNTZ];
    at_time_zone(a, e, &naive)
}

fn at_time_zone(a: A, e: NodeId, naive: &[DType]) -> Res<()> {
    let dtype = if this_is(a, e, naive)? {
        DType::TIMESTAMPTZ
    } else if this_is(a, e, &[DType::TIMESTAMPTZ])? {
        DType::TIMESTAMP
    } else if this_is(a, e, &[DType::TIMETZ])? {
        DType::TIMETZ
    } else {
        DType::UNKNOWN
    };
    a.set_type(e, dtype)
}

// py: typing/redshift.py::_annotate_extract
pub(super) fn redshift_annotate_extract(a: A, e: NodeId) -> Res<()> {
    let source = a.arg(e, "expression")?;
    let dtype = if a.ast.get(e, "date_part").truthy() || a.is_type(source, &[DType::TIMESTAMPTZ]) {
        DType::DOUBLE
    } else if a.is_type(source, &union(TEMPORAL_TYPES, &[DType::INTERVAL])) {
        DType::INT
    } else {
        DType::UNKNOWN
    };
    a.set_type(e, dtype)
}

// py: typing/redshift.py::_annotate_sha2
pub(super) fn redshift_annotate_sha2(a: A, e: NodeId) -> Res<()> {
    let mut size = 128;
    let length = a.ast.child(e, "length");
    if let Some(length) = length.filter(|&l| a.ast.is_int(l)) {
        let bits = int_value(a, length).unwrap_or(0);
        size = match bits {
            0 => 64,
            224 | 256 | 384 | 512 => bits / 4,
            _ => 1,
        };
    }
    let base = Dialect::get_or_raise("")?;
    let dtype = a.from_str(&format!("VARCHAR({size})"), &base)?;
    a.set_type(e, Ty::N(dtype))
}

// ---- typing/doris.py, starrocks.py, dremio.py, clickhouse.py ----

fn wider_integer(dtype: DType) -> Option<DType> {
    Some(match dtype {
        DType::TINYINT => DType::SMALLINT,
        DType::SMALLINT => DType::INT,
        DType::INT => DType::BIGINT,
        _ => return None,
    })
}

// py: typing/doris.py::annotate_integer_arithmetic
pub(super) fn doris_annotate_integer_arithmetic(a: A, e: NodeId) -> Res<()> {
    a.annotate_binary(e)?;
    let (left, right) = (a.this(e)?, a.arg(e, "expression")?);
    let narrow = [DType::TINYINT, DType::SMALLINT, DType::INT];
    if let Some(wider) = a.dtype(e).and_then(wider_integer)
        && a.is_type(left, &narrow)
        && a.is_type(right, &narrow)
    {
        return a.set_type(e, wider);
    }
    Ok(())
}

// py: dialects/starrocks.py::_annotate_neg
pub(super) fn starrocks_annotate_neg(a: A, e: NodeId) -> Res<()> {
    let mut operand = a.ast.unnest(a.this(e)?);
    while a.ast.is(operand, Kind::Neg) {
        operand = a.ast.unnest(a.this(operand)?);
    }
    if is_literal(a, operand) {
        return signed_integer_literal(a, e, None);
    }
    a.annotate_unary(e)?;
    if let Some(wider) = a.dtype(e).and_then(wider_integer) {
        return a.set_type(e, wider);
    }
    Ok(())
}

// py: dialects/starrocks.py::_annotate_date_add
pub(super) fn starrocks_annotate_date_add(a: A, e: NodeId) -> Res<()> {
    match this_is(a, e, &[DType::DATE])? {
        true => a.set_type(e, DType::DATETIME),
        false => a.annotate_timeunit(e),
    }
}

// py: typing/dremio.py::_annotate_mod
pub(super) fn dremio_annotate_mod(a: A, e: NodeId) -> Res<()> {
    a.annotate_binary(e)?;
    let integers = [DType::INT, DType::BIGINT];
    if let (Some(left), Some(right)) = a.operands(e)
        && a.is_type(left, &integers)
        && a.is_type(right, &integers)
    {
        let ty = Ty::from(a.ty(right));
        a.set_type(e, ty)?;
    }
    Ok(())
}

// py: typing/clickhouse.py::_annotate_numeric_literal
pub(super) fn clickhouse_annotate_numeric_literal(a: A, e: NodeId) -> Res<()> {
    signed_integer_literal(a, e, None)?;
    if a.ast.is_number(e)
        && let Some(dtype) = a.ty(e)
    {
        a.ast.set(dtype, "nullable", false);
    }
    Ok(())
}

// py: typing/clickhouse.py::_annotate_neg
pub(super) fn clickhouse_annotate_neg(a: A, e: NodeId) -> Res<()> {
    let operand = a.this(e)?;
    let in_pos = a.ast[e].parent.is_some_and(|p| a.ast.is(p, Kind::Pos));
    if is_literal(a, operand) && !in_pos {
        return clickhouse_annotate_numeric_literal(a, e);
    }
    a.annotate_unary(e)?;
    let Some(dtype) = a.ty(operand) else {
        return Ok(());
    };
    let signed = match a.ast.this(dtype).as_dtype() {
        Some(DType::UTINYINT) => DType::SMALLINT,
        Some(DType::USMALLINT) => DType::INT,
        Some(DType::UINT) => DType::BIGINT,
        Some(DType::UBIGINT) => DType::BIGINT,
        Some(DType::UINT128) => DType::INT128,
        Some(DType::UINT256) => DType::INT256,
        _ => return Ok(()),
    };
    let nullable = a.ast.get(dtype, "nullable").clone();
    let negated = a.ast.data_type(signed);
    if nullable != Value::None {
        a.ast.set(negated, "nullable", nullable);
    }
    a.set_type(e, Ty::N(negated))
}

// py: typing/clickhouse.py::_annotate_subquery
pub(super) fn clickhouse_annotate_subquery(a: A, e: NodeId) -> Res<()> {
    a.annotate_subquery(e)?;
    let Some(dtype) = a.ty(e) else {
        return Ok(());
    };
    let numeric = a
        .ast
        .this(dtype)
        .as_dtype()
        .is_some_and(|t| numeric_types().contains(&t));
    let mut outer = a.ast[e].parent;
    while let Some(paren) = outer.filter(|&p| a.ast.is(p, Kind::Paren)) {
        outer = a.ast[paren].parent;
    }
    let joined = outer.is_some_and(|p| a.ast.is_any(p, &[Kind::From, Kind::Join]));
    if *a.ast.get(dtype, "nullable") == Value::Bool(false) && numeric && !joined {
        let copy = a.ast.copy(dtype);
        a.ast.set(copy, "nullable", true);
        a.set_type(e, Ty::N(copy))?;
    }
    Ok(())
}

// py: typing/clickhouse.py::_annotate_quantile
pub(super) fn clickhouse_annotate_quantile(a: A, e: NodeId) -> Res<()> {
    let this = a.this(e)?;
    let mut dtype = a.ty(this);
    if let Some(low) = dtype.filter(|&t| a.is_type(t, &[DType::LOWCARDINALITY])) {
        dtype = a.type_arg(low, 0);
    }
    let kept = union(&union(&integer_types(), FLOAT_TYPES), &[DType::BOOLEAN]);
    if a.ast.is(e, Kind::ApproxQuantile)
        && let Some(found) = dtype.filter(|&t| a.is_type(t, &kept))
    {
        let nullable = a.ast.get(found, "nullable").clone();
        let double = a.ast.data_type(DType::DOUBLE);
        if nullable != Value::None {
            a.ast.set(double, "nullable", nullable);
        }
        dtype = Some(double);
    }
    a.set_type(e, Ty::from(dtype))
}

// ---- typing/bigquery.py ----

pub(super) fn bigquery_date_func(a: A, e: NodeId) -> Res<()> {
    let this = a.this(e)?;
    if is_literal(a, this) && a.ast.is_string(this) {
        let dtype = match a.ast[e].kind {
            Kind::DatetimeTrunc => DType::DATETIME,
            Kind::TimestampTrunc => DType::TIMESTAMPTZ,
            _ => DType::DATE,
        };
        return a.set_type(e, dtype);
    }
    by_this(a, e)
}

// py: typing/bigquery.py::_annotate_datetime_or_timestamp_add
pub(super) fn bigquery_annotate_datetime_or_timestamp_add(a: A, e: NodeId) -> Res<()> {
    let naive = [DType::DATE, DType::DATETIME, DType::TIMESTAMP];
    let dtype = if this_is(a, e, &[DType::TIMESTAMPTZ])? {
        DType::TIMESTAMPTZ
    } else if this_is(a, e, &naive)? {
        DType::TIMESTAMP
    } else if a.ast.is_any(e, &[Kind::TimestampAdd, Kind::TimestampSub]) {
        DType::TIMESTAMPTZ
    } else {
        DType::TIMESTAMP
    };
    a.set_type(e, dtype)
}

// py: typing/bigquery.py::_annotate_by_args_with_coerce
pub(super) fn bigquery_by_args_with_coerce(a: A, e: NodeId) -> Res<()> {
    let ty = match a.ast.child(e, "expression") {
        Some(other) => {
            let first = Ty::from(a.ty(a.this(e)?));
            let second = Ty::from(a.ty(other));
            a.maybe_coerce(first, second)
        }
        None => Ty::D(DType::UNKNOWN),
    };
    a.set_type(e, ty)
}

// py: typing/bigquery.py::_annotate_int_pair_as_double
pub(super) fn bigquery_int_pair_as_double(a: A, e: NodeId) -> Res<()> {
    bigquery_by_args_with_coerce(a, e)?;
    if a.is_type(e, &union(&integer_types(), &[DType::NULL])) {
        a.set_type(e, DType::DOUBLE)?;
    }
    Ok(())
}

// py: typing/bigquery.py::_annotate_by_args_approx_top
pub(super) fn bigquery_approx_top(a: A, e: NodeId) -> Res<()> {
    let this = a.this(e)?;
    let Some(dtype) = a.ty(this).filter(|_| !a.is_type(this, &[DType::UNKNOWN])) else {
        return a.set_type(e, DType::UNKNOWN);
    };
    let count = a.ast.data_type(DType::BIGINT);
    let fields = a.nested(DType::STRUCT, vec![dtype, count]);
    let array = a.nested(DType::ARRAY, vec![fields]);
    a.set_type(e, Ty::N(array))
}

// py: typing/bigquery.py::_annotate_concat
pub(super) fn bigquery_annotate_concat(a: A, e: NodeId) -> Res<()> {
    a.annotate_by_args(e, &["expressions"], false, false)?;
    if !a.is_type(e, &[DType::BINARY, DType::UNKNOWN]) {
        a.set_type(e, DType::VARCHAR)?;
    }
    Ok(())
}

// py: typing/bigquery.py::_all_struct_kind
fn all_struct_kind(a: &TypeAnnotator<'_>, node: NodeId) -> bool {
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if a.ast.is(n, Kind::SetOperation) {
            for key in ["this", "expression"] {
                stack.extend(a.ast.child(n, key).map(|x| a.ast.unnest(x)));
            }
        } else if !(a.ast.is(n, Kind::Select) && a.ast.text(n, "kind") == "STRUCT") {
            return false;
        }
    }
    true
}

/// The element type of `ARRAY(SELECT ...)`.
fn subquery_element(a: A, query: NodeId) -> Res<Option<Ty>> {
    if a.ast.is(query, Kind::Select) {
        let query_type = a.ast[query].meta.get("query_type").as_node();
        let Some(query_type) = query_type.filter(|&t| a.is_type(t, &[DType::STRUCT])) else {
            return Ok(None);
        };
        let fields = a.expressions(query_type);
        let known = fields
            .iter()
            .filter(|&&f| {
                a.ast.is(f, Kind::ColumnDef)
                    && !a
                        .ast
                        .child(f, "kind")
                        .is_some_and(|k| a.is_type(k, &[DType::UNKNOWN]))
            })
            .count();
        if known != fields.len() {
            return Ok(None);
        }
        if a.ast.text(query, "kind") == "STRUCT" {
            return Ok(Some(Ty::N(query_type)));
        }
        return Ok(match fields[..] {
            [only] => a.ast.child(only, "kind").map(Ty::N),
            _ => None,
        });
    }
    if !a.ast.is(query, Kind::SetOperation) {
        return Ok(None);
    }
    let columns = a.get_setop_column_types(query);
    if !columns.is_empty() && all_struct_kind(a, query) {
        let fields: Vec<(String, NodeId)> = columns
            .into_iter()
            .map(|(name, kind)| (name, a.data_type(kind)))
            .collect();
        if fields.iter().any(|&(_, k)| a.is_type(k, &[DType::UNKNOWN])) {
            return Ok(None);
        }
        let mut defs = Vec::new();
        for (name, kind) in fields {
            let identifier = a.ast.to_identifier(Name::Str(&name), None, true);
            let identifier = identifier.map_err(expr_error)?;
            let args = [("this", identifier.into()), ("kind", kind.into())];
            defs.push(a.ast.create(Kind::ColumnDef, args));
        }
        return Ok(Some(Ty::N(a.nested(DType::STRUCT, defs))));
    }
    Ok(match columns[..] {
        [(_, only)] => Some(only),
        _ => None,
    })
}

// py: typing/bigquery.py::_annotate_array
pub(super) fn bigquery_annotate_array(a: A, e: NodeId) -> Res<()> {
    let args = a.expressions(e);
    if let [only] = args[..] {
        let query = a.ast.unnest(only);
        let projection = subquery_element(a, query)?;
        let unknown = match projection {
            Some(Ty::N(node)) => a.is_type(node, &[DType::UNKNOWN]),
            Some(Ty::D(dtype)) => dtype == DType::UNKNOWN,
            None => true,
        };
        if let Some(projection) = projection.filter(|_| !unknown) {
            let element = a.build(projection);
            let array = a.nested(DType::ARRAY, vec![element]);
            return a.set_type(e, Ty::N(array));
        }
    }
    let first = args.first().and_then(|&first| a.ty(first));
    if let Some(first) = first
        && a.is_type(first, &[DType::STRUCT])
        && !a.ast.expressions(first).is_empty()
    {
        let element = a.ast.copy(first);
        let array = a.nested(DType::ARRAY, vec![element]);
        return a.set_type(e, Ty::N(array));
    }
    a.annotate_by_args(e, &["expressions"], false, true)
}

pub(super) fn bigquery_bracket(a: A, e: NodeId) -> Res<()> {
    match this_is(a, e, &[DType::JSON])? {
        true => set_this_type(a, e),
        false => a.annotate_bracket(e),
    }
}

pub(super) fn bigquery_dot(a: A, e: NodeId) -> Res<()> {
    let member = a.arg(e, "expression")?;
    match this_is(a, e, &[DType::JSON])? && a.ast.is(member, Kind::Identifier) {
        true => set_this_type(a, e),
        false => a.annotate_dot(e),
    }
}

// ---- typing/duckdb.py ----

const NAIVE_DATETIMES: [DType; 6] = [
    DType::DATE,
    DType::TIMESTAMP,
    DType::TIMESTAMPNTZ,
    DType::TIMESTAMPS,
    DType::TIMESTAMPMS,
    DType::TIMESTAMPNS,
];

// py: typing/duckdb.py::_annotate_at_time_zone
pub(super) fn duckdb_annotate_at_time_zone(a: A, e: NodeId) -> Res<()> {
    at_time_zone(a, e, &NAIVE_DATETIMES)
}

// py: typing/duckdb.py::_annotate_date_trunc
pub(super) fn duckdb_annotate_date_trunc(a: A, e: NodeId) -> Res<()> {
    let widened = [
        DType::DATE,
        DType::TIMESTAMPS,
        DType::TIMESTAMPMS,
        DType::TIMESTAMPNS,
    ];
    match this_is(a, e, &widened)? {
        true => a.set_type(e, DType::TIMESTAMP),
        false => set_this_type(a, e),
    }
}

// py: typing/duckdb.py::_annotate_floor_ceil
pub(super) fn duckdb_annotate_floor_ceil(a: A, e: NodeId) -> Res<()> {
    match this_is(a, e, &[DType::DECIMAL])? {
        true => a.set_type(e, DType::UNKNOWN),
        false => typing_annotate_int_as_double(a, e),
    }
}

/// `APPROX_QUANTILE_COERCIONS`: the result for one quantile and for a list of them.
fn quantile_coercion(dtype: DType) -> Option<(DType, DType)> {
    use DType as D;
    Some(match dtype {
        D::NULL => (D::BIGINT, D::BIGINT),
        D::TINYINT => (D::BIGINT, D::TINYINT),
        D::UTINYINT | D::USMALLINT | D::UINT => (D::BIGINT, D::BIGINT),
        D::UBIGINT => (D::INT128, D::INT128),
        D::UINT128 | D::BIGNUM => (D::DOUBLE, D::DOUBLE),
        D::FLOAT => (D::DOUBLE, D::FLOAT),
        D::TIMESTAMPS | D::TIMESTAMPMS | D::TIMESTAMPNS => (D::TIMESTAMPNS, D::TIMESTAMP),
        _ => return None,
    })
}

// py: typing/duckdb.py::_annotate_approx_quantile
pub(super) fn duckdb_annotate_approx_quantile(a: A, e: NodeId) -> Res<()> {
    let this = a.this(e)?;
    let quantile = a.arg(e, "quantile")?;
    if a.is_type(quantile, &[DType::UNKNOWN]) {
        return a.set_type(e, DType::UNKNOWN);
    }
    let list = a.is_type(quantile, &[DType::ARRAY]);
    let Some((mut one, many)) = a.dtype(this).and_then(quantile_coercion) else {
        return a.annotate_by_args(e, &["this"], false, list);
    };
    if one == DType::TIMESTAMPNS && a.dialect.version < (2, 0, 1) {
        one = DType::TIMESTAMP;
    }
    match list {
        true => set_array_of(a, e, Ty::D(many)),
        false => a.set_type(e, one),
    }
}

// py: typing/duckdb.py::_annotate_add_sub
pub(super) fn duckdb_annotate_add_sub(a: A, e: NodeId) -> Res<()> {
    let (left, right) = date_arithmetic_operands(a, e)?;
    if a.is_type(right, &[DType::INTERVAL]) {
        if a.is_type(left, &NAIVE_DATETIMES) {
            a.set_type(e, DType::TIMESTAMP)?;
        } else if a.is_type(left, &[DType::TIME, DType::TIMETZ, DType::TIMESTAMPTZ]) {
            let ty = Ty::from(a.ty(left));
            a.set_type(e, ty)?;
        }
    }
    Ok(())
}

// py: typing/duckdb.py::_annotate_dot
pub(super) fn duckdb_annotate_dot(a: A, e: NodeId) -> Res<()> {
    let this = a.this(e)?;
    if a.ast.is(a.arg(e, "expression")?, Kind::Identifier) {
        if a.is_type(this, &[DType::MAP]) {
            let value = a.ty(this).and_then(|t| a.type_arg(t, 1));
            return a.set_type(e, Ty::from(value));
        }
        if a.is_type(this, &[DType::JSON, DType::VARIANT]) {
            return set_this_type(a, e);
        }
    }
    a.annotate_dot(e)
}

// py: typing/duckdb.py::_annotate_bracket
pub(super) fn duckdb_annotate_bracket(a: A, e: NodeId) -> Res<()> {
    let this = a.this(e)?;
    let index = a.expressions(e).first().copied();
    let index = index
        .ok_or_else(|| crate::errors::SqlglotError::Value("list index out of range".to_owned()))?;
    if a.is_type(this, &[DType::JSON]) {
        if a.ast.is(index, Kind::Slice) {
            return a.set_type(e, DType::VARCHAR);
        }
        if a.is_type(index, &[DType::ARRAY]) {
            return a.annotate_by_args(e, &["this"], false, true);
        }
        return set_this_type(a, e);
    }
    if a.is_type(this, &[DType::VARIANT]) {
        return set_this_type(a, e);
    }
    a.annotate_bracket(e)?;
    if a.ast.get(e, "returns_list_for_maps").truthy() && a.is_type(this, &[DType::MAP]) {
        return a.annotate_by_nodes(e, &[e], false, true);
    }
    Ok(())
}

// ---- typing/snowflake.py ----

const MAX_PRECISION: i128 = 38;
const MAX_SCALE: i128 = 37;

// py: typing/snowflake.py::_annotate_array
pub(super) fn snowflake_annotate_array(a: A, e: NodeId) -> Res<()> {
    let mut types: Vec<NodeId> = Vec::new();
    for value in a.expressions(e) {
        if a.is_type(value, &[DType::NULL]) {
            continue;
        }
        let ty = match a.ast.is(value, Kind::ParseJSON) {
            true => Ty::D(DType::JSON),
            false => Ty::from(a.ty(value)),
        };
        let ty = a.data_type(ty);
        if !types.iter().any(|&seen| a.ast.eq(seen, ty)) {
            types.push(ty);
        }
    }
    if let [element] = types[..]
        && a.is_type(element, &[DType::JSON, DType::ARRAY])
    {
        let element = a.ast.copy(element);
        let array = a.nested(DType::ARRAY, vec![element]);
        return a.set_type(e, Ty::N(array));
    }
    a.set_type(e, DType::ARRAY)
}

// py: typing/snowflake.py::_annotate_reverse
pub(super) fn snowflake_annotate_reverse(a: A, e: NodeId) -> Res<()> {
    by_this(a, e)?;
    if a.is_type(e, &[DType::NULL]) {
        a.set_type(e, DType::VARCHAR)?;
    }
    Ok(())
}

// py: typing/snowflake.py::_annotate_concat_ws
pub(super) fn snowflake_annotate_concat_ws(a: A, e: NodeId) -> Res<()> {
    let args = a.expressions(e);
    match args[..] {
        [_, only] => a.annotate_by_nodes(e, &[only], false, false)?,
        _ => a.annotate_by_args(e, &["expressions"], false, false)?,
    }
    if !a.is_type(e, &union(BINARY_TYPES, &[DType::UNKNOWN])) {
        a.set_type(e, DType::VARCHAR)?;
    }
    Ok(())
}

// py: typing/snowflake.py::_annotate_left_right_substring_pad
pub(super) fn snowflake_annotate_left_right_substring_pad(a: A, e: NodeId) -> Res<()> {
    by_this(a, e)?;
    if a.ast.is(e, Kind::Pad) && a.is_type(e, &[DType::NULL]) {
        let fill = a.ast.child(e, "fill_pattern");
        let dtype = if fill.is_some_and(|f| a.is_type(f, &[DType::UNKNOWN])) {
            DType::UNKNOWN
        } else if fill.is_some_and(|f| a.is_type(f, BINARY_TYPES)) {
            DType::BINARY
        } else {
            DType::VARCHAR
        };
        a.set_type(e, dtype)?;
    } else if !a.is_type(e, &union(BINARY_TYPES, &[DType::UNKNOWN])) {
        a.set_type(e, DType::VARCHAR)?;
    }
    Ok(())
}

// py: typing/snowflake.py::_annotate_timestamp_from_parts
pub(super) fn snowflake_annotate_timestamp_from_parts(a: A, e: NodeId) -> Res<()> {
    let dtype = match a.ast.get(e, "zone").truthy() {
        true => DType::TIMESTAMPTZ,
        false => DType::TIMESTAMP,
    };
    a.set_type(e, dtype)
}

// py: typing/snowflake.py::_annotate_date_or_time_add
pub(super) fn snowflake_annotate_date_or_time_add(a: A, e: NodeId) -> Res<()> {
    let unit = a.ast.text(e, "unit").to_uppercase();
    if this_is(a, e, TEXT_TYPES)?
        || (this_is(a, e, &[DType::DATE])? && !DATE_PARTS.contains(&unit.as_str()))
    {
        a.set_type(e, DType::TIMESTAMPNTZ)
    } else {
        by_this(a, e)
    }
}

// py: typing/snowflake.py::_annotate_sub
pub(super) fn snowflake_annotate_sub(a: A, e: NodeId) -> Res<()> {
    a.annotate_binary(e)?;
    let (left, right) = (a.this(e)?, a.arg(e, "expression")?);
    if a.is_type(left, &[DType::DATE]) && a.is_type(right, &[DType::DATE]) {
        a.set_type(e, DType::INT)?;
    }
    Ok(())
}

// py: typing/snowflake.py::_annotate_nvl2
pub(super) fn snowflake_annotate_nvl2(a: A, e: NodeId) -> Res<()> {
    let first = a.ty(a.arg(e, "true")?);
    let second = a.ast.child(e, "false").and_then(|f| a.ty(f));
    let same = first.zip(second).is_some_and(|(x, y)| a.ast.eq(x, y));
    let ty = match same {
        true => Ty::from(first),
        false => Ty::D(DType::UNKNOWN),
    };
    a.set_type(e, ty)
}

// py: typing/snowflake.py::_annotate_decode_case
pub(super) fn snowflake_annotate_decode_case(a: A, e: NodeId) -> Res<()> {
    let expressions = a.expressions(e);
    let mut results: Vec<NodeId> = expressions.iter().skip(2).step_by(2).copied().collect();
    if expressions.len().is_multiple_of(2) {
        results.extend(expressions.last());
    }
    let mut last = None;
    for result in results {
        let ty = Ty::from(a.ty(result));
        last = Some(a.maybe_coerce(last.unwrap_or(ty), ty));
    }
    a.set_type(e, last.unwrap_or(Ty::D(DType::UNKNOWN)))
}

// py: typing/snowflake.py::_annotate_arg_max_min
pub(super) fn snowflake_annotate_arg_max_min(a: A, e: NodeId) -> Res<()> {
    match a.ast.get(e, "count").truthy() {
        true => a.set_type(e, DType::ARRAY),
        false => set_this_type(a, e),
    }
}

// py: typing/snowflake.py::_annotate_within_group
pub(super) fn snowflake_annotate_within_group(a: A, e: NodeId) -> Res<()> {
    let this = a.this(e)?;
    if a.ast
        .is_any(this, &[Kind::PercentileDisc, Kind::PercentileCont])
        && let Some(order) = a.ast.child(e, "expression")
        && a.ast.is(order, Kind::Order)
        && let [ordered] = a.expressions(order)[..]
        && a.ast.is(ordered, Kind::Ordered)
    {
        let ty = Ty::from(a.ty(a.this(ordered)?));
        return a.set_type(e, ty);
    }
    set_this_type(a, e)
}

/// The integer in the `index`-th parameter of the input type.
fn type_parameter(a: &TypeAnnotator<'_>, input: NodeId, index: usize) -> Option<i128> {
    let parameter = a.type_arg(input, index)?;
    int_value(a, a.ast.child(parameter, "this")?)
}

/// The type of `expression.this`, which the statistics annotators read.
fn input_type(a: A, e: NodeId) -> Res<NodeId> {
    by_this(a, e)?;
    let ty = Ty::from(a.ty(a.this(e)?));
    Ok(a.data_type(ty))
}

// py: typing/snowflake.py::_annotate_median
pub(super) fn snowflake_annotate_median(a: A, e: NodeId) -> Res<()> {
    let input = input_type(a, e)?;
    if a.is_type(input, &[DType::DOUBLE]) {
        return a.set_type(e, DType::DOUBLE);
    }
    let precision = type_parameter(a, input, 0).unwrap_or(MAX_PRECISION);
    let scale = type_parameter(a, input, 1).unwrap_or(0);
    let precision = precision.saturating_add(3).min(MAX_PRECISION);
    let scale = scale.saturating_add(3).min(MAX_SCALE);
    from_str_type(a, e, &format!("NUMBER({precision}, {scale})"))
}

// py: typing/snowflake.py::_annotate_variance
pub(super) fn snowflake_annotate_variance(a: A, e: NodeId) -> Res<()> {
    let input = input_type(a, e)?;
    if a.is_type(input, &[DType::DECFLOAT]) {
        return from_str_type(a, e, "DECFLOAT");
    }
    if a.is_type(input, &[DType::FLOAT, DType::DOUBLE]) {
        return a.set_type(e, DType::DOUBLE);
    }
    let scale = match type_parameter(a, input, 1).unwrap_or(0) {
        0 => 6,
        scale => scale.max(12),
    };
    from_str_type(a, e, &format!("NUMBER({MAX_PRECISION}, {scale})"))
}

// py: typing/snowflake.py::_annotate_kurtosis
pub(super) fn snowflake_annotate_kurtosis(a: A, e: NodeId) -> Res<()> {
    let input = input_type(a, e)?;
    if a.is_type(input, &[DType::DECFLOAT]) {
        return from_str_type(a, e, "DECFLOAT");
    }
    if a.is_type(input, &[DType::FLOAT, DType::DOUBLE]) {
        return a.set_type(e, DType::DOUBLE);
    }
    from_str_type(a, e, &format!("NUMBER({MAX_PRECISION}, 12)"))
}

// py: typing/snowflake.py::_annotate_math_with_float_decfloat
pub(super) fn snowflake_annotate_math_with_float_decfloat(a: A, e: NodeId) -> Res<()> {
    by_this(a, e)?;
    match this_is(a, e, &[DType::DECFLOAT])? {
        true => set_this_type(a, e),
        false => a.set_type(e, DType::DOUBLE),
    }
}

// py: typing/snowflake.py::_annotate_str_to_time
pub(super) fn snowflake_annotate_str_to_time(a: A, e: NodeId) -> Res<()> {
    let target = a.ast.child(e, "target_type");
    let dtype = match target.filter(|&t| a.ast.is(t, Kind::DataType)) {
        Some(target) => a.ast.this(target).as_dtype().unwrap_or(DType::UNKNOWN),
        None => DType::TIMESTAMP,
    };
    a.set_type(e, dtype)
}

// py: typing/snowflake.py::_annotate_floor_ceil
pub(super) fn snowflake_annotate_floor_ceil(a: A, e: NodeId) -> Res<()> {
    if this_is(a, e, TEXT_TYPES)? {
        let dtype = match *a.ast.get(e, "decimals") {
            Value::None => DType::DOUBLE,
            _ => DType::UNKNOWN,
        };
        return a.set_type(e, dtype);
    }
    if this_is(a, e, &[DType::VARIANT])? {
        return a.set_type(e, DType::DOUBLE);
    }
    typing_annotate_by_numeric_arg(a, e)
}

pub(super) fn snowflake_sign(a: A, e: NodeId) -> Res<()> {
    let dtype = match this_is(a, e, FLOAT_TYPES)? {
        true => DType::DOUBLE,
        false => DType::INT,
    };
    a.set_type(e, dtype)
}

pub(super) fn snowflake_bracket(a: A, e: NodeId) -> Res<()> {
    let this = a.this(e)?;
    let untyped_array = a.is_type(this, &[DType::ARRAY])
        && a.ty(this).is_some_and(|t| a.ast.expressions(t).is_empty());
    if a.is_type(this, &[DType::VARIANT]) || untyped_array {
        a.set_type(e, DType::VARIANT)
    } else if a.is_type(this, &[DType::JSON]) {
        a.set_type(e, DType::JSON)
    } else {
        a.annotate_bracket(e)
    }
}
