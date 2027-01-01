use crate::ast::nodes;
use crate::trie::{FastMap, FastSet};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt::Write as _;

use super::annotate_types::TypeAnnotator;
use super::normalize::normalized;
use super::py_values::{Delta, Number, Temporal};
use super::schema::{Mapping, MappingSchema};
use crate::ast::{Ast, DType, Kind, NodeId, Value, Walk, str_repr};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::expressions::{Convert, ExprError, PyScalar};
use crate::helper::{merge_ranges, to_int};
use crate::not_ported;
use crate::transforms::{find_all_in_scope, walk_in_scope};

/// An expression with this meta key is not simplified.
const FINAL: &str = "final";

const COMPARABLE_TEMPORAL_TYPES: [DType; 5] = [
    DType::DATE,
    DType::DATETIME,
    DType::TIMESTAMP,
    DType::TIMESTAMPNTZ,
    DType::TIMESTAMPNS,
];

// py: expressions/datatypes.py::DataType.TEMPORAL_TYPES
pub const TEMPORAL_TYPES: [DType; 15] = [
    DType::DATE,
    DType::DATE32,
    DType::DATETIME,
    DType::DATETIME2,
    DType::DATETIME64,
    DType::SMALLDATETIME,
    DType::TIME,
    DType::TIMESTAMP,
    DType::TIMESTAMPNTZ,
    DType::TIMESTAMPLTZ,
    DType::TIMESTAMPTZ,
    DType::TIMESTAMPMS,
    DType::TIMESTAMPNS,
    DType::TIMESTAMPS,
    DType::TIMETZ,
];

// py: expressions/datatypes.py::DataType.TEXT_TYPES
pub const TEXT_TYPES: [DType; 9] = [
    DType::CHAR,
    DType::NCHAR,
    DType::NVARCHAR,
    DType::TEXT,
    DType::TINYTEXT,
    DType::MEDIUMTEXT,
    DType::LONGTEXT,
    DType::VARCHAR,
    DType::NAME,
];

// py: expressions/datatypes.py::DataType.SIGNED_INTEGER_TYPES
const SIGNED_INTEGER_TYPES: [DType; 7] = [
    DType::BIGINT,
    DType::INT,
    DType::INT128,
    DType::INT256,
    DType::MEDIUMINT,
    DType::SMALLINT,
    DType::TINYINT,
];

// py: expressions/datatypes.py::DataType.UNSIGNED_INTEGER_TYPES
const UNSIGNED_INTEGER_TYPES: [DType; 7] = [
    DType::UBIGINT,
    DType::UINT,
    DType::UINT128,
    DType::UINT256,
    DType::UMEDIUMINT,
    DType::USMALLINT,
    DType::UTINYINT,
];

// py: expressions/datatypes.py::DataType.NUMERIC_TYPES
const REAL_TYPES: [DType; 15] = [
    DType::BIT,
    DType::DOUBLE,
    DType::FLOAT,
    DType::BIGDECIMAL,
    DType::DECIMAL,
    DType::DECIMAL32,
    DType::DECIMAL64,
    DType::DECIMAL128,
    DType::DECIMAL256,
    DType::DECFLOAT,
    DType::MONEY,
    DType::SMALLMONEY,
    DType::UDECIMAL,
    DType::UDOUBLE,
    DType::BIGNUM,
];

const EXACT_DECIMAL_TYPES: [DType; 10] = [
    DType::BIGDECIMAL,
    DType::DECIMAL,
    DType::DECIMAL32,
    DType::DECIMAL64,
    DType::DECIMAL128,
    DType::DECIMAL256,
    DType::UDECIMAL,
    DType::MONEY,
    DType::SMALLMONEY,
    DType::BIGNUM,
];

const FLOAT_TYPES: [DType; 2] = [DType::FLOAT, DType::DOUBLE];

const NONDETERMINISTIC: [Kind; 3] = [Kind::Rand, Kind::Randn, Kind::Uuid];
const AND_OR: [Kind; 2] = [Kind::And, Kind::Or];
const LT_LTE: [Kind; 2] = [Kind::LT, Kind::LTE];
const GT_GTE: [Kind; 2] = [Kind::GT, Kind::GTE];
const COMPARISONS: [Kind; 7] = [
    Kind::LT,
    Kind::LTE,
    Kind::GT,
    Kind::GTE,
    Kind::EQ,
    Kind::NEQ,
    Kind::Is,
];
/// Operand types that allow a connector pair to combine.
const CONNECTOR_COMBINABLE: [Kind; 10] = [
    Kind::Boolean,
    Kind::Literal,
    Kind::Null,
    Kind::LT,
    Kind::LTE,
    Kind::GT,
    Kind::GTE,
    Kind::EQ,
    Kind::NEQ,
    Kind::Is,
];
const DATETRUNCS: [Kind; 2] = [Kind::DateTrunc, Kind::TimestampTrunc];
const SIMPLIFIABLE: [Kind; 5] = [
    Kind::Binary,
    Kind::Func,
    Kind::Lambda,
    Kind::Predicate,
    Kind::Unary,
];

/// The classes of `Parser.FACTOR`.
const FACTOR_TIER: [Kind; 6] = [
    Kind::IntDiv,
    Kind::Distance,
    Kind::DistanceNd,
    Kind::Mod,
    Kind::Div,
    Kind::Mul,
];

// py: optimizer/simplify.py::Simplifier.COMPLEMENT_COMPARISONS
fn complement_comparison(kind: Kind) -> Option<Kind> {
    Some(match kind {
        Kind::LT => Kind::GTE,
        Kind::GT => Kind::LTE,
        Kind::LTE => Kind::GT,
        Kind::GTE => Kind::LT,
        Kind::EQ => Kind::NEQ,
        Kind::NEQ => Kind::EQ,
        _ => return None,
    })
}

// py: optimizer/simplify.py::Simplifier.INVERSE_COMPARISONS
fn inverse_comparison(kind: Kind) -> Kind {
    match kind {
        Kind::LT => Kind::GT,
        Kind::GT => Kind::LT,
        Kind::LTE => Kind::GTE,
        Kind::GTE => Kind::LTE,
        kind => kind,
    }
}

// py: optimizer/simplify.py::Simplifier.INVERSE_OPS
fn inverse_op(kind: Kind) -> Option<Kind> {
    Some(match kind {
        Kind::DateAdd | Kind::DatetimeAdd | Kind::Add => Kind::Sub,
        Kind::DateSub | Kind::DatetimeSub | Kind::Sub => Kind::Add,
        _ => return None,
    })
}

fn is_inverse_date_op(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::DateAdd | Kind::DateSub | Kind::DatetimeAdd | Kind::DatetimeSub
    )
}

/// What a rule raises; `catch` swallows the first two in some rules.
enum Raise {
    UnsupportedUnit(String),
    /// A value error, or an overflow.
    Value(String),
    Error(SqlglotError),
}

impl From<SqlglotError> for Raise {
    fn from(error: SqlglotError) -> Self {
        match error {
            SqlglotError::Value(message) => Raise::Value(message),
            error => Raise::Error(error),
        }
    }
}

impl From<ExprError> for Raise {
    fn from(error: ExprError) -> Self {
        SqlglotError::from(error).into()
    }
}

impl From<Raise> for SqlglotError {
    fn from(raise: Raise) -> Self {
        match raise {
            Raise::UnsupportedUnit(message) | Raise::Value(message) => SqlglotError::Value(message),
            Raise::Error(error) => error,
        }
    }
}

type Rule = Result<NodeId, Raise>;

/// A rewrite of two operands of `expression`, or `None` to leave them.
type Combine<'a> =
    fn(&Simplifier<'a>, &mut Ast, NodeId, NodeId, NodeId) -> Result<Option<NodeId>, Raise>;

/// `simplify_parens` for the other rules.
pub(crate) fn unwrap_parens(
    ast: &mut Ast,
    expression: NodeId,
    dialect: &Dialect,
) -> Result<NodeId, SqlglotError> {
    Ok(simplify_parens(ast, expression, dialect)?)
}

/// Rewrites an expression to simplify it.
// py: optimizer/simplify.py::simplify
pub fn simplify(
    ast: &mut Ast,
    expression: NodeId,
    constant_propagation: bool,
    coalesce_simplification: bool,
    dialect: &Dialect,
) -> Result<NodeId, SqlglotError> {
    Simplifier::new(dialect, true).simplify(
        ast,
        expression,
        constant_propagation,
        coalesce_simplification,
    )
}

// py: optimizer/simplify.py::flatten
pub fn flatten(ast: &mut Ast, expression: NodeId) -> NodeId {
    if ast.is(expression, Kind::Connector) {
        let args: Vec<_> = ast.iter_expressions(expression).collect();
        for node in args {
            let child = ast.unnest(node);
            if ast.is(child, ast[expression].kind) {
                ast.replace(node, child);
            }
        }
    }
    expression
}

// py: optimizer/simplify.py::_is_pure_mul_chain
fn is_pure_mul_chain(ast: &Ast, mut node: NodeId) -> bool {
    while ast.is_any(node, &FACTOR_TIER) {
        match ast.child(node, "this") {
            Some(this) if ast.is(node, Kind::Mul) => node = this,
            _ => return false,
        }
    }
    true
}

// py: optimizer/simplify.py::simplify_parens
fn simplify_parens(ast: &mut Ast, expression: NodeId, dialect: &Dialect) -> Rule {
    if !ast.is(expression, Kind::Paren) {
        return Ok(expression);
    }
    let this = node_arg(ast, expression, "this")?;
    let parent = ast[expression].parent;
    let parent_is = |ast: &Ast, kind| parent.is_some_and(|parent| ast.is(parent, kind));
    let parent_is_predicate = parent_is(ast, Kind::Predicate);

    if ast.is(this, Kind::Select)
        || parent_is(ast, Kind::SubqueryPredicate)
        || parent_is(ast, Kind::Bracket)
    {
        return Ok(expression);
    }
    if holds_bitwise_not(ast, parent, this) {
        return Ok(expression);
    }
    if dialect.requires_parenthesized_struct_access
        && parent_is(ast, Kind::Dot)
        && parent
            .and_then(|parent| ast.child(parent, "expression"))
            .is_some_and(|right| ast.is_any(right, &[Kind::Identifier, Kind::Star]))
    {
        return Ok(expression);
    }
    if ast.is_any(this, &[Kind::Predicate, Kind::Not]) {
        // unary operators that bind tighter than the predicate, unlike NOT
        if parent_is_predicate
            || parent.is_some_and(|parent| {
                ast.is_any(parent, &[Kind::Pos, Kind::Neg, Kind::BitwiseNot])
                    || (ast.is(parent, Kind::Binary) && !ast.is(parent, Kind::Connector))
            })
        {
            return Ok(expression);
        }
        return Ok(this);
    }
    let Some(parent) = parent else {
        return Ok(this);
    };
    let left_of_parent = ast.child(parent, "this") == Some(expression);
    if !ast.is_any(parent, &[Kind::Condition, Kind::Binary])
        || ast.is(parent, Kind::Paren)
        || !ast.is(this, Kind::Binary)
        // Regrouping a + (b + c) can change the result of month-end arithmetic
        || (ast.is(this, Kind::Add)
            && ast.is(parent, Kind::Add)
            && (left_of_parent || (is_numeric(ast, this) && !regroups_inexactly(ast, parent, this))))
        // a left operand never regroups when unwrapped; a right operand does unless pure Mul
        || (ast.is(this, Kind::Mul)
            && ast.is(parent, Kind::Mul)
            && (left_of_parent
                || (is_pure_mul_chain(ast, node_arg(ast, this, "this")?)
                    && !regroups_inexactly(ast, parent, this))))
        || (ast.is(this, Kind::Mul) && ast.is_any(parent, &[Kind::Add, Kind::Sub]))
    {
        return Ok(this);
    }
    Ok(expression)
}

/// `1.5E-7` written `0.00000015`.
fn positional(number: &str) -> Option<String> {
    let (mantissa, power) = number.split_once("E-")?;
    let zeros = "0".repeat(power.parse::<usize>().ok()?.saturating_sub(1));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    Some(format!("0.{zeros}{digits}"))
}

/// `a * (b * c)` is not `a * b * c` where floats round by grouping, or where `a * b` has a narrower
/// type than `c` and may overflow. Unknown types regroup as in sqlglot.
fn regroups_inexactly(ast: &Ast, parent: NodeId, this: NodeId) -> bool {
    let of = |child: Option<NodeId>| {
        if child.is_some_and(|child| is_float(ast, child)) {
            return Some(DType::DOUBLE);
        }
        let typed = child.and_then(|child| ast.type_of(child));
        let dtype = typed.and_then(|typed| ast.this(typed).as_dtype())?;
        let numeric = SIGNED_INTEGER_TYPES.contains(&dtype)
            || UNSIGNED_INTEGER_TYPES.contains(&dtype)
            || REAL_TYPES.contains(&dtype);
        numeric.then_some(dtype)
    };
    let float = |t| matches!(t, Some(DType::FLOAT | DType::DOUBLE));
    // Written flat, `a` first meets the leftmost operand of `this`, and each further one later
    let kind = ast[this].kind;
    let (mut leaf, mut rights) = (this, Vec::new());
    while ast[leaf].kind == kind
        && let (Some(left), right) = (ast.child(leaf, "this"), ast.child(leaf, "expression"))
    {
        rights.push(of(right));
        leaf = ast.unnest(left);
    }
    let (a, b) = (of(ast.child(parent, "this")), of(Some(leaf)));
    float(a)
        || float(b)
        || rights
            .into_iter()
            .any(|c| float(c) || c.is_some() && a.or(b).is_some() && a != c && b != c)
}

/// DuckDB and Postgres read `~a * b` as `~(a * b)`, so under arithmetic `~` stays wrapped.
fn holds_bitwise_not(ast: &Ast, parent: Option<NodeId>, node: NodeId) -> bool {
    if !ast.may_hold(Kind::BitwiseNot) {
        return false;
    }
    let arithmetic = [
        Kind::Add,
        Kind::Sub,
        Kind::Mul,
        Kind::Div,
        Kind::IntDiv,
        Kind::Mod,
        Kind::Pow,
        Kind::Neg,
    ];
    parent.is_some_and(|parent| ast.is_any(parent, &arithmetic))
        && ast.walk(node, true).any(|n| ast.is(n, Kind::BitwiseNot))
}

fn statement(ast: &Ast, id: NodeId) -> NodeId {
    let root = std::iter::successors(Some(id), |&node| ast[node].parent).last();
    root.unwrap_or(id)
}

/// The annotator ranks `DECIMAL` above the floats and engines do the opposite, so beside a float
/// anywhere in the statement (a CTE can hide it) a decimal is one.
fn is_float(ast: &Ast, id: NodeId) -> bool {
    let float = |node| ast.is_type(node, &FLOAT_TYPES);
    // Engines read `1E-7` as a float, also where nothing is typed yet (`WHERE`)
    let literal = |node| {
        ast.is(node, Kind::Literal) && ast.is_number(node) && ast.name(node).contains(['e', 'E'])
    };
    // Where a float comes from: sqlglot types `0.3` as `DOUBLE` too, engines read a decimal
    let source = |node| {
        literal(node)
            || float(node)
                && !ast.is_any(
                    node,
                    &[Kind::Literal, Kind::Binary, Kind::Unary, Kind::Paren],
                )
    };
    float(id)
        || ast.walk(id, true).any(literal)
        || ast.is_type(id, &EXACT_DECIMAL_TYPES) && ast.walk(statement(ast, id), true).any(source)
}

fn is_exact(ast: &Ast, id: NodeId) -> bool {
    let divides = |from| ast.walk(from, true).any(|node| ast.is(node, Kind::Div));
    if ast.is_type(id, &SIGNED_INTEGER_TYPES) || ast.is_type(id, &UNSIGNED_INTEGER_TYPES) {
        return !divides(id);
    }
    // Engines divide decimals as DOUBLE, or round, whatever the annotator says, and a column can
    // hide the division in a CTE: so no decimal is trusted in a statement that divides.
    ast.is_type(id, &EXACT_DECIMAL_TYPES) && !divides(statement(ast, id)) && !is_float(ast, id)
}

fn is_numeric(ast: &Ast, id: NodeId) -> bool {
    ast.is_type(id, &SIGNED_INTEGER_TYPES)
        || ast.is_type(id, &UNSIGNED_INTEGER_TYPES)
        || ast.is_type(id, &REAL_TYPES)
}

// py: optimizer/simplify.py::propagate_constants
fn propagate_constants(ast: &mut Ast, expression: NodeId, root: bool) -> Rule {
    if !(ast.is(expression, Kind::And)
        && (root || !ast.same_parent(expression))
        && normalized(ast, expression, true))
    {
        return Ok(expression);
    }
    let mut constants: Vec<(NodeId, NodeId, NodeId)> = Vec::new();
    for expr in walk_in_scope(ast, expression) {
        // `walk_in_scope(prune=...)` yields an If but not what is below it
        let below_if = ast
            .ancestors(expr)
            .take_while(|_| expr != expression)
            .scan(false, |done, node| {
                let keep = !*done;
                *done = node == expression;
                keep.then_some(node)
            })
            .any(|node| ast.is(node, Kind::If));
        if below_if || !ast.is(expr, Kind::EQ) {
            continue;
        }
        let (l, r) = operands(ast, expr)?;
        // Substituting the constant is only an identity when the column can't be NULL
        if ast.is(l, Kind::Column) && ast.is(r, Kind::Literal) && is_nonnull(ast, l) {
            match constants.iter_mut().find(|(key, ..)| ast.eq(*key, l)) {
                Some(entry) => (entry.1, entry.2) = (l, r),
                None => constants.push((l, l, r)),
            }
        }
    }
    if constants.is_empty() {
        return Ok(expression);
    }
    for column in find_all_in_scope(ast, expression, Kind::Column) {
        let parent = ast[column].parent;
        let Some(&(_, column_id, constant)) =
            constants.iter().find(|(key, ..)| ast.eq(*key, column))
        else {
            continue;
        };
        let is_null_check = parent.is_some_and(|parent| {
            ast.is(parent, Kind::Is)
                && ast
                    .child(parent, "expression")
                    .is_some_and(|right| ast.is(right, Kind::Null))
        });
        if column != column_id && !is_null_check {
            let copy = ast.copy(constant);
            ast.replace(column, copy);
        }
    }
    Ok(expression)
}

fn is_nonnull(ast: &Ast, id: NodeId) -> bool {
    ast[id].meta.get("nonnull") == &Value::Bool(true)
}

fn node_arg(ast: &Ast, id: NodeId, key: &'static str) -> Result<NodeId, Raise> {
    ast.child(id, key).ok_or_else(|| {
        let name = ast[id].kind.info().name;
        Raise::Error(not_ported(&format!("{name} without a `{key}` node")))
    })
}

fn operands(ast: &Ast, id: NodeId) -> Result<(NodeId, NodeId), Raise> {
    Ok((node_arg(ast, id, "this")?, node_arg(ast, id, "expression")?))
}

fn number(ast: &Ast, id: NodeId) -> Result<Number, Raise> {
    let number = match ast.to_py(id)? {
        PyScalar::Int(text) => Number::int(&text),
        PyScalar::Decimal(text) => Number::decimal(&text),
        _ => None,
    };
    number.ok_or_else(|| Raise::Error(not_ported("a number beyond 128 bits or not finite")))
}

// py: optimizer/simplify.py::_is_number
fn is_number(ast: &Ast, id: NodeId) -> bool {
    ast.is_number(id)
}

// py: optimizer/simplify.py::_is_interval
fn is_interval(ast: &Ast, id: NodeId) -> bool {
    ast.is(id, Kind::Interval) && extract_interval(ast, id).is_some()
}

// py: optimizer/simplify.py::_is_nonnull_constant
fn is_nonnull_constant(ast: &Ast, id: NodeId) -> bool {
    ast.is_any(id, &[Kind::Literal, Kind::Boolean]) || is_date_literal(ast, id)
}

// py: optimizer/simplify.py::_is_constant
fn is_constant(ast: &Ast, mut id: NodeId) -> bool {
    if ast.is(id, Kind::Neg)
        && let Some(this) = ast.child(id, "this")
    {
        id = this;
    }
    ast.is_any(id, &[Kind::Literal, Kind::Boolean, Kind::Null]) || is_date_literal(ast, id)
}

// py: optimizer/simplify.py::_datetrunc_range
fn datetrunc_range(
    date: Temporal,
    unit: &str,
    dialect: &Dialect,
) -> Result<Option<(Temporal, Temporal)>, Raise> {
    let floor = datetime_floor(date, unit, dialect)?;
    if date != floor {
        // This will always be False, except for NULL values
        return Ok(None);
    }
    Ok(Some((floor, add(floor, interval(unit, 1)?)?)))
}

// py: optimizer/simplify.py::_datetrunc_eq_expression
fn datetrunc_eq_expression(
    ast: &mut Ast,
    left: NodeId,
    (low, high): (Temporal, Temporal),
    target_type: Option<NodeId>,
) -> Rule {
    let low = date_literal(ast, low, target_type)?;
    let low = ast.binop(left, Kind::GTE, &Convert::Node(low), false);
    let high = date_literal(ast, high, target_type)?;
    let high = ast.binop(left, Kind::LT, &Convert::Node(high), false);
    Ok(ast.and_(&[low, high], false, true)?)
}

// py: optimizer/simplify.py::_datetrunc_eq
// py: optimizer/simplify.py::_datetrunc_neq
// py: optimizer/simplify.py::Simplifier.DATETRUNC_BINARY_COMPARISONS
fn datetrunc_comparison(
    ast: &mut Ast,
    comparison: Kind,
    left: NodeId,
    date: Temporal,
    unit: &str,
    dialect: &Dialect,
    target_type: Option<NodeId>,
) -> Result<Option<NodeId>, Raise> {
    let next = |floor| add(floor, interval(unit, 1)?);
    let (operator, bound) = match comparison {
        Kind::LT => {
            let floor = datetime_floor(date, unit, dialect)?;
            (Kind::LT, if date == floor { date } else { next(floor)? })
        }
        Kind::GT => (Kind::GTE, next(datetime_floor(date, unit, dialect)?)?),
        Kind::LTE => (Kind::LT, next(datetime_floor(date, unit, dialect)?)?),
        Kind::GTE => (Kind::GTE, date_ceil(date, unit, dialect)?),
        Kind::EQ => {
            return match datetrunc_range(date, unit, dialect)? {
                Some(range) => datetrunc_eq_expression(ast, left, range, target_type).map(Some),
                None => Ok(None),
            };
        }
        _ => {
            let Some((low, high)) = datetrunc_range(date, unit, dialect)? else {
                return Ok(None);
            };
            let low = date_literal(ast, low, target_type)?;
            let low = ast.binop(left, Kind::LT, &Convert::Node(low), false);
            let high = date_literal(ast, high, target_type)?;
            let high = ast.binop(left, Kind::GTE, &Convert::Node(high), false);
            return Ok(Some(ast.or_(&[low, high], false, true)?));
        }
    };
    let bound = date_literal(ast, bound, target_type)?;
    Ok(Some(ast.binop(
        left,
        operator,
        &Convert::Node(bound),
        false,
    )))
}

// py: optimizer/simplify.py::_parenthesize_nested_connector
fn parenthesize_nested_connector(
    ast: &mut Ast,
    expression: NodeId,
    parent: Option<NodeId>,
) -> NodeId {
    // Also under a comparison: `x = DATE_TRUNC(..) = y` becomes `x = a AND b`
    let operators = [Kind::Not, Kind::Binary, Kind::Predicate];
    let needs_parens = ast.is(expression, Kind::Connector)
        && parent.is_some_and(|parent| {
            ast.is_any(parent, &operators) && ast[parent].kind != ast[expression].kind
        });
    match needs_parens {
        true => ast.paren(expression, false),
        false => expression,
    }
}

// py: optimizer/simplify.py::always_true
fn always_true(ast: &Ast, id: NodeId) -> Result<bool, Raise> {
    Ok(match ast[id].kind {
        Kind::Boolean => ast.this(id).truthy(),
        Kind::Literal => ast.is_number(id) && !is_zero(ast, id)?,
        _ => false,
    })
}

// py: optimizer/simplify.py::always_false
fn always_false(ast: &Ast, id: NodeId) -> Result<bool, Raise> {
    Ok(is_false(ast, id) || is_null(ast, id) || is_zero(ast, id)?)
}

// py: optimizer/simplify.py::is_zero
fn is_zero(ast: &Ast, id: NodeId) -> Result<bool, Raise> {
    Ok(ast[id].kind == Kind::Literal && ast.is_number(id) && number(ast, id)?.is_zero())
}

// py: optimizer/simplify.py::is_false
fn is_false(ast: &Ast, id: NodeId) -> bool {
    ast[id].kind == Kind::Boolean && !ast.this(id).truthy()
}

// py: optimizer/simplify.py::is_null
fn is_null(ast: &Ast, id: NodeId) -> bool {
    ast[id].kind == Kind::Null
}

// py: optimizer/simplify.py::eval_boolean
fn eval_boolean<T: Ord>(ast: &mut Ast, expression: NodeId, a: &T, b: &T) -> Option<NodeId> {
    let condition = match ast[expression].kind {
        Kind::Is if ast.get(expression, "negate").truthy() => a != b,
        Kind::EQ | Kind::Is => a == b,
        Kind::NEQ => a != b,
        Kind::GT => a > b,
        Kind::GTE => a >= b,
        Kind::LT => a < b,
        Kind::LTE => a <= b,
        _ => return None,
    };
    Some(boolean_literal(ast, condition))
}

/// `value.date()` of what [`cast_as_datetime`] makes of it.
// py: optimizer/simplify.py::cast_as_date
fn cast_as_date(value: &str) -> Option<Temporal> {
    cast_as_datetime(value).map(Temporal::date)
}

// py: optimizer/simplify.py::cast_as_datetime
fn cast_as_datetime(value: &str) -> Option<Temporal> {
    // `fromisoformat` silently drops fractional digits beyond microseconds
    let submicrosecond = value.as_bytes().windows(8).any(|window| {
        matches!(window[0], b'.' | b',') && window[1..].iter().all(u8::is_ascii_digit)
    });
    match submicrosecond {
        true => None,
        false => Temporal::parse(value),
    }
}

enum DateValue<'a> {
    Text(&'a str),
    Temporal(Temporal),
}

// py: optimizer/simplify.py::cast_value
fn cast_value(ast: &Ast, value: DateValue, to: Option<NodeId>) -> Option<Temporal> {
    // `to` is absent for `exp.DType.DATE.into_expr()`
    let is_date = to.is_none_or(|to| ast.is_type(to, &[DType::DATE]));
    let is_temporal = to.is_some_and(|to| ast.is_type(to, &TEMPORAL_TYPES));
    match value {
        DateValue::Text("") => None,
        DateValue::Text(text) if is_date => cast_as_date(text),
        DateValue::Text(text) if is_temporal => cast_as_datetime(text),
        DateValue::Temporal(value) if is_date => Some(value.date()),
        DateValue::Temporal(value) if is_temporal => Some(value.datetime()),
        _ => None,
    }
}

// py: optimizer/simplify.py::extract_date
fn extract_date_for(ast: &Ast, cast: NodeId, for_comparison: bool) -> Option<Temporal> {
    ferrosql_base::helper::maybe_grow(|| {
        let to = if ast.is(cast, Kind::Cast) {
            Some(ast.child(cast, "to")?)
        } else if ast.is(cast, Kind::TsOrDsToDate) && !ast.get(cast, "format").truthy() {
            None
        } else {
            return None;
        };

        // Let the database round the timestamp before taking the date
        if to.is_some_and(|to| !ast.expressions(to).is_empty()) {
            return None;
        }
        if for_comparison {
            if !ast.is_type(cast, &COMPARABLE_TEMPORAL_TYPES) {
                return None;
            }
        } else if to.is_some_and(|to| {
            ast.is_type(
                to,
                &[DType::TIMESTAMPS, DType::TIMESTAMPMS, DType::TIMESTAMPNS],
            )
        }) {
            return None;
        }

        let this = ast.child(cast, "this")?;
        let value = if ast.is(this, Kind::Literal) {
            DateValue::Text(ast.name(this))
        } else if ast.is_any(this, &[Kind::Cast, Kind::TsOrDsToDate]) {
            // The local date and time of a zoned timestamp depend on the session time zone
            if ast.is_type(this, &[DType::TIMESTAMPTZ, DType::TIMESTAMPLTZ]) {
                return None;
            }
            DateValue::Temporal(extract_date_for(ast, this, for_comparison)?)
        } else {
            return None;
        };
        cast_value(ast, value, to)
    })
}

fn extract_date(ast: &Ast, cast: NodeId) -> Option<Temporal> {
    extract_date_for(ast, cast, false)
}

// py: optimizer/simplify.py::_is_date_literal
fn is_date_literal(ast: &Ast, id: NodeId) -> bool {
    extract_date(ast, id).is_some()
}

// py: optimizer/simplify.py::_comparable_datetimes
fn comparable_datetimes(
    ast: &Ast,
    a: NodeId,
    b: NodeId,
    dialect: &Dialect,
) -> Option<(Temporal, Temporal)> {
    let naive = |id| {
        let value = extract_date_for(ast, id, true)?.datetime();
        (!value.is_aware()).then_some(value)
    };
    let (left, right) = (naive(a)?, naive(b)?);
    if !dialect.fold_mixed_temporal_comparisons
        && !same_type(ast, extract_type(ast, &[a]), extract_type(ast, &[b]))
    {
        return None;
    }
    Some((left, right))
}

fn same_type(ast: &Ast, a: Option<NodeId>, b: Option<NodeId>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => ast.eq(a, b),
        (a, b) => a == b,
    }
}

// py: optimizer/simplify.py::extract_interval
fn extract_interval(ast: &Ast, expression: NodeId) -> Option<Delta> {
    let this = ast.child(expression, "this")?;
    let value = match ast.to_py(this).ok()? {
        PyScalar::Int(text) | PyScalar::Decimal(text) | PyScalar::Str(text) => text,
        PyScalar::Bool(value) => u8::from(value).to_string(),
        PyScalar::None => return None,
    };
    let n = to_int(&value, 4300).ok()??;
    let unit = ast.text(expression, "unit").to_lowercase();
    interval(&unit, n).ok()
}

// py: optimizer/simplify.py::_is_exact_interval_move
fn is_exact_interval_move(
    ast: &Ast,
    op: NodeId,
    operand: NodeId,
    literal: NodeId,
    interval: NodeId,
    dialect: &Dialect,
) -> Result<bool, Raise> {
    let delta = extract_interval(ast, interval);
    let value = extract_date(ast, literal);
    let (Some(mut delta), Some(value)) = (delta, value) else {
        return Ok(false);
    };

    // Moving a sub-day interval across a comparison can bypass a DATE overload or change the
    // clock time across a DST transition
    if !is_date_unit(ast, ast.child(interval, "unit")) {
        if !ast.is_any(op, dialect.fold_subday_date_intervals)
            || !same_type(ast, ast.type_of(operand), ast.type_of(literal))
        {
            return Ok(false);
        }
        if ast.is_type(operand, &[DType::DATE]) {
            return Ok(ast.is_type(op, &[DType::DATE]) && !add(value, delta)?.is_datetime());
        }
        return Ok(ast.is_type(
            operand,
            &[DType::DATETIME, DType::TIMESTAMP, DType::TIMESTAMPNTZ],
        ));
    }
    if delta.months == 0 {
        return Ok(true);
    }
    if ast.is_any(op, &[Kind::Sub, Kind::DateSub, Kind::DatetimeSub]) {
        delta = delta.negated();
    }
    let moved = add(value, delta.negated())?;

    // Exact iff `moved` is the only x with x + delta = value
    let next = add(moved, Delta::new(0, 1, 0))?;
    Ok(add(moved, delta)? == value && add(next, delta)? != value)
}

// py: sqlglot/helper.py::is_date_unit
pub fn is_date_unit(ast: &Ast, unit: Option<NodeId>) -> bool {
    unit.is_some_and(|unit| {
        matches!(
            ast.name(unit).to_lowercase().as_str(),
            "day" | "week" | "month" | "quarter" | "year" | "year_month"
        )
    })
}

// py: optimizer/simplify.py::extract_type
fn extract_type(ast: &Ast, expressions: &[NodeId]) -> Option<NodeId> {
    let mut target_type = None;
    for &expression in expressions {
        target_type = match ast.is(expression, Kind::Cast) {
            true => ast.child(expression, "to"),
            false => ast.type_of(expression),
        };
        if target_type.is_some() {
            break;
        }
    }
    target_type
}

// py: optimizer/simplify.py::date_literal
fn date_literal(ast: &mut Ast, date: Temporal, target_type: Option<NodeId>) -> Rule {
    let to = match target_type.filter(|to| ast.is_type(*to, &TEMPORAL_TYPES)) {
        Some(to) => Value::Node(to),
        None if date.is_datetime() => Value::DType(DType::DATETIME),
        None => Value::DType(DType::DATE),
    };
    let literal = ast.literal_string(&date.to_string());
    Ok(ast.cast(literal, &to, &[], true)?)
}

// py: optimizer/simplify.py::interval
fn interval(unit: &str, n: i128) -> Result<Delta, Raise> {
    const SECOND: i128 = 1_000_000;
    let times = |factor: i128| {
        n.checked_mul(factor)
            .ok_or_else(|| Raise::Value("date value out of range".to_owned()))
    };
    Ok(match unit {
        "year" => Delta::new(times(12)?, 0, 0),
        "quarter" => Delta::new(times(3)?, 0, 0),
        "month" => Delta::new(n, 0, 0),
        "week" => Delta::new(0, times(7)?, 0),
        "day" => Delta::new(0, n, 0),
        "hour" => Delta::new(0, 0, times(3600 * SECOND)?),
        "minute" => Delta::new(0, 0, times(60 * SECOND)?),
        "second" => Delta::new(0, 0, times(SECOND)?),
        "millisecond" => Delta::new(0, 0, times(1000)?),
        "microsecond" => Delta::new(0, 0, n),
        _ => return Err(unsupported_unit(unit)),
    })
}

fn unsupported_unit(unit: &str) -> Raise {
    Raise::UnsupportedUnit(format!("Unsupported unit: {unit}"))
}

fn add(date: Temporal, delta: Delta) -> Result<Temporal, Raise> {
    date.add(delta)
        .map_err(|message| Raise::Value(message.to_owned()))
}

// py: optimizer/simplify.py::datetime_floor
fn datetime_floor(d: Temporal, unit: &str, dialect: &Dialect) -> Result<Temporal, Raise> {
    // Truncate sub-day units, only valid for datetime inputs
    if let Some(mut clock) = d.clock {
        let step = match unit {
            "hour" => Some(3_600_000_000),
            "minute" => Some(60_000_000),
            "second" => Some(1_000_000),
            "millisecond" => Some(1000),
            "microsecond" => Some(1),
            _ => None,
        };
        if let Some(step) = step {
            clock.micros -= clock.micros % step;
            return Ok(Temporal {
                clock: Some(clock),
                ..d
            });
        }
    }

    let (year, month, _) = d.civil();
    let mut result = match unit {
        "year" => d.with_date(year, 1, 1),
        "quarter" => d.with_date(year, (month - 1) / 3 * 3 + 1, 1),
        "month" => d.with_date(year, month, 1),
        // Week truncation respects dialect.WEEK_OFFSET (0=Monday, -1=Sunday)
        "week" => {
            let back = (d.weekday() - dialect.week_offset).rem_euclid(7);
            add(d, Delta::new(0, -i128::from(back), 0))?
        }
        "day" => d,
        _ => return Err(unsupported_unit(unit)),
    };
    // For datetime inputs, zero out the time component after date-level truncation
    if let Some(clock) = &mut result.clock {
        clock.micros = 0;
    }
    Ok(result)
}

// py: optimizer/simplify.py::_trunc_unit
fn trunc_unit(ast: &Ast, unit: Option<NodeId>, dialect: &Dialect) -> Result<String, Raise> {
    let Some(unit) = unit else {
        return Err(Raise::Error(not_ported("DATE_TRUNC without a unit")));
    };
    let name = ast.name(unit);
    if ast.is(unit, Kind::WeekStart) {
        const DAYS: [&str; 7] = [
            "MONDAY",
            "TUESDAY",
            "WEDNESDAY",
            "THURSDAY",
            "FRIDAY",
            "SATURDAY",
            "SUNDAY",
        ];
        let name = name.to_uppercase();
        let day = DAYS.iter().zip(1..).find(|(day, _)| **day == name);
        if day.map(|(_, day)| day) != Some(dialect.week_offset.rem_euclid(7) + 1) {
            return Err(unsupported_unit(&name));
        }
        return Ok("week".to_owned());
    }
    Ok(name.to_lowercase())
}

// py: optimizer/simplify.py::date_ceil
fn date_ceil(d: Temporal, unit: &str, dialect: &Dialect) -> Result<Temporal, Raise> {
    let floor = datetime_floor(d, unit, dialect)?;
    if floor == d {
        return Ok(d);
    }
    add(floor, interval(unit, 1)?)
}

// py: optimizer/simplify.py::boolean_literal
fn boolean_literal(ast: &mut Ast, condition: bool) -> NodeId {
    make!(ast, Kind::Boolean, this = condition)
}

fn null(ast: &mut Ast) -> NodeId {
    make!(ast, Kind::Null)
}

/// A class that holds the dialect the rules depend on.
// py: optimizer/simplify.py::Simplifier
pub struct Simplifier<'a> {
    dialect: &'a Dialect,
    annotate_new_expressions: bool,
    schema: RefCell<Option<MappingSchema>>,
    /// Off before types are annotated: a column may turn out to be a float.
    pub moves_constants: bool,
}

impl<'a> Simplifier<'a> {
    // py: optimizer/simplify.py::Simplifier.__init__
    pub fn new(dialect: &'a Dialect, annotate_new_expressions: bool) -> Self {
        Self {
            dialect,
            annotate_new_expressions,
            schema: RefCell::new(None),
            moves_constants: true,
        }
    }

    /// Runs `TypeAnnotator(schema=ensure_schema(None, dialect), overwrite_types=False)`, which
    /// leaves alone the nodes whose type is known.
    fn with_annotator(
        &self,
        ast: &mut Ast,
        run: impl FnOnce(&mut TypeAnnotator) -> Result<(), SqlglotError>,
    ) -> Result<(), Raise> {
        let mut slot = self.schema.borrow_mut();
        let schema = match slot.as_mut() {
            Some(schema) => schema,
            None => {
                let empty = || Mapping::Dict(Vec::new());
                let dialect = self.dialect.clone();
                let created = MappingSchema::new(empty(), empty(), Ast::new(), dialect, true)?;
                slot.insert(created)
            }
        };
        Ok(run(&mut TypeAnnotator::new(ast, schema, false))?)
    }

    /// Annotates what a rule replaced `expression` with.
    // py: optimizer/simplify.py::annotate_types_on_change
    fn on_change(&self, ast: &mut Ast, expression: NodeId, new: Rule) -> Rule {
        let new = new?;
        if self.annotate_new_expressions && new != expression && !ast.eq(expression, new) {
            self.with_annotator(ast, |annotator| annotator.annotate(new, false))?;
            // The new expression keeps the original type
            ast[new].dtype = ast.type_of(expression);
        }
        Ok(new)
    }

    // py: optimizer/simplify.py::Simplifier.simplify
    pub fn simplify(
        &self,
        ast: &mut Ast,
        mut expression: NodeId,
        constant_propagation: bool,
        coalesce_simplification: bool,
    ) -> Result<NodeId, SqlglotError> {
        ferrosql_base::helper::maybe_grow(|| {
            let mut wheres = Vec::new();
            let mut joins = Vec::new();
            let mut keys = Vec::new();
            let mut walk = Walk::new(expression, true);

            let mut pre = Vec::new();
            let mut post = Vec::new();
            while let Some(node) = walk.next(ast) {
                let is_condition = ast.is(node, Kind::Condition);
                if is_condition || ast[node].meta.get(FINAL).truthy() {
                    walk.prune();
                }
                if ast[node].meta.get(FINAL).truthy() {
                    continue;
                }
                if ast.is(node, Kind::Ordered)
                    && let Some(key) = ast.child(node, "this")
                    && !ast.is(key, Kind::Column)
                {
                    keys.push((node, ast.copy(key)));
                }

                // group by expressions cannot be simplified, the projection must match the key
                if let Some(group) = ast.child(node, "group")
                    && ast.is(node, Kind::Selectable)
                {
                    self.mark_group_keys(ast, node, group)?;
                }

                if is_condition {
                    let mut simplified = node;
                    let mut prev_hash: Option<u64> = None;
                    loop {
                        let rev_before = ast.revision();
                        let next = self.simplify_one(
                            ast,
                            simplified,
                            constant_propagation,
                            coalesce_simplification,
                            &mut pre,
                            &mut post,
                        )?;
                        let mutated = next != simplified || ast.revision() != rev_before;
                        simplified = next;
                        if !mutated {
                            break;
                        }
                        let now = ast.hash(simplified);
                        if prev_hash == Some(now) {
                            break;
                        }
                        prev_hash = Some(now);
                    }
                    if node == expression {
                        expression = simplified;
                    }
                } else if ast.is(node, Kind::Where) {
                    wheres.push(node);
                } else if ast.is(node, Kind::Join) {
                    // snowflake match_conditions have very strict ordering rules
                    if let Some(condition) = ast.child(node, "match_condition") {
                        set_final(ast, condition);
                    }
                    joins.push(node);
                }
            }

            // A key folded to a constant reads as a column position, or DuckDB refuses it
            for (ordered, key) in keys {
                let constant = [Kind::Literal, Kind::Boolean, Kind::Null, Kind::Neg];
                if ast
                    .child(ordered, "this")
                    .is_some_and(|new| ast.is_any(ast.unnest(new), &constant))
                {
                    ast.set(ordered, "this", key);
                }
            }
            for filter in wheres {
                let Some(this) = ast.child(filter, "this") else {
                    continue;
                };
                let in_filter = ast[filter]
                    .parent
                    .is_some_and(|parent| ast.is(parent, Kind::Filter));
                if always_true(ast, this)? && !in_filter {
                    ast.pop(filter);
                }
            }
            for join in joins {
                // Only an inner join can become a CROSS JOIN
                let Some(on) = ast.child(join, "on") else {
                    continue;
                };
                if always_true(ast, on)?
                    && !ast.get(join, "using").truthy()
                    && !ast.get(join, "method").truthy()
                    && ast.text(join, "side").is_empty()
                    && matches!(ast.text(join, "kind").to_uppercase().as_str(), "" | "INNER")
                {
                    ast.pop(on);
                    ast.set(join, "side", Value::None);
                    ast.set(join, "kind", "CROSS");
                }
            }
            Ok(expression)
        })
    }

    fn mark_group_keys(
        &self,
        ast: &mut Ast,
        node: NodeId,
        group: NodeId,
    ) -> Result<(), SqlglotError> {
        let groups = nodes(ast, group, "expressions");
        set_final(ast, group);
        let is_key = |ast: &Ast, root: NodeId| {
            ast.walk(root, true)
                .any(|n| groups.iter().any(|key| ast.eq(*key, n)))
        };
        for select in ast.selects(node)? {
            if is_key(ast, select) {
                set_final(ast, select);
            }
        }
        if let Some(having) = ast.child(node, "having")
            && is_key(ast, having)
        {
            set_final(ast, having);
        }
        Ok(())
    }

    // py: optimizer/simplify.py::Simplifier._simplify
    fn simplify_one(
        &self,
        ast: &mut Ast,
        expression: NodeId,
        constant_propagation: bool,
        coalesce_simplification: bool,
        pre: &mut Vec<NodeId>,
        post: &mut Vec<(NodeId, Option<NodeId>)>,
    ) -> Result<NodeId, SqlglotError> {
        pre.clear();
        post.clear();
        pre.push(expression);
        let pre_rev = ast.revision();

        while let Some(original) = pre.pop() {
            let mut node = original;
            if !ast.is_any(node, &SIMPLIFIABLE) {
                if ast.is(node, Kind::Query) {
                    self.simplify(ast, node, constant_propagation, coalesce_simplification)?;
                }
                continue;
            }
            let parent = ast[node].parent;
            let root = node == expression;

            node = self.rewrite_between(ast, node)?;
            node = self.uniq_sort(ast, node, root)?;
            node = self.absorb_and_eliminate(ast, node, root)?;
            node = self.simplify_concat(ast, node)?;
            node = self.simplify_conditionals(ast, node)?;
            if constant_propagation {
                node = propagate_constants(ast, node, root)?;
            }

            if node != original {
                if holds_bitwise_not(ast, parent, node) && !ast.is(node, Kind::Paren) {
                    node = ast.paren(node, false);
                }
                ast.replace(original, node);
            }
            let children = ast.iter_expressions(node).rev();
            pre.extend(children.filter(|n| !ast[*n].meta.get(FINAL).truthy()));
            post.push((node, parent));
        }

        let pre_mutated = ast.revision() != pre_rev;
        let mut node = expression;
        while let Some((original, parent)) = post.pop() {
            let root = original == expression;

            if pre_mutated {
                // Resets the parent pointers, which the rules above can leave inconsistent
                let mut args = std::mem::take(&mut ast[original].args);
                let mut has_none = false;
                for (key, value) in args.entries() {
                    if value.is_none() {
                        has_none = true;
                    } else {
                        ast.set_parent(original, key, value, None);
                    }
                }
                if has_none {
                    args.retain(|_, value| !value.is_none());
                }
                ast[original].args = args;
            }

            node = self.simplify_not(ast, original)?;
            node = flatten(ast, node);
            node = self.simplify_connectors(ast, node, root)?;
            node = self.remove_complements(ast, node, root)?;
            if coalesce_simplification {
                let coalesce = node;
                node = self.simplify_coalesce(ast, node)?;
                if node != coalesce && holds_bitwise_not(ast, parent, node) {
                    node = ast.paren(node, false);
                }
            }
            if ast[node].parent != parent {
                ast[node].parent = parent;
            }

            node = self.simplify_literals(ast, node, root)?;
            node = self.simplify_equality(ast, node)?;
            node = simplify_parens(ast, node, self.dialect)?;
            // the following rules see the real parent, not a Paren about to be replaced
            if ast[node].parent != parent {
                ast[node].parent = parent;
            }
            node = self.simplify_datetrunc(ast, node)?;
            node = self.sort_comparison(ast, node)?;
            node = self.simplify_startswith(ast, node)?;

            if node != original {
                ast.replace(original, node);
            }
        }
        Ok(node)
    }

    /// Rewrites x between y and z to x >= y AND x <= z.
    // py: optimizer/simplify.py::Simplifier.rewrite_between
    pub fn rewrite_between(
        &self,
        ast: &mut Ast,
        expression: NodeId,
    ) -> Result<NodeId, SqlglotError> {
        if !ast.is(expression, Kind::Between) {
            return Ok(expression);
        }
        let new = self.between(ast, expression);
        Ok(self.on_change(ast, expression, new)?)
    }

    fn between(&self, ast: &mut Ast, expression: NodeId) -> Rule {
        // `AND` binds looser than `NOT` and than a comparison around the `BETWEEN`
        let operand = ast[expression].parent.is_some_and(|parent| {
            ast.is_any(parent, &[Kind::Not, Kind::Binary, Kind::Predicate])
                && !ast.is(parent, Kind::Connector)
        });
        let symmetric = ast.get(expression, "symmetric").truthy();
        let this = node_arg(ast, expression, "this")?;
        let low = node_arg(ast, expression, "low")?;
        let high = node_arg(ast, expression, "high")?;

        let range = |ast: &mut Ast, low: NodeId, high: NodeId| {
            let left = ast.copy(this);
            let lower = make!(ast, Kind::GTE, this = left, expression = low);
            let left = ast.copy(this);
            let upper = make!(ast, Kind::LTE, this = left, expression = high);
            ast.and_(&[lower, upper], false, true)
        };
        let mut new = range(ast, low, high)?;
        if symmetric {
            let (low, high) = (ast.copy(low), ast.copy(high));
            let swapped = range(ast, high, low)?;
            new = ast.or_(&[new, swapped], false, true)?;
        }
        if operand || symmetric {
            new = ast.paren(new, false);
        }
        Ok(new)
    }

    /// Demorgan's Law.
    // py: optimizer/simplify.py::Simplifier.simplify_not
    fn simplify_not(&self, ast: &mut Ast, expression: NodeId) -> Rule {
        if !ast.is(expression, Kind::Not) {
            return Ok(expression);
        }
        let new = self.not(ast, expression);
        self.on_change(ast, expression, new)
    }

    fn not(&self, ast: &mut Ast, expression: NodeId) -> Rule {
        let this = node_arg(ast, expression, "this")?;
        let parent = ast[expression].parent;
        let null_and_true = |ast: &mut Ast| -> Rule {
            let operands = [null(ast), boolean_literal(ast, true)];
            let and = ast.and_(&operands, false, true)?;
            // As sqlglot: none under `IS`
            let parent = parent.filter(|&p| ast.is_any(p, &[Kind::Not, Kind::Connector]));
            Ok(parenthesize_nested_connector(ast, and, parent))
        };
        if is_null(ast, this) {
            return null_and_true(ast);
        }
        if let Some(complement) = complement_comparison(ast[this].kind) {
            let (left, mut right) = operands(ast, this)?;
            let other = match ast[right].kind {
                Kind::All => Some(Kind::Any),
                Kind::Any => Some(Kind::All),
                _ => None,
            };
            if let Some(other) = other {
                let subquery = node_arg(ast, right, "this")?;
                right = make!(ast, other, this = subquery);
            }
            let new = make!(ast, complement, this = left, expression = right);
            return Ok(ast.paren(new, false));
        }
        if ast.is(this, Kind::Paren) {
            let condition = ast.unnest(this);
            if ast.is_any(condition, &AND_OR) {
                let (left, right) = operands(ast, condition)?;
                let is_and = ast.is(condition, Kind::And);
                let negated = [ast.not_(left, false), ast.not_(right, false)];
                let new = match is_and {
                    true => ast.or_(&negated, false, true)?,
                    false => ast.and_(&negated, false, true)?,
                };
                return Ok(ast.paren(new, false));
            }
            if is_null(ast, condition) {
                return null_and_true(ast);
            }
        }
        if always_true(ast, this)? {
            return Ok(boolean_literal(ast, false));
        }
        if is_false(ast, this) {
            return Ok(boolean_literal(ast, true));
        }
        if ast.is(this, Kind::Not) && self.dialect.safe_to_eliminate_double_negation {
            let inner = node_arg(ast, this, "this")?;
            if ast.is_type(inner, &[DType::BOOLEAN]) {
                // NOT NOT x -> x, if x is BOOLEAN type
                return Ok(inner);
            }
        }
        Ok(expression)
    }

    // py: optimizer/simplify.py::Simplifier.simplify_connectors
    fn simplify_connectors(&self, ast: &mut Ast, expression: NodeId, root: bool) -> Rule {
        if !ast.is(expression, Kind::Connector) {
            return Ok(expression);
        }
        let new = self.connectors(ast, expression, root);
        self.on_change(ast, expression, new)
    }

    fn connectors(&self, ast: &mut Ast, expression: NodeId, root: bool) -> Rule {
        let mut original_parent = ast[expression].parent;
        let mut new = self.flat_simplify(ast, expression, Self::connector_pair, root)?;

        // A connector reduced to a column must stay boolean
        if !ast.is_any(new, &[Kind::Connector, Kind::Boolean])
            && !ast.is_type(new, &[DType::BOOLEAN])
        {
            loop {
                if original_parent.is_some_and(|parent| ast.is(parent, Kind::Connector)) {
                    break;
                }
                match original_parent.filter(|parent| ast.is(*parent, Kind::Paren)) {
                    Some(paren) => original_parent = ast[paren].parent,
                    None => {
                        let truth = boolean_literal(ast, true);
                        new = ast.and_(&[new, truth], false, true)?;
                        break;
                    }
                }
            }
        }
        Ok(new)
    }

    // py: optimizer/simplify.py::Simplifier.simplify_connectors._simplify_connectors
    fn connector_pair(
        &self,
        ast: &mut Ast,
        expression: NodeId,
        left: NodeId,
        right: NodeId,
    ) -> Result<Option<NodeId>, Raise> {
        let nulls = (is_null(ast, left), is_null(ast, right));
        if ast.is(expression, Kind::And) {
            if is_false(ast, left) || is_false(ast, right) {
                return Ok(Some(boolean_literal(ast, false)));
            }
            if is_zero(ast, left)? || is_zero(ast, right)? {
                return Ok(Some(boolean_literal(ast, false)));
            }
            if (nulls.0 && nulls.1)
                || (nulls.0 && always_true(ast, right)?)
                || (always_true(ast, left)? && nulls.1)
            {
                return Ok(Some(null(ast)));
            }
            let truths = (always_true(ast, left)?, always_true(ast, right)?);
            match truths {
                (true, true) => Ok(Some(boolean_literal(ast, true))),
                (true, false) => Ok(Some(right)),
                (false, true) => Ok(Some(left)),
                (false, false) => self.simplify_comparison(ast, expression, left, right, false),
            }
        } else if ast.is(expression, Kind::Or) {
            if always_true(ast, left)? || always_true(ast, right)? {
                return Ok(Some(boolean_literal(ast, true)));
            }
            if (nulls.0 && nulls.1)
                || (nulls.0 && always_false(ast, right)?)
                || (always_false(ast, left)? && nulls.1)
            {
                return Ok(Some(null(ast)));
            }
            if is_false(ast, left) {
                return Ok(Some(right));
            }
            if is_false(ast, right) {
                return Ok(Some(left));
            }
            self.simplify_comparison(ast, expression, left, right, true)
        } else {
            Ok(None)
        }
    }

    // py: optimizer/simplify.py::Simplifier._simplify_comparison
    fn simplify_comparison(
        &self,
        ast: &mut Ast,
        expression: NodeId,
        left: NodeId,
        right: NodeId,
        or_: bool,
    ) -> Result<Option<NodeId>, Raise> {
        let new = self.comparison(ast, expression, left, right, or_)?;
        if let Some(new) = new {
            self.on_change(ast, expression, Ok(new))?;
        }
        Ok(new)
    }

    fn comparison(
        &self,
        ast: &mut Ast,
        expression: NodeId,
        left: NodeId,
        right: NodeId,
        or_: bool,
    ) -> Result<Option<NodeId>, Raise> {
        if !(ast.is_any(left, &COMPARISONS) && ast.is_any(right, &COMPARISONS)) {
            return Ok(None);
        }
        let negated = |e| ast.is(e, Kind::Is) && ast.get(e, "negate").truthy();
        if negated(left) || negated(right) {
            return Ok(None);
        }
        // A pair can only combine if both are ranges in the same direction or, under AND, if
        // they are comparisons of different kinds
        let same_direction = (ast.is_any(left, &LT_LTE) && ast.is_any(right, &LT_LTE))
            || (ast.is_any(left, &GT_GTE) && ast.is_any(right, &GT_GTE));
        if !same_direction && (or_ || ast[left].kind == ast[right].kind) {
            return Ok(None);
        }

        let (ll, lr) = operands(ast, left)?;
        let (rl, rr) = operands(ast, right)?;
        let contains = |set: &[NodeId], id| set.iter().any(|item| ast.eq(*item, id));
        let unique = |a, b| if ast.eq(a, b) { vec![a] } else { vec![a, b] };
        let (largs, rargs) = (unique(ll, lr), unique(rl, rr));

        let matching: Vec<_> = largs
            .iter()
            .copied()
            .filter(|id| contains(&rargs, *id))
            .collect();
        let columns: Vec<_> = matching
            .iter()
            .copied()
            .filter(|m| !is_constant(ast, *m) && ast.find(*m, &NONDETERMINISTIC, true).is_none())
            .collect();
        if matching.is_empty() || columns.is_empty() {
            return Ok(None);
        }
        let other = |args: &[NodeId]| args.iter().copied().find(|id| !contains(&columns, *id));
        let (Some(l), Some(r)) = (other(&largs), other(&rargs)) else {
            return Ok(Some(expression));
        };

        let (l, r) = if ast.is_number(l) && ast.is_number(r) {
            (
                Operand::Number(number(ast, l)?),
                Operand::Number(number(ast, r)?),
            )
        } else if ast.is_string(l) && ast.is_string(r) {
            if !columns.iter().all(|c| ast.is_type(*c, &TEXT_TYPES)) {
                return Ok(None);
            }
            (
                Operand::Text(ast.name(l).to_owned()),
                Operand::Text(ast.name(r).to_owned()),
            )
        } else if let Some((l, r)) = comparable_datetimes(ast, l, r, self.dialect) {
            (Operand::Temporal(l), Operand::Temporal(r))
        } else {
            return Ok(None);
        };

        if same_direction && ast[left].kind != ast[right].kind && l == r {
            let preferred = if or_ {
                [Kind::LTE, Kind::GTE]
            } else {
                [Kind::LT, Kind::GT]
            };
            return Ok(Some(if ast.is_any(left, &preferred) {
                left
            } else {
                right
            }));
        }

        let never =
            (is_nonnull(ast, left) && is_nonnull(ast, right)).then(|| boolean_literal(ast, false));

        for ((a, av), (b, bv)) in [((left, &l), (right, &r)), ((right, &r), (left, &l))] {
            if ast.is_any(a, &LT_LTE) && ast.is_any(b, &LT_LTE) {
                let keep_left = if or_ { av > bv } else { av <= bv };
                return Ok(Some(if keep_left { left } else { right }));
            }
            if ast.is_any(a, &GT_GTE) && ast.is_any(b, &GT_GTE) {
                let keep_left = if or_ { av < bv } else { av >= bv };
                return Ok(Some(if keep_left { left } else { right }));
            }
            if ast.is(a, Kind::LT) && ast.is_any(b, &GT_GTE) {
                if av <= bv {
                    return Ok(never);
                }
            } else if ast.is(a, Kind::GT) && ast.is_any(b, &LT_LTE) {
                if av >= bv {
                    return Ok(never);
                }
            } else if ast.is(a, Kind::EQ) {
                let is_never = match ast[b].kind {
                    Kind::LT => av >= bv,
                    Kind::LTE => av > bv,
                    Kind::GT => av <= bv,
                    Kind::GTE => av < bv,
                    Kind::NEQ => av == bv,
                    _ => continue,
                };
                return Ok(if is_never { never } else { Some(a) });
            }
        }
        Ok(None)
    }

    /// A AND NOT A -> FALSE and A OR NOT A -> TRUE, only for non-NULL A.
    // py: optimizer/simplify.py::Simplifier.remove_complements
    fn remove_complements(&self, ast: &mut Ast, expression: NodeId, root: bool) -> Rule {
        if !(ast.is_any(expression, &AND_OR) && (root || !ast.same_parent(expression))) {
            return Ok(expression);
        }
        if !is_nonnull(ast, expression) {
            return Ok(expression);
        }
        let ops: Vec<_> = ast.flatten(expression, true).collect();
        if !ops.iter().any(|&op| ast.is(op, Kind::Not)) {
            return Ok(expression);
        }
        let keys: FastSet<_> = ops.iter().map(|op| key(ast, *op)).collect();
        let complemented = ops.iter().any(|op| {
            ast.is(*op, Kind::Not)
                && ast
                    .child(*op, "this")
                    .is_some_and(|this| keys.contains(&key(ast, this)))
        });
        if !complemented {
            return Ok(expression);
        }
        let new = boolean_literal(ast, !ast.is(expression, Kind::And));
        self.on_change(ast, expression, Ok(new))
    }

    /// C AND A AND B AND B -> A AND B AND C
    // py: optimizer/simplify.py::Simplifier.uniq_sort
    pub fn uniq_sort(
        &self,
        ast: &mut Ast,
        expression: NodeId,
        root: bool,
    ) -> Result<NodeId, SqlglotError> {
        if !(ast.is(expression, Kind::Connector) && (root || !ast.same_parent(expression))) {
            return Ok(expression);
        }
        let new = self.sorted(ast, expression);
        Ok(self.on_change(ast, expression, new)?)
    }

    fn sorted(&self, ast: &mut Ast, expression: NodeId) -> Rule {
        let flattened: Vec<_> = ast.flatten(expression, true).collect();
        let kind = if ast.is(expression, Kind::Xor) {
            Kind::Xor
        } else if ast.is(expression, Kind::And) {
            Kind::And
        } else {
            Kind::Or
        };
        let combine = |ast: &mut Ast, operands: &[NodeId]| match kind {
            Kind::Xor => ast.xor(operands, false, true),
            Kind::And => ast.and_(operands, false, true),
            _ => ast.or_(operands, false, true),
        };
        // Do not deduplicate XOR as A XOR A != A if A == True
        let mut buf = String::with_capacity(flattened.len() * 32);
        let mut stack = Vec::with_capacity(16);
        let mut raw: Vec<(usize, usize, NodeId)> = Vec::with_capacity(flattened.len());
        for &e in &flattened {
            let start = buf.len();
            generate_into(ast, e, false, &mut stack, &mut buf)?;
            raw.push((start, buf.len(), e));
        }
        let mut arr: Vec<(&str, NodeId)> = Vec::with_capacity(raw.len());
        if raw.len() <= 8 {
            for &(start, end, e) in &raw {
                let sql = &buf[start..end];
                match arr.iter_mut().find(|(known, _)| *known == sql) {
                    Some((_, slot)) if kind != Kind::Xor => *slot = e,
                    _ => arr.push((sql, e)),
                }
            }
        } else {
            let mut positions: crate::trie::FastMap<&str, usize> = crate::trie::FastMap::default();
            for &(start, end, e) in &raw {
                let sql = &buf[start..end];
                match positions.get(sql) {
                    Some(&at) if kind != Kind::Xor => arr[at].1 = e,
                    _ => {
                        positions.insert(sql, arr.len());
                        arr.push((sql, e));
                    }
                }
            }
        }

        // check if the operands are already sorted, if not sort them
        if arr.windows(2).any(|pair| pair[1].0 < pair[0].0) {
            arr.sort_by(|a, b| a.0.cmp(b.0));
            let operands: Vec<_> = arr.iter().map(|(_, e)| *e).collect();
            return Ok(combine(ast, &operands)?);
        }
        // we didn't have to sort but maybe we need to dedup
        if kind != Kind::Xor
            && arr.len() < flattened.len()
            && let Some(&unique) = flattened.first()
        {
            if arr.len() == 1 {
                let truth = boolean_literal(ast, true);
                return Ok(ast.and_(&[unique, truth], false, true)?);
            }
            let operands: Vec<_> = arr.iter().map(|(_, e)| *e).collect();
            return Ok(combine(ast, &operands)?);
        }
        Ok(expression)
    }

    /// Absorption and elimination of the operands of AND and OR.
    // py: optimizer/simplify.py::Simplifier.absorb_and_eliminate
    fn absorb_and_eliminate(&self, ast: &mut Ast, expression: NodeId, root: bool) -> Rule {
        if !(ast.is_any(expression, &AND_OR) && (root || !ast.same_parent(expression))) {
            return Ok(expression);
        }
        // The expression is mutated in place, so it never differs from itself
        let kind = match ast.is(expression, Kind::And) {
            true => Kind::Or,
            false => Kind::And,
        };
        let ops: Vec<_> = ast.flatten(expression, true).collect();
        if !ops.iter().any(|&op| ast.is(op, kind)) {
            return Ok(expression);
        }
        let sorted_keys = |ast: &Ast, op| -> Vec<Key> {
            let mut keys: Vec<Key> = ast.flatten(op, true).map(|i| key(ast, i)).collect();
            keys.sort_unstable();
            keys.dedup();
            keys
        };
        let norm_pair = |k1: Key, k2: Key| if k1 <= k2 { (k1, k2) } else { (k2, k1) };
        let not_of_nonnull = |ast: &Ast, id| {
            ast.child(id, "this")
                .filter(|this| ast.is(id, Kind::Not) && is_nonnull(ast, *this))
        };

        // All operands, to find complements; sub-operands, to find subsets; and pairs of
        // complements, to eliminate
        let mut op_set: FastSet<Key> = FastSet::default();
        let mut subsets: Vec<Vec<Key>> = Vec::with_capacity(ops.len());
        let mut op_subset: Vec<Option<usize>> = Vec::with_capacity(ops.len());
        let mut subops: FastMap<Key, Vec<usize>> = FastMap::default();
        let mut pairs: FastMap<(Key, Key), Vec<(NodeId, NodeId)>> = FastMap::default();

        for &op in &ops {
            let op_key = key(ast, op);
            op_set.insert(op_key);
            if !ast.is(op, kind) {
                let idx = subsets.len();
                subsets.push(vec![op_key]);
                subops.entry(op_key).or_default().push(idx);
                op_subset.push(None);
                continue;
            }
            let subset = sorted_keys(ast, op);
            let idx = subsets.len();
            for &i in &subset {
                subops.entry(i).or_default().push(idx);
            }
            subsets.push(subset);
            op_subset.push(Some(idx));
            let [a, b] = ast.unnest_operands(op)[..] else {
                continue;
            };
            if let Some(this) = not_of_nonnull(ast, a) {
                pairs
                    .entry(norm_pair(key(ast, this), key(ast, b)))
                    .or_default()
                    .push((op, b));
            }
            if let Some(this) = not_of_nonnull(ast, b) {
                pairs
                    .entry(norm_pair(key(ast, a), key(ast, this)))
                    .or_default()
                    .push((op, a));
            }
        }

        'ops: for (&op, subset_idx) in ops.iter().zip(op_subset) {
            let Some(subset_idx) = subset_idx else {
                continue;
            };
            let [a, b] = ast.unnest_operands(op)[..] else {
                continue;
            };
            for operand in [a, b] {
                if let Some(this) = not_of_nonnull(ast, operand)
                    && op_set.contains(&key(ast, this))
                {
                    let value = boolean_literal(ast, kind == Kind::And);
                    ast.replace(operand, value);
                    continue 'ops;
                }
            }
            let superset = &subsets[subset_idx];
            let is_absorbed = superset.iter().any(|i| {
                subops.get(i).is_some_and(|indices| {
                    indices
                        .iter()
                        .any(|&idx| is_sorted_subset(&subsets[idx], superset))
                })
            });
            if is_absorbed {
                let value = boolean_literal(ast, kind != Kind::And);
                ast.replace(op, value);
                continue;
            }
            let pair = norm_pair(key(ast, a), key(ast, b));
            for &(other, complement) in pairs.get(&pair).into_iter().flatten() {
                ast.replace(op, complement);
                ast.replace(other, complement);
            }
        }
        Ok(expression)
    }

    /// x + 1 = 3 becomes x = 2
    // py: optimizer/simplify.py::Simplifier.simplify_equality
    fn simplify_equality(&self, ast: &mut Ast, expression: NodeId) -> Rule {
        if !ast.is_any(expression, &COMPARISONS) {
            return Ok(expression);
        }
        let new = match self.equality(ast, expression) {
            Err(Raise::UnsupportedUnit(_) | Raise::Value(_)) => Ok(expression),
            new => new,
        };
        self.on_change(ast, expression, new)
    }

    fn equality(&self, ast: &mut Ast, expression: NodeId) -> Rule {
        if !self.moves_constants {
            return Ok(expression);
        }
        let (l, r) = operands(ast, expression)?;
        let op = ast[l].kind;
        let Some(inverse) = inverse_op(op) else {
            return Ok(expression);
        };
        type Is = fn(&Ast, NodeId) -> bool;
        let (a_predicate, b_predicate): (Is, Is) = if ast.is_number(r) {
            (is_number, is_number)
        } else if is_date_literal(ast, r) {
            (is_date_literal, is_interval)
        } else {
            return Ok(expression);
        };

        // `f + 0.2 = 0.3` is not `f = 0.1` for a float `f`
        if ast
            .iter_expressions(l)
            .any(|operand| ast.is_type(operand, &FLOAT_TYPES) && !ast.is_number(operand))
        {
            return Ok(expression);
        }

        let (mut a, mut b) = if is_inverse_date_op(op) {
            (node_arg(ast, l, "this")?, interval_of(ast, l))
        } else {
            operands(ast, l)?
        };

        if !a_predicate(ast, a) && b_predicate(ast, b) {
        } else if !a_predicate(ast, b) && b_predicate(ast, a) {
            if op == Kind::Sub {
                if ast.is_number(r) && !(ast.is_int(a) && ast.is_int(r)) && !is_exact(ast, b) {
                    return Ok(expression);
                }
                let right = make!(ast, Kind::Sub, this = a, expression = r);
                return Ok(make!(
                    ast,
                    inverse_comparison(ast[expression].kind),
                    this = b,
                    expression = right
                ));
            }
            (a, b) = (b, a);
        } else {
            return Ok(expression);
        }

        // Without a type known to be exact the column may be a float: only integers move then
        if ast.is_number(r) && !(ast.is_int(b) && ast.is_int(r)) && !is_exact(ast, a) {
            return Ok(expression);
        }

        if ast.is(b, Kind::Interval) && !is_exact_interval_move(ast, l, a, r, b, self.dialect)? {
            return Ok(expression);
        }
        let right = make!(ast, inverse, this = r, expression = b);
        Ok(make!(
            ast,
            ast[expression].kind,
            this = a,
            expression = right
        ))
    }

    // py: optimizer/simplify.py::Simplifier.simplify_literals
    fn simplify_literals(&self, ast: &mut Ast, expression: NodeId, root: bool) -> Rule {
        let new = match self.literals(ast, expression, root) {
            Err(Raise::Value(_)) => Ok(expression),
            new => new,
        };
        self.on_change(ast, expression, new)
    }

    fn literals(&self, ast: &mut Ast, expression: NodeId, root: bool) -> Rule {
        if ast.is(expression, Kind::Binary) && !ast.is(expression, Kind::Connector) {
            return self.flat_simplify(ast, expression, Self::simplify_binary, root);
        }
        if ast.is(expression, Kind::Neg)
            && let Some(this) = ast.child(expression, "this")
            && ast.is(this, Kind::Neg)
        {
            return node_arg(ast, this, "this");
        }
        // py: optimizer/simplify.py::Simplifier._is_inverse_date_op
        if is_inverse_date_op(ast[expression].kind) {
            let this = node_arg(ast, expression, "this")?;
            let interval = interval_of(ast, expression);
            let new = self.simplify_binary(ast, expression, this, interval)?;
            return Ok(new.unwrap_or(expression));
        }
        Ok(expression)
    }

    // py: optimizer/simplify.py::Simplifier._simplify_integer_cast
    fn simplify_integer_cast(&self, ast: &Ast, expr: NodeId) -> Result<NodeId, Raise> {
        ferrosql_base::helper::maybe_grow(|| {
            if !ast.is(expr, Kind::Cast) {
                return Ok(expr);
            }
            let mut this = node_arg(ast, expr, "this")?;
            if ast.is(this, Kind::Cast) {
                this = self.simplify_integer_cast(ast, this)?;
            }
            if ast.is_int(this) {
                let num = number(ast, this)?;
                let to = ast.child(expr, "to").and_then(|to| ast.this(to).as_dtype());
                let within = |low, high| (Number::Int(low)..=Number::Int(high)).contains(&num);
                let is_in = |types: &[DType]| to.is_some_and(|to| types.contains(&to));
                // Removing the (up)cast from byte-sized integers in predicates is side effect free
                if (within(-128, 127) && is_in(&SIGNED_INTEGER_TYPES))
                    || (within(0, 255) && is_in(&UNSIGNED_INTEGER_TYPES))
                {
                    return Ok(this);
                }
            }
            Ok(expr)
        })
    }

    // py: optimizer/simplify.py::Simplifier._simplify_binary
    fn simplify_binary(
        &self,
        ast: &mut Ast,
        expression: NodeId,
        mut a: NodeId,
        mut b: NodeId,
    ) -> Result<Option<NodeId>, Raise> {
        let kind = ast[expression].kind;
        let is_comparison = ast.is_any(expression, &COMPARISONS);
        if is_comparison {
            a = self.simplify_integer_cast(ast, a)?;
            b = self.simplify_integer_cast(ast, b)?;
        }

        if ast.is(expression, Kind::Is) {
            let (c, mut not) = match ast.is(b, Kind::Not) {
                true => (node_arg(ast, b, "this")?, true),
                false => (b, false),
            };
            if ast.get(expression, "negate").truthy() {
                not = !not;
            }
            if is_null(ast, c) {
                if ast.is(a, Kind::Literal) {
                    return Ok(Some(boolean_literal(ast, not)));
                }
                if is_null(ast, a) {
                    return Ok(Some(boolean_literal(ast, !not)));
                }
            }
        } else if ast.is_any(
            expression,
            &[Kind::NullSafeEQ, Kind::NullSafeNEQ, Kind::PropertyEQ],
        ) {
            return Ok(None);
        } else if (is_null(ast, a) || is_null(ast, b))
            && ast[expression]
                .parent
                .is_some_and(|parent| ast.is(parent, Kind::If))
        {
            return Ok(Some(null(ast)));
        }

        if ast.is_number(a) && ast.is_number(b) {
            let (num_a, num_b) = (number(ast, a)?, number(ast, b)?);
            let beyond = || Raise::Error(not_ported("arithmetic beyond 128 bits"));
            let same_parent = ast[a].parent == ast[b].parent;
            let result = if ast.is(expression, Kind::Add) {
                num_a.add(&num_b, false).ok_or_else(beyond)?
            } else if ast.is(expression, Kind::Mul) {
                num_a.mul(&num_b).ok_or_else(beyond)?
            } else if ast.is(expression, Kind::Sub) {
                // Sub and Div are not associative, so a and b must have the same parent
                if !same_parent {
                    return Ok(None);
                }
                num_a.add(&num_b, true).ok_or_else(beyond)?
            } else if ast.is(expression, Kind::Div) {
                // engines have differing int div behavior so intdiv is not safe
                if (num_a.is_int() && num_b.is_int())
                    || !same_parent
                    || num_b.is_zero()
                    // DuckDB divides decimals as DOUBLE, a folded literal is a DECIMAL
                    || self.dialect.data.name == "duckdb"
                {
                    return Ok(None);
                }
                num_a.div(&num_b).ok_or_else(beyond)?
            } else {
                return Ok(eval_boolean(ast, expression, &num_a, &num_b));
            };
            let folded = ast.literal_number(&result.to_string());
            // Engines read `1E-7` as a float; operands without an exponent are decimals
            let digits = |ast: &Ast, id| match ast.child(id, "this") {
                Some(literal) if ast.is(id, Kind::Neg) => literal,
                _ => id,
            };
            let exponent = |ast: &Ast, id| ast.name(digits(ast, id)).contains(['e', 'E']);
            let digits = digits(ast, folded);
            if exponent(ast, a) || exponent(ast, b) {
                // A fold must not turn floats into a decimal or an integer, which engines compute
                // with other widths. sqlglot's tests pin `1.2E1 + 15E-3` as `12.015`, and
                // fractions of a division: unlike an integer, they divide on as floats do
                let pinned = ast.name(digits).contains('.')
                    && (ast.is(expression, Kind::Div)
                        || ast.is(expression, Kind::Add) && exponent(ast, a) && exponent(ast, b));
                if !exponent(ast, folded) && !pinned {
                    return Ok(None);
                }
            } else if let Some(plain) = positional(ast.name(digits)) {
                ast.set(digits, "this", plain);
            }
            return Ok(Some(folded));
        }
        if ast.is_string(a) && ast.is_string(b) {
            let (a, b) = (ast.name(a).to_owned(), ast.name(b).to_owned());
            return Ok(eval_boolean(ast, expression, &a, &b));
        }
        if ast.is(b, Kind::Interval) || (ast.is(a, Kind::Interval) && kind == Kind::Add) {
            if ast.is(a, Kind::Interval) {
                (a, b) = (b, a);
            }
            return self.interval_arithmetic(ast, expression, a, b);
        }
        if is_comparison && let Some((a, b)) = comparable_datetimes(ast, a, b, self.dialect) {
            return Ok(eval_boolean(ast, expression, &a, &b));
        }
        Ok(None)
    }

    /// The date and interval branch of `_simplify_binary`.
    fn interval_arithmetic(
        &self,
        ast: &mut Ast,
        expression: NodeId,
        a: NodeId,
        b: NodeId,
    ) -> Result<Option<NodeId>, Raise> {
        let Some(date) = extract_date(ast, a) else {
            return Ok(None);
        };
        let Some(delta) = extract_interval(ast, b) else {
            return Ok(None);
        };
        let result = if ast.is_any(expression, &[Kind::Add, Kind::DateAdd, Kind::DatetimeAdd]) {
            add(date, delta)?
        } else if ast.is_any(expression, &[Kind::Sub, Kind::DateSub, Kind::DatetimeSub]) {
            add(date, delta.negated())?
        } else {
            return Ok(None);
        };

        // DATE arithmetic can return a timestamp even when the result falls at midnight
        if !date.is_datetime() {
            if !is_date_unit(ast, ast.child(b, "unit"))
                && !ast.is_any(expression, self.dialect.fold_subday_date_intervals)
            {
                return Ok(None);
            }
            self.with_annotator(ast, |annotator| {
                annotator.annotate_expression(expression, None)
            })?;
            // An exact multiple of a day produces a date, and a remainder a datetime, which
            // Presto rejects for DATE +/- INTERVAL
            if ast.is_type(expression, &[DType::DATE]) && result.is_datetime() {
                return Ok(None);
            }
        }
        let target_type = match ast.is_type(expression, &TEMPORAL_TYPES) {
            true => ast.type_of(expression),
            false => extract_type(ast, &[a]),
        };
        // A DATETIME cast can lose the interval's fractional precision, e.g. in MySQL
        if matches!(
            ast.text(b, "unit").to_uppercase().as_str(),
            "MILLISECOND" | "MICROSECOND"
        ) && target_type.is_some_and(|to| ast.is_type(to, &[DType::DATETIME]))
        {
            return Ok(None);
        }
        date_literal(ast, result, target_type).map(Some)
    }

    // py: optimizer/simplify.py::Simplifier.simplify_coalesce
    fn simplify_coalesce(&self, ast: &mut Ast, expression: NodeId) -> Rule {
        let new = self.coalesce(ast, expression);
        self.on_change(ast, expression, new)
    }

    fn coalesce(&self, ast: &mut Ast, expression: NodeId) -> Rule {
        if ast.is(expression, Kind::Coalesce)
            && let Some(this) = ast.child(expression, "this")
            && (ast.expressions(expression).is_empty() || is_nonnull_constant(ast, this))
            // COALESCE is also used as a Spark partitioning hint
            && !ast[expression]
                .parent
                .is_some_and(|parent| ast.is(parent, Kind::Hint))
        {
            return Ok(this);
        }
        if self.dialect.coalesce_comparison_non_standard || !ast.is_any(expression, &COMPARISONS) {
            return Ok(expression);
        }
        let (left, right) = operands(ast, expression)?;
        let (coalesce, other) = if ast.is(left, Kind::Coalesce) {
            (left, right)
        } else if ast.is(right, Kind::Coalesce) {
            (right, left)
        } else {
            return Ok(expression);
        };
        // This only does anything if both are constants
        if !is_constant(ast, other) {
            return Ok(expression);
        }
        // Find the first non-NULL constant arg
        let args = nodes(ast, coalesce, "expressions");
        let Some(index) = args.iter().position(|arg| is_nonnull_constant(ast, *arg)) else {
            return Ok(expression);
        };
        let arg = args[index];
        let kept = args[..index].iter().map(|id| Value::Node(*id)).collect();
        ast.set(coalesce, "expressions", Value::List(kept));
        let this = match index {
            0 => node_arg(ast, coalesce, "this")?,
            _ => coalesce,
        };

        // The constant takes the COALESCE's side of the comparison
        let substituted = ast.copy(expression);
        let side = if coalesce == left {
            "this"
        } else {
            "expression"
        };
        let constant = ast.copy(arg);
        ast.set(substituted, side, constant);

        let nothing = null(ast);
        let is_null = ast.is_(this, &Convert::Node(nothing));
        let is_not_null = ast.not_(is_null, false);
        let original = ast.copy(expression);
        let kept = ast.and_(&[is_not_null, original], false, true)?;
        let nothing = null(ast);
        let is_null = ast.is_(this, &Convert::Node(nothing));
        let replaced = ast.and_(&[is_null, substituted], false, true)?;
        let new = ast.or_(&[kept, replaced], false, true)?;
        Ok(ast.paren(new, false))
    }

    /// Reduces all groups that contain string literals by concatenating them.
    // py: optimizer/simplify.py::Simplifier.simplify_concat
    fn simplify_concat(&self, ast: &mut Ast, expression: NodeId) -> Rule {
        if !ast.is_any(expression, &[Kind::Concat, Kind::DPipe]) {
            return Ok(expression);
        }
        let new = self.concat(ast, expression);
        self.on_change(ast, expression, new)
    }

    fn concat(&self, ast: &mut Ast, expression: NodeId) -> Rule {
        if ast.is(expression, Kind::DPipe) && is_rebuilt_chain(ast, expression) {
            return Ok(expression);
        }
        let is_ws = ast.is(expression, Kind::ConcatWs);
        let mut expressions = nodes(ast, expression, "expressions");
        // We can't reduce a CONCAT_WS call if we don't statically know the separator
        let mut separator = None;
        if is_ws {
            match expressions.first() {
                Some(&first) if ast.is_string(first) => {
                    separator = Some(first);
                    expressions.remove(0);
                }
                _ => return Ok(expression),
            }
        }
        let sep = separator.map_or(String::new(), |sep| ast.name(sep).to_owned());
        if expressions.is_empty() {
            expressions = ast.flatten(expression, false).collect();
        }

        let mut new_args = Vec::new();
        let strings: Vec<_> = expressions.iter().map(|id| ast.is_string(*id)).collect();
        let mut start = 0;
        for run in strings.chunk_by(|a, b| a == b) {
            let group = &expressions[start..start + run.len()];
            start += run.len();
            match group.first() {
                Some(&first) if ast.is_string(first) => {
                    let names: Vec<_> = group.iter().map(|id| ast.name(*id)).collect();
                    let joined = names.join(&sep);
                    new_args.push(ast.literal_string(&joined));
                }
                _ => new_args.extend_from_slice(group),
            }
        }
        if let [only] = new_args[..]
            && ast.is_string(only)
        {
            return Ok(only);
        }

        let safe = ast.get(expression, "safe").clone();
        let coalesce = ast.get(expression, "coalesce").clone();
        if let Some(separator) = separator {
            new_args.insert(0, separator);
        } else if ast.is(expression, Kind::DPipe) {
            let mut rest = new_args.into_iter();
            let Some(mut new) = rest.next() else {
                return Ok(expression);
            };
            for next in rest {
                new = make!(ast, Kind::DPipe, this = new, expression = next);
                if !safe.is_none() {
                    ast.set(new, "safe", safe.clone());
                }
            }
            return Ok(new);
        }
        let kind = if is_ws { Kind::ConcatWs } else { Kind::Concat };
        let items = new_args.into_iter().map(Value::Node).collect();
        let new = make!(ast, kind, expressions = Value::List(items));
        for (key, value) in [("safe", safe), ("coalesce", coalesce)] {
            if !value.is_none() {
                ast.set(new, key, value);
            }
        }
        Ok(new)
    }

    /// Simplifies IF and CASE if their condition is statically known.
    // py: optimizer/simplify.py::Simplifier.simplify_conditionals
    fn simplify_conditionals(&self, ast: &mut Ast, expression: NodeId) -> Rule {
        let new = self.conditionals(ast, expression);
        self.on_change(ast, expression, new)
    }

    fn conditionals(&self, ast: &mut Ast, expression: NodeId) -> Rule {
        // Reducing a conditional of unknown type may change its type
        let Some(dtype) = ast.type_of(expression) else {
            return Ok(expression);
        };
        let (ifs, default) = if ast.is(expression, Kind::Case) {
            let ifs = nodes(ast, expression, "ifs");
            if let Some(this) = ast.child(expression, "this") {
                if ast.find(this, &NONDETERMINISTIC, true).is_some()
                    || ast.find(this, &[Kind::Query], true).is_some()
                {
                    return Ok(expression);
                }
                ast.pop(this);
                for case in ifs {
                    let value = node_arg(ast, case, "this")?;
                    let condition = ast.binop(this, Kind::EQ, &Convert::Node(value), false);
                    ast.set(case, "this", condition);
                }
                return Ok(expression);
            }
            (ifs, ast.child(expression, "default"))
        } else if ast.is(expression, Kind::If)
            && !ast[expression]
                .parent
                .is_some_and(|parent| ast.is(parent, Kind::Case))
        {
            (vec![expression], ast.child(expression, "false"))
        } else {
            return Ok(expression);
        };

        let mut remaining = Vec::new();
        let mut kept = default;
        for &case in &ifs {
            let condition = node_arg(ast, case, "this")?;
            if always_true(ast, condition)? {
                kept = Some(node_arg(ast, case, "true")?);
                break;
            }
            if !always_false(ast, condition)? {
                remaining.push(case);
            }
        }
        let Some(kept) = kept.filter(|_| remaining.len() != ifs.len()) else {
            return Ok(expression);
        };
        if !ast.expressions(dtype).is_empty() || ast.is_type(dtype, &[DType::UNKNOWN, DType::NULL])
        {
            return Ok(expression);
        }
        // Check the existing annotations on every surviving result
        let mut results = vec![kept];
        for &case in &remaining {
            results.push(node_arg(ast, case, "true")?);
        }
        for result in results {
            let Some(result_type) = ast.type_of(result) else {
                return Ok(expression);
            };
            if !ast.data_type_is_type(dtype, &[result_type.into()], true)? {
                return Ok(expression);
            }
        }
        if remaining.is_empty() {
            return Ok(ast.paren(kept, false));
        }
        let remaining = remaining.into_iter().map(Value::Node).collect();
        ast.set(expression, "ifs", Value::List(remaining));
        ast.set(expression, "default", kept);
        Ok(expression)
    }

    /// Reduces a prefix check of two known strings.
    // py: optimizer/simplify.py::Simplifier.simplify_startswith
    pub fn simplify_startswith(
        &self,
        ast: &mut Ast,
        expression: NodeId,
    ) -> Result<NodeId, SqlglotError> {
        if !ast.is(expression, Kind::StartsWith) {
            return Ok(expression);
        }
        let (this, prefix) = operands(ast, expression)?;
        if !(ast.is_string(this) && ast.is_string(prefix)) {
            return Ok(expression);
        }
        let starts = ast.name(expression).starts_with(ast.name(prefix));
        let new = boolean_literal(ast, starts);
        Ok(self.on_change(ast, expression, Ok(new))?)
    }

    // py: optimizer/simplify.py::Simplifier._is_datetrunc_predicate
    fn is_datetrunc_predicate(&self, ast: &Ast, left: NodeId, right: NodeId) -> bool {
        ast.is_any(left, &DATETRUNCS)
            && !ast.get(left, "zone").truthy()
            && is_date_literal(ast, right)
    }

    /// Simplifies expressions like `DATE_TRUNC('year', x) >= CAST('2021-01-01' AS DATE)`.
    // py: optimizer/simplify.py::Simplifier.simplify_datetrunc
    fn simplify_datetrunc(&self, ast: &mut Ast, expression: NodeId) -> Rule {
        let new = match self.datetrunc(ast, expression) {
            Err(Raise::UnsupportedUnit(_)) => Ok(expression),
            new => new,
        };
        self.on_change(ast, expression, new)
    }

    fn datetrunc(&self, ast: &mut Ast, expression: NodeId) -> Rule {
        let comparison = ast[expression].kind;
        let dialect = self.dialect;

        if ast.is_any(expression, &DATETRUNCS) {
            let this = node_arg(ast, expression, "this")?;
            let trunc_type = match ast.is_type(expression, &TEMPORAL_TYPES) {
                true => ast.type_of(expression),
                false => extract_type(ast, &[this]),
            };
            let unit = ast.child(expression, "unit");
            if let Some(date) = extract_date(ast, this)
                && unit.is_some()
                && !ast.get(expression, "zone").truthy()
            {
                let unit = trunc_unit(ast, unit, dialect)?;
                let floor = datetime_floor(date, &unit, dialect)?;
                return date_literal(ast, floor, trunc_type);
            }
        } else if !matches!(
            comparison,
            Kind::In | Kind::LT | Kind::GT | Kind::LTE | Kind::GTE | Kind::EQ | Kind::NEQ
        ) {
            return Ok(expression);
        }

        if ast.is(expression, Kind::Binary) {
            let (l, r) = operands(ast, expression)?;
            if !self.is_datetrunc_predicate(ast, l, r) {
                return Ok(expression);
            }
            let trunc_arg = node_arg(ast, l, "this")?;
            let unit = trunc_unit(ast, ast.child(l, "unit"), dialect)?;
            let Some(date) = extract_date(ast, r) else {
                return Ok(expression);
            };
            let target_type = extract_type(ast, &[r]);
            let simplified = datetrunc_comparison(
                ast,
                comparison,
                trunc_arg,
                date,
                &unit,
                dialect,
                target_type,
            )?;
            return Ok(match simplified {
                Some(simplified) => {
                    let parent = ast[expression].parent;
                    parenthesize_nested_connector(ast, simplified, parent)
                }
                None => expression,
            });
        }

        if ast.is(expression, Kind::In) {
            let l = node_arg(ast, expression, "this")?;
            let rs = nodes(ast, expression, "expressions");
            if !rs.is_empty() && rs.iter().all(|r| self.is_datetrunc_predicate(ast, l, *r)) {
                let unit = trunc_unit(ast, ast.child(l, "unit"), dialect)?;
                let mut ranges = Vec::new();
                for &r in &rs {
                    let Some(date) = extract_date(ast, r) else {
                        return Ok(expression);
                    };
                    ranges.extend(datetrunc_range(date, &unit, dialect)?);
                }
                if ranges.is_empty() {
                    return Ok(expression);
                }
                // A date cannot be ordered against a datetime, nor a naive value against an aware one
                let form = |value: &Temporal| (value.is_datetime(), value.is_aware());
                if ranges
                    .windows(2)
                    .any(|pair| form(&pair[0].0) != form(&pair[1].0))
                {
                    return Err(Raise::Error(SqlglotError::Value(
                        "can't compare the dates of these ranges".to_owned(),
                    )));
                }
                let ranges = merge_ranges(&ranges);
                let target_type = extract_type(ast, &rs);
                let mut equalities = Vec::new();
                for range in ranges {
                    equalities.push(datetrunc_eq_expression(ast, l, range, target_type)?);
                }
                let simplified = ast.or_(&equalities, false, true)?;
                let parent = ast[expression].parent;
                return Ok(parenthesize_nested_connector(ast, simplified, parent));
            }
        }
        Ok(expression)
    }

    // py: optimizer/simplify.py::Simplifier.sort_comparison
    fn sort_comparison(&self, ast: &mut Ast, expression: NodeId) -> Rule {
        if complement_comparison(ast[expression].kind).is_none() {
            return Ok(expression);
        }
        let (l, r) = operands(ast, expression)?;
        let l_column = ast.is(l, Kind::Column);
        let r_column = ast.is(r, Kind::Column);
        let l_const = is_constant(ast, l);
        let r_const = is_constant(ast, r);

        if (l_column && !r_column) || (r_const && !l_const) || ast.is(r, Kind::SubqueryPredicate) {
            return Ok(expression);
        }
        if (r_column && !l_column)
            || (l_const && !r_const)
            || match (plain_column_parts(ast, l), plain_column_parts(ast, r)) {
                (Some(lp), Some(rp)) => cmp_dotted_bytes(&lp, &rp).is_gt(),
                _ => generate(ast, l, false)? > generate(ast, r, false)?,
            }
        {
            let new = make!(
                ast,
                inverse_comparison(ast[expression].kind),
                this = r,
                expression = l
            );
            return self.on_change(ast, expression, Ok(new));
        }
        Ok(expression)
    }

    // py: optimizer/simplify.py::Simplifier._flat_simplify
    fn flat_simplify(
        &self,
        ast: &mut Ast,
        expression: NodeId,
        simplifier: Combine<'a>,
        root: bool,
    ) -> Rule {
        let is_add_or_sub = ast.is_any(expression, &[Kind::Add, Kind::Sub]);
        // A side may be missing under `error_level` IGNORE: ask for both only next to an interval
        let interval = |key| {
            ast.child(expression, key)
                .is_some_and(|side| ast.is(side, Kind::Interval))
        };
        if is_add_or_sub && (interval("this") || interval("expression")) {
            let (left, right) = operands(ast, expression)?;
            // Fold calendar offsets against their original operand, in tree order
            let new = simplifier(self, ast, expression, left, right)?;
            return Ok(new.unwrap_or(expression));
        }

        if root || !ast.same_parent(expression) {
            let kind = ast[expression].kind;
            if let (Some(a), Some(b)) = (
                ast.child(expression, "this"),
                ast.child(expression, "expression"),
            ) && !ast.is(a, kind)
                && !ast.is(b, kind)
                && !ast.is(a, Kind::Paren)
                && !ast.is(b, Kind::Paren)
            {
                if ast.is(expression, Kind::Connector)
                    && !ast.is_any(a, &CONNECTOR_COMBINABLE)
                    && !ast.is_any(b, &CONNECTOR_COMBINABLE)
                {
                    return Ok(expression);
                }
                let result = simplifier(self, ast, expression, a, b)?;
                return Ok(match result {
                    Some(result) if result != expression => result,
                    _ => expression,
                });
            }
            let mut operands = Vec::new();
            let mut queue: VecDeque<_> = ast.flatten(expression, false).collect();
            let size = queue.len();

            // Regrouping the constants of a float chain rounds differently
            if ast.is_any(expression, &[Kind::Add, Kind::Mul]) {
                let (numbers, others): (Vec<NodeId>, Vec<NodeId>) =
                    queue.iter().partition(|op| ast.is_number(**op));
                let integers = numbers.iter().all(|op| ast.is_int(*op));
                if others
                    .iter()
                    .any(|op| is_float(ast, *op) || (!integers && !is_exact(ast, *op)))
                {
                    return Ok(expression);
                }
            }

            if size > 2
                && is_add_or_sub
                && queue
                    .iter()
                    .any(|op| ast.is(*op, Kind::Interval) || ast.is_type(*op, &[DType::INTERVAL]))
            {
                return Ok(expression);
            }
            // The pairwise scan is O(n^2), and most connectors have nothing to combine
            if ast.is(expression, Kind::Connector) && !may_combine(ast, &queue) {
                return Ok(expression);
            }

            while let Some(a) = queue.pop_front() {
                let mut combined = None;
                for &b in &queue {
                    let result = simplifier(self, ast, expression, a, b)?;
                    if let Some(result) = result.filter(|result| *result != expression) {
                        combined = Some((b, result));
                        break;
                    }
                }
                match combined {
                    Some((b, result)) => {
                        if let Some(at) = queue.iter().position(|item| ast.eq(*item, b)) {
                            queue.remove(at);
                        }
                        queue.push_front(result);
                    }
                    None => operands.push(a),
                }
            }

            if operands.len() < size {
                let kind = ast[expression].kind;
                let mut rest = operands.into_iter();
                let Some(mut new) = rest.next() else {
                    return Ok(expression);
                };
                for b in rest {
                    new = make!(ast, kind, this = new, expression = b);
                }
                return Ok(new);
            }
        }
        Ok(expression)
    }
}

/// Whether two of a connector's `operands` can combine: one is a constant, or two comparisons
/// share a side.
fn may_combine(ast: &Ast, operands: &VecDeque<NodeId>) -> bool {
    let mut sides = FastSet::default();
    operands.iter().any(|&operand| {
        ast.is_any(operand, &[Kind::Boolean, Kind::Literal, Kind::Null])
            || ast.is_any(operand, &COMPARISONS)
                && ["this", "expression"]
                    .iter()
                    .filter_map(|key| ast.child(operand, key))
                    .filter(|&side| !is_constant(ast, side))
                    .any(|side| !sides.insert(ast.hash(side)))
    })
}

/// Whether rebuilding this `||` chain would give it back. Skipping that matters: every link of the
/// chain is simplified in turn, and a rebuild each time copies the chain below it.
fn is_rebuilt_chain(ast: &Ast, root: NodeId) -> bool {
    // As a node made here: the rebuild drops everything else
    let is_new = |id: NodeId, keys: &[&str]| {
        let node = &ast[id];
        node.comments.is_empty()
            && !node.empty_comments
            && node.dtype.is_none()
            && node.meta.iter().next().is_none()
            && !node.empty_meta
            && node.subclass.is_none()
            && node
                .args
                .iter()
                .map(|(key, _)| key)
                .eq(keys.iter().copied())
    };
    let safe = ast.get(root, "safe");
    let keys: &[&str] = match safe.is_none() {
        true => &["this", "expression"],
        false => &["this", "expression", "safe"],
    };
    let mut node = root;
    let mut string_after = false;
    loop {
        if !is_new(node, keys) || ast.get(node, "safe") != safe {
            return false;
        }
        let (Some(this), Some(right)) = (ast.child(node, "this"), ast.child(node, "expression"))
        else {
            return false;
        };
        let link = ast.is(this, Kind::DPipe);
        let leaves = [Some(right), (!link).then_some(this)];
        for leaf in leaves.into_iter().flatten() {
            let string = ast.is_string(leaf);
            // adjacent strings merge, parentheses and nested chains are flattened away
            if ast.is_any(leaf, &[Kind::Paren, Kind::DPipe])
                || (string && (string_after || !is_new(leaf, &["this", "is_string"])))
            {
                return false;
            }
            string_after = string;
        }
        if !link {
            return true;
        }
        node = this;
    }
}

/// The values `_simplify_comparison` compares; the two sides are always of one kind.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Operand {
    Number(Number),
    Text(String),
    Temporal(Temporal),
}

/// The key a node is compared and hashed by.
type Key = (u16, u64);

fn key(ast: &Ast, id: NodeId) -> Key {
    (ast[id].kind as u16, ast.hash(id))
}

fn is_sorted_subset(sub: &[Key], sup: &[Key]) -> bool {
    if sub.len() >= sup.len() {
        return false;
    }
    let mut j = 0;
    for &k in sub {
        while j < sup.len() && sup[j] < k {
            j += 1;
        }
        if j == sup.len() || sup[j] != k {
            return false;
        }
        j += 1;
    }
    true
}

fn set_final(ast: &mut Ast, id: NodeId) {
    ast[id].meta.insert(Cow::Borrowed(FINAL), Value::Bool(true));
}

// py: expressions/core.py::IntervalOp.interval
fn interval_of(ast: &mut Ast, id: NodeId) -> NodeId {
    let mut args = Vec::new();
    if let Some(expression) = ast.child(id, "expression") {
        args.push(("this", Value::Node(ast.copy(expression))));
    }
    if let Some(unit) = ast.child(id, "unit") {
        args.push(("unit", Value::Node(ast.copy(unit))));
    }
    ast.create(Kind::Interval, args)
}

/// What is left to write in [`generate`].
enum Item<'a> {
    Value(&'a Value),
    Node(NodeId),
    Text(Cow<'a, str>),
    /// A string between `mark`s, which are doubled inside it.
    Quoted(char, &'a str),
    Key(&'a str),
}

// py: optimizer/simplify.py::gen
// py: optimizer/simplify.py::Gen.gen
/// A minimal generator for sortable and unique strings.
pub fn generate(ast: &Ast, expression: NodeId, comments: bool) -> Result<String, SqlglotError> {
    // Sized for a typical operand: growing from empty shows in profiles
    let mut stack = Vec::with_capacity(16);
    let mut sql = String::with_capacity(64);
    generate_into(ast, expression, comments, &mut stack, &mut sql)?;
    Ok(sql)
}

fn generate_into<'a>(
    ast: &'a Ast,
    expression: NodeId,
    comments: bool,
    stack: &mut Vec<Item<'a>>,
    sql: &mut String,
) -> Result<(), SqlglotError> {
    stack.clear();
    stack.push(Item::Node(expression));
    while let Some(item) = stack.pop() {
        match item {
            Item::Text(text) => sql.push_str(&text),
            Item::Quoted(mark, value) => {
                sql.push(mark);
                for (index, part) in value.split(mark).enumerate() {
                    if index > 0 {
                        sql.push(mark);
                        sql.push(mark);
                    }
                    sql.push_str(part);
                }
                sql.push(mark);
            }
            Item::Key(key) => {
                sql.push(':');
                sql.push_str(key);
            }
            Item::Node(node) => {
                let found = &ast[node].comments;
                if comments && !found.is_empty() {
                    stack.push(Item::Text(format!(" /*{}*/", found.join(",")).into()));
                }
                gen_node(ast, node, stack)?;
            }
            Item::Value(value) => match value {
                Value::None => {}
                Value::Node(node) => stack.push(Item::Node(*node)),
                // A host object in args, written as its text.
                Value::Host(host) => sql.push_str(&host.text),
                Value::List(values) | Value::Tuple(values) => {
                    push_list(
                        stack,
                        values.iter().filter(|v| !v.is_none()).map(Item::Value),
                    );
                    // The last separator is dropped.
                    if !values.is_empty() {
                        stack.pop();
                    }
                }
                Value::Str(text) => sql.push_str(text),
                Value::BigInt(text) => sql.push_str(text),
                Value::Int(value) => {
                    let _ = write!(sql, "{value}");
                }
                Value::Bool(value) => sql.push_str(if *value { "True" } else { "False" }),
                Value::DType(value) => {
                    sql.push_str("DType.");
                    sql.push_str(value.name());
                }
            },
        }
    }
    Ok(())
}

fn plain_column_parts(ast: &Ast, node: NodeId) -> Option<[Option<&[u8]>; 4]> {
    if ast[node].kind != Kind::Column {
        return None;
    }
    let mut parts = [None; 4];
    for (slot, key) in parts.iter_mut().zip(["catalog", "db", "table", "this"]) {
        let Some(part) = ast.child(node, key) else {
            continue;
        };
        if ast[part].kind != Kind::Identifier || ast.get(part, "quoted").truthy() {
            return None;
        }
        *slot = Some(ast.this(part).as_str()?.as_bytes());
    }
    Some(parts)
}

fn cmp_dotted_bytes(left: &[Option<&[u8]>; 4], right: &[Option<&[u8]>; 4]) -> std::cmp::Ordering {
    fn bytes<'a>(parts: &'a [Option<&'a [u8]>; 4]) -> impl Iterator<Item = u8> + 'a {
        parts
            .iter()
            .filter_map(|p| *p)
            .enumerate()
            .flat_map(|(i, part)| {
                (i > 0)
                    .then_some(b'.')
                    .into_iter()
                    .chain(part.iter().copied())
            })
    }
    bytes(left).cmp(bytes(right))
}

/// Pushes the items so that they are written in order, each followed by a separator below it.
fn push_list<'a>(stack: &mut Vec<Item<'a>>, items: impl DoubleEndedIterator<Item = Item<'a>>) {
    for item in items.rev() {
        stack.push(item);
        stack.push(Item::Text(",".into()));
    }
}

fn text<'a>(text: impl Into<Cow<'a, str>>) -> Item<'a> {
    Item::Text(text.into())
}

fn arg<'a>(ast: &'a Ast, id: NodeId, key: &str) -> Item<'a> {
    Item::Value(ast.get(id, key))
}

/// Pushes `:key,value` pairs of the args from `arg_index` on.
// py: optimizer/simplify.py::Gen._args
fn gen_args<'a>(ast: &'a Ast, node: NodeId, arg_index: usize, stack: &mut Vec<Item<'a>>) -> bool {
    let mut any = false;
    // Pushed back to front, so there is no list to reverse
    for (key, _) in ast.signature(node).arg_types.iter().skip(arg_index).rev() {
        // Plain strings are repr()'d so their content can't mimic structural text
        let value = match ast.get(node, key) {
            Value::None => continue,
            Value::Str(value) => text(str_repr(value)),
            Value::DType(dtype) => text(format!(
                "<DType.{}: {}>",
                dtype.name(),
                str_repr(dtype.value())
            )),
            value => Item::Value(value),
        };
        if any {
            stack.push(text(","));
        }
        any = true;
        stack.extend([value, text(","), Item::Key(key)]);
    }
    any
}

/// `"."` between the parts, for `Column` and `Table`.
fn gen_parts(ast: &Ast, node: NodeId, stack: &mut Vec<Item<'_>>) -> Result<(), SqlglotError> {
    for part in ast.parts(node)?.into_iter().rev() {
        stack.push(Item::Node(part));
        stack.push(text("."));
    }
    stack.pop();
    Ok(())
}

/// Pushes what `Gen` writes for one node, in reverse.
// py: optimizer/simplify.py::Gen
fn gen_node<'a>(ast: &'a Ast, node: NodeId, stack: &mut Vec<Item<'a>>) -> Result<(), SqlglotError> {
    let kind = ast[node].kind;
    let binary = |op: &'static str| {
        [
            arg(ast, node, "expression"),
            text(op),
            arg(ast, node, "this"),
        ]
    };
    let negate = ast.get(node, "negate").truthy();
    let operator = match kind {
        Kind::Add => Some(" + "),
        Kind::And => Some(" AND "),
        Kind::Div => Some(" / "),
        Kind::Dot => Some("."),
        Kind::EQ => Some(" = "),
        Kind::GT => Some(" > "),
        Kind::GTE => Some(" >= "),
        Kind::ILike if negate => Some(" NOT ILIKE "),
        Kind::ILike => Some(" ILIKE "),
        Kind::IntDiv => Some(" DIV "),
        Kind::Is if negate => Some(" IS NOT "),
        Kind::Is => Some(" IS "),
        Kind::Like if negate => Some(" NOT Like "),
        Kind::Like => Some(" Like "),
        Kind::LT => Some(" < "),
        Kind::LTE => Some(" <= "),
        Kind::Mod => Some(" % "),
        Kind::Mul => Some(" * "),
        Kind::NEQ => Some(" <> "),
        Kind::Or => Some(" OR "),
        Kind::Sub => Some(" - "),
        _ => None,
    };
    if let Some(operator) = operator {
        stack.extend(binary(operator));
        return Ok(());
    }
    let this = ast.this(node);
    match kind {
        Kind::Alias => stack.extend([arg(ast, node, "alias"), text(" AS "), Item::Value(this)]),
        Kind::Anonymous => {
            let name = match this {
                Value::Str(name) => text(name.to_uppercase()),
                Value::Node(id) if ast.is(*id, Kind::Identifier) => {
                    let name = ast.this(*id).as_str().unwrap_or("");
                    match ast.get(*id, "quoted").truthy() {
                        true => Item::Quoted('"', name),
                        false => text(name.to_uppercase()),
                    }
                }
                _ => {
                    let class = match this {
                        Value::None => "NoneType",
                        Value::Bool(_) => "bool",
                        Value::Int(_) | Value::BigInt(_) => "int",
                        Value::List(_) => "list",
                        Value::DType(_) => "DType",
                        Value::Node(id) => ast[*id].kind.info().name,
                        _ => "object",
                    };
                    return Err(SqlglotError::Value(format!(
                        "Anonymous.this expects a str or an Identifier, got '{class}'."
                    )));
                }
            };
            stack.extend([text(")"), arg(ast, node, "expressions"), text("("), name]);
        }
        Kind::Between => {
            let between = match ast.get(node, "symmetric").truthy() {
                true => " BETWEEN SYMMETRIC ",
                false => " BETWEEN ",
            };
            stack.extend([
                arg(ast, node, "high"),
                text(" AND "),
                arg(ast, node, "low"),
                text(between),
                Item::Value(this),
            ]);
        }
        Kind::Boolean => stack.push(text(if this.truthy() { "TRUE" } else { "FALSE" })),
        Kind::Bracket => {
            gen_args(ast, node, 2, stack);
            stack.extend([
                text("]"),
                arg(ast, node, "expressions"),
                text("["),
                Item::Value(this),
            ]);
        }
        Kind::Column => gen_parts(ast, node, stack)?,
        Kind::DataType => {
            gen_args(ast, node, 1, stack);
            let name = this.as_dtype().map_or("", DType::name);
            stack.extend([text(" "), text(name)]);
        }
        Kind::From => stack.extend([Item::Value(this), text("FROM ")]),
        Kind::Identifier => {
            let name = this.as_str().unwrap_or("");
            stack.push(match ast.get(node, "quoted").truthy() {
                true => Item::Quoted('"', name),
                false => text(name),
            });
        }
        Kind::In => {
            stack.push(text(")"));
            gen_args(ast, node, 1, stack);
            stack.extend([text("("), text(" IN "), Item::Value(this)]);
        }
        Kind::Literal => {
            let value = this.as_str().unwrap_or("");
            stack.push(match ast.is_string(node) {
                true => Item::Quoted('\'', value),
                false => Item::Value(this),
            });
        }
        Kind::Pos => stack.extend([Item::Value(this), text("+")]),
        Kind::Neg => stack.extend([Item::Value(this), text("-")]),
        Kind::Not => stack.extend([Item::Value(this), text("NOT ")]),
        Kind::Null => stack.push(text("NULL")),
        Kind::Paren => stack.extend([text(")"), Item::Value(this), text("(")]),
        Kind::Subquery => {
            gen_args(ast, node, 2, stack);
            if ast.get(node, "alias").truthy() {
                stack.push(arg(ast, node, "alias"));
            }
            stack.extend([text(")"), Item::Value(this), text("(")]);
        }
        Kind::Table => {
            gen_args(ast, node, 4, stack);
            if ast.get(node, "alias").truthy() {
                stack.push(arg(ast, node, "alias"));
            }
            gen_parts(ast, node, stack)?;
        }
        Kind::TableAlias => {
            if ast.get(node, "columns").truthy() {
                stack.extend([text(")"), arg(ast, node, "columns"), text("(")]);
            }
            stack.extend([Item::Value(this), text(" AS ")]);
        }
        Kind::Var => stack.push(Item::Value(this)),
        _ if ast.is(node, Kind::Func) => {
            let name = kind.info().sql_names.first().copied().unwrap_or("");
            stack.push(text(")"));
            let entries = ast[node].args.entries();
            push_list(
                stack,
                entries
                    .iter()
                    .filter(|(_, v)| !v.is_none())
                    .map(|(_, v)| Item::Value(v)),
            );
            if !entries.is_empty() {
                stack.pop();
            }
            stack.extend([text("("), text(name)]);
        }
        _ => {
            let key = kind.info().key.to_uppercase();
            let any = gen_args(ast, node, 0, stack);
            stack.push(text(if any { format!("{key} ") } else { key }));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Raise, SqlglotError};
    use crate::expressions::ExprError;

    // nothing in a tree from the parser makes a rule fail with these
    #[test]
    fn errors_of_the_helpers_stay_errors() {
        let optimize = SqlglotError::Optimize(String::new());
        assert!(matches!(Raise::from(optimize), Raise::Error(_)));
        let invalid = ExprError::Invalid(String::new());
        assert!(matches!(
            Raise::from(invalid),
            Raise::Value(_) | Raise::Error(_)
        ));
    }
}
