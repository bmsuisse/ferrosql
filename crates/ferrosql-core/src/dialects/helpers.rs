//! The module level helpers of `sqlglot/dialects/dialect.py`, for the dialect parsers and
//! generators.
//!
//! - `TRANSFORMS` functions take `(generator, node)` plus whatever Python's factory closed over.
//! - Parser builders take the arena and the argument nodes, and return the new node.
//!
//! `rename_func` is [`Entry::Rename`](super::Entry) in the generated tables and
//! `binary_from_function` is [`Ast::from_arg_list`]; neither needs a function of its own beyond
//! [`rename_func`] for calls from another method.

use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::expressions::{Convert, Name};
use crate::generator::{Expressions, Generator, GeneratorOptions, Sql};
use crate::helper::{find_new_name, is_int};
use crate::not_ported;
use crate::parser::ParserOptions;
use crate::time::{format_time, is_timezone, subsecond_precision};

type Res<T = NodeId> = Result<T, SqlglotError>;

// py: expressions/datatypes.py::DataType.TEXT_TYPES
pub const TEXT_TYPES: &[DType] = &[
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
// py: expressions/datatypes.py::DataType.UNSIGNED_INTEGER_TYPES
const SIGNED_AND_UNSIGNED_TYPES: &[DType] = &[
    DType::BIGINT,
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
];

// py: expressions/datatypes.py::DataType.NUMERIC_TYPES
pub const NUMERIC_TYPES: &[DType] = &[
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
];

pub(crate) use crate::parser::TEMPORAL_TYPES;

// py: dialects/dialect.py::WEEK_START_DAY_TO_DOW
pub const WEEK_START_DAY_TO_DOW: &[(&str, i64)] = &[
    ("MONDAY", 1),
    ("TUESDAY", 2),
    ("WEDNESDAY", 3),
    ("THURSDAY", 4),
    ("FRIDAY", 5),
    ("SATURDAY", 6),
    ("SUNDAY", 7),
];

// py: dialects/dialect.py::TRUNC_FORMAT_TO_UNIT
const TRUNC_FORMAT_TO_UNIT: &[(&str, &str)] = &[
    ("CC", "CENTURY"),
    ("SCC", "CENTURY"),
    ("SYYYY", "YEAR"),
    ("SYYY", "YEAR"),
    ("YYYY", "YEAR"),
    ("YEAR", "YEAR"),
    ("SYEAR", "YEAR"),
    ("YYY", "YEAR"),
    ("YY", "YEAR"),
    ("Y", "YEAR"),
    ("IYYY", "ISOYEAR"),
    ("IYY", "ISOYEAR"),
    ("IY", "ISOYEAR"),
    ("I", "ISOYEAR"),
    ("Q", "QUARTER"),
    ("MONTH", "MONTH"),
    ("MON", "MONTH"),
    ("MM", "MONTH"),
    ("RM", "MONTH"),
    ("DAY", "WEEK"),
    ("DY", "WEEK"),
    ("D", "WEEK"),
    ("IW", "ISOWEEK"),
    ("W", "WEEK_OF_MONTH"),
    ("WW", "WEEK_OF_YEAR"),
    ("DDD", "DAY"),
    ("DD", "DAY"),
    ("J", "DAY"),
    ("HH", "HOUR"),
    ("HH12", "HOUR"),
    ("HH24", "HOUR"),
    ("MI", "MINUTE"),
    ("SS", "SECOND"),
];

// py: dialects/dialect.py::UNIT_TO_TRUNC_FORMAT
const UNIT_TO_TRUNC_FORMAT: &[(&str, &str)] = &[
    ("CENTURY", "CC"),
    ("YEAR", "YEAR"),
    ("YY", "YEAR"),
    ("YYYY", "YEAR"),
    ("ISOYEAR", "IYYY"),
    ("QUARTER", "Q"),
    ("MONTH", "MONTH"),
    ("MM", "MONTH"),
    ("MON", "MONTH"),
    ("WEEK", "IW"),
    ("WEEK_OF_MONTH", "W"),
    ("WEEK_OF_YEAR", "WW"),
    ("ISOWEEK", "IW"),
    ("DAY", "DD"),
    ("HOUR", "HH"),
    ("MINUTE", "MI"),
];

fn lookup(table: &[(&str, &'static str)], key: &str) -> Option<&'static str> {
    table.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

// ---- small shared pieces ----

/// The nodes of a list argument.
pub(crate) fn nodes(ast: &Ast, id: NodeId, key: &str) -> Vec<NodeId> {
    let items = ast.get(id, key).items();
    items.iter().filter_map(Value::as_node).collect()
}

/// `maybe_parse(sql)` with the base dialect.
pub(crate) fn maybe_parse(ast: &mut Ast, sql: &str) -> Res {
    let base = Dialect::get_or_raise("")?;
    let (other, root) = base.parse_one(sql, ParserOptions::default())?;
    Ok(ast.copy_from(&other, root))
}

/// `self.args[key]`, where Python raises `KeyError`.
pub(crate) fn required(ast: &Ast, id: NodeId, key: &str) -> Res {
    ast.child(id, key)
        .ok_or_else(|| SqlglotError::Value(format!("'{key}'")))
}

pub(crate) fn arg(ast: &Ast, id: NodeId, key: &str) -> Value {
    ast.get(id, key).clone()
}

/// `seq_get(args, index)`.
fn nth(args: &[NodeId], index: usize) -> Value {
    args.get(index).copied().into()
}

pub(crate) fn cast(ast: &mut Ast, expression: NodeId, to: DType) -> Res {
    Ok(ast.cast(expression, &Value::DType(to), &[], true)?)
}

fn node(ast: &mut Ast, kind: Kind, this: NodeId) -> NodeId {
    ast.create(kind, [("this", this.into())])
}

fn pair(ast: &mut Ast, kind: Kind, this: NodeId, expression: NodeId) -> NodeId {
    let args = [("this", this.into()), ("expression", expression.into())];
    ast.create(kind, args)
}

fn when(ast: &mut Ast, condition: NodeId, then: NodeId, otherwise: Option<Value>) -> NodeId {
    let args = [
        ("this", condition.into()),
        ("true", then.into()),
        ("false", otherwise.unwrap_or_default()),
    ];
    ast.create(Kind::If, args)
}

fn null(ast: &mut Ast) -> NodeId {
    ast.create(Kind::Null, [])
}

fn boolean(ast: &mut Ast, value: bool) -> NodeId {
    ast.create(Kind::Boolean, [("this", value.into())])
}

fn var(ast: &mut Ast, name: &str) -> NodeId {
    ast.create(Kind::Var, [("this", name.into())])
}

fn column(ast: &mut Ast, name: &str) -> NodeId {
    let this = ast.identifier(name, None);
    node(ast, Kind::Column, this)
}

pub(crate) fn anonymous(ast: &mut Ast, name: &str, expressions: Value) -> NodeId {
    let args = [("this", name.into()), ("expressions", expressions)];
    ast.create(Kind::Anonymous, args)
}

fn array(ast: &mut Ast, items: &[NodeId]) -> NodeId {
    let items = Value::from(items.to_vec());
    ast.create(Kind::Array, [("expressions", items)])
}

/// The type `annotate_types` gives a node, for the nodes whose type needs no inference.
pub(crate) fn known_type(ast: &Ast, id: NodeId) -> Res<DType> {
    if let Some(data_type) = ast.type_of(id) {
        return ast
            .this(data_type)
            .as_dtype()
            .ok_or_else(|| not_ported("optimizer/annotate_types.py::annotate_types"));
    }
    match ast[id].kind {
        Kind::Literal if ast.is_string(id) => Ok(DType::VARCHAR),
        Kind::Literal if ast.is_int(id) => Ok(DType::INT),
        Kind::Literal => Ok(DType::DOUBLE),
        Kind::Column => Ok(DType::UNKNOWN),
        _ => Err(not_ported("optimizer/annotate_types.py::annotate_types")),
    }
}

/// `int(node.to_py())` where Python needs an integer literal.
fn int_value(ast: &Ast, id: NodeId) -> Option<i64> {
    if ast.is(id, Kind::Neg) {
        let this = ast.child(id, "this")?;
        return int_value(ast, this).map(|value| -value);
    }
    if ast.is_string(id) || !ast.is(id, Kind::Literal) {
        return None;
    }
    ast.this(id).as_str()?.parse().ok()
}

// ---- generator.py pieces the helpers call ----

/// The `unsupported_args` decorator.
// py: generator.py::unsupported_args
pub fn unsupported_args(g: &mut Generator, id: NodeId, names: &[&str]) -> Res<()> {
    for name in names {
        if g.flag(id, name) {
            let class = g.ast[id].kind.info().name;
            let message = format!(
                "Argument '{name}' is not supported for expression '{class}' when targeting {}.",
                g.dialect.data.class_name
            );
            g.unsupported(&message)?;
        }
    }
    Ok(())
}

// py: generator.py::Generator.weekstart_name
pub fn weekstart_name(g: &mut Generator, unit: NodeId) -> Res<&'static str> {
    let this = g.ast.name(unit).to_uppercase();
    let from_day = week_unit_day(&this);
    if from_day != Some(week_offset_to_dow(g.dialect.week_offset)) {
        g.unsupported(&format!(
            "WEEK({this}) is not supported; falling back to the default week start day"
        ))?;
    }
    Ok("WEEK")
}

// py: generator.py::Generator.property_name
pub fn property_name(g: &mut Generator, id: NodeId, string_key: bool) -> Sql {
    let this = g.ast.child(id, "this");
    if this.is_some_and(|this| g.ast.is(this, Kind::Dot)) {
        return g.sql_key(id, "this");
    }
    let name = g.ast.name(id).to_owned();
    if !string_key {
        return Ok(name);
    }
    let literal = g.ast.string(&name);
    g.sql(literal)
}

// ---- TRANSFORMS functions ----

/// `rename_func(name)(self, expression)`.
// py: dialects/dialect.py::rename_func
pub fn rename_func(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    g.rename_func_sql(name, id)
}

// py: dialects/dialect.py::mod_func_sql
pub fn mod_func_sql(g: &mut Generator, id: NodeId) -> Sql {
    g.nullif_zero_divisor(id);
    let args = [arg(&g.ast, id, "this"), arg(&g.ast, id, "expression")];
    g.func("MOD", &args)
}

// py: dialects/dialect.py::bracket_to_element_at_sql
pub fn bracket_to_element_at_sql(g: &mut Generator, id: NodeId) -> Sql {
    let index = g.bracket_offset_expressions(id, Some(1))?.first().copied();
    let args = [arg(&g.ast, id, "this"), index.into()];
    g.func("ELEMENT_AT", &args)
}

// py: dialects/dialect.py::array_slice_to_slice_sql
pub fn array_slice_to_slice_sql(g: &mut Generator, id: NodeId) -> Sql {
    let start = required(&g.ast, id, "start")?;
    let in_range = |ast: &Ast, id| {
        let value = int_value(ast, id)?;
        (0..=i64::from(i32::MAX)).contains(&value).then_some(value)
    };
    let bounds = (
        in_range(&g.ast, start),
        g.ast.child(id, "end").and_then(|end| in_range(&g.ast, end)),
    );
    let exact_length = matches!(g.ast.get(id, "is_length"), Value::Bool(false));
    if let (true, true, (Some(start), Some(end))) =
        (exact_length, g.ast.get(id, "step").is_none(), bounds)
    {
        let start = start.max(1);
        let first = g.ast.number(&start.to_string());
        let length = g.ast.number(&(end - start + 1).max(0).to_string());
        let args = [arg(&g.ast, id, "this"), first.into(), length.into()];
        return g.func("SLICE", &args);
    }
    rename_func(g, id, "SLICE")
}

// py: dialects/dialect.py::approx_count_distinct_sql
pub fn approx_count_distinct_sql(g: &mut Generator, id: NodeId) -> Sql {
    unsupported_args(g, id, &["accuracy"])?;
    let args = [arg(&g.ast, id, "this")];
    g.func("APPROX_COUNT_DISTINCT", &args)
}

/// `if_sql(name, false_value)`.
// py: dialects/dialect.py::if_sql
pub fn if_sql(g: &mut Generator, id: NodeId, name: &str, false_value: Value) -> Sql {
    let other = arg(&g.ast, id, "false");
    let other = if other.truthy() { other } else { false_value };
    let args = [arg(&g.ast, id, "this"), arg(&g.ast, id, "true"), other];
    g.func(name, &args)
}

// py: dialects/dialect.py::arrow_json_extract_sql
pub fn arrow_json_extract_sql(g: &mut Generator, id: NodeId, op: Option<&str>) -> Sql {
    let this = g.ast.child(id, "this");
    if g.flags.json_type_required_for_extraction
        && let Some(this) = this
        && g.ast.is(this, Kind::Literal)
        && g.ast.is_string(this)
    {
        // `this.replace(exp.cast(this, JSON))`
        let cast = cast(&mut g.ast, this, DType::JSON)?;
        g.ast.replace(this, cast);
    }
    // py: dialects/dialect.py::WRAPPED_JSON_PATH_EXPRESSIONS
    let wrapped = [Kind::Binary, Kind::Predicate, Kind::Not, Kind::Concat];
    if let Some(path) = g.ast.child(id, "expression")
        && g.ast.is_any(path, &wrapped)
    {
        let paren = g.ast.paren(path, false);
        g.ast.set(id, "expression", paren);
    }
    let default = match g.ast.is(id, Kind::JSONExtract) {
        true => "->",
        false => "->>",
    };
    g.binary(id, op.unwrap_or(default))
}

// py: dialects/dialect.py::inline_array_sql
pub fn inline_array_sql(g: &mut Generator, id: NodeId) -> Sql {
    let list = Expressions {
        dynamic: true,
        new_line: true,
        skip_first: true,
        skip_last: true,
        ..Expressions::key("expressions")
    };
    Ok(format!("[{}]", g.expressions(id, list)?))
}

// py: dialects/dialect.py::inline_array_unless_query
pub fn inline_array_unless_query(g: &mut Generator, id: NodeId) -> Sql {
    if let [Value::Node(item)] = *g.ast.expressions(id)
        && g.ast.is(item, Kind::Query)
        && !g.flag(id, "value_constructor")
    {
        return g.func("ARRAY", &[item.into()]);
    }
    inline_array_sql(g, id)
}

// py: dialects/dialect.py::no_ilike_sql
pub fn no_ilike_sql(g: &mut Generator, id: NodeId) -> Sql {
    let [this, pattern] = ["this", "expression"].map(|key| {
        let value = arg(&g.ast, id, key);
        g.ast.create(Kind::Lower, [("this", value)])
    });
    let like = pair(&mut g.ast, Kind::Like, this, pattern);
    let negate = arg(&g.ast, id, "negate");
    g.ast.set(like, "negate", negate);
    g.like_sql(like)
}

// py: dialects/dialect.py::no_paren_current_date_sql
pub fn no_paren_current_date_sql(g: &mut Generator, id: NodeId) -> Sql {
    let zone = g.sql_key(id, "this")?;
    Ok(match zone.is_empty() {
        true => "CURRENT_DATE".to_owned(),
        false => format!("CURRENT_DATE AT TIME ZONE {zone}"),
    })
}

// py: dialects/dialect.py::no_recursive_cte_sql
pub fn no_recursive_cte_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "recursive") {
        g.unsupported("Recursive CTEs are unsupported")?;
        g.ast.set(id, "recursive", false);
    }
    g.with_sql(id)
}

// py: dialects/dialect.py::no_tablesample_sql
pub fn no_tablesample_sql(g: &mut Generator, id: NodeId) -> Sql {
    g.unsupported("TABLESAMPLE unsupported")?;
    g.sql_key(id, "this")
}

// py: dialects/dialect.py::no_pivot_sql
pub fn no_pivot_sql(g: &mut Generator, _: NodeId) -> Sql {
    g.unsupported("PIVOT unsupported")?;
    Ok(String::new())
}

// py: dialects/dialect.py::no_trycast_sql
pub fn no_trycast_sql(g: &mut Generator, id: NodeId) -> Sql {
    g.unsupported("TRY_CAST is unsupported. CAST may not return NULL on conversion failure.")?;
    g.cast_sql(id, None)
}

// py: dialects/dialect.py::no_comment_column_constraint_sql
pub fn no_comment_column_constraint_sql(g: &mut Generator, _: NodeId) -> Sql {
    g.unsupported("CommentColumnConstraint unsupported")?;
    Ok(String::new())
}

// py: dialects/dialect.py::no_map_from_entries_sql
pub fn no_map_from_entries_sql(g: &mut Generator, _: NodeId) -> Sql {
    g.unsupported("MAP_FROM_ENTRIES unsupported")?;
    Ok(String::new())
}

/// `target.replace(exp.If(this=cond.copy(), true=target.copy(), false=exp.null()))`.
fn filtered(ast: &mut Ast, target: NodeId, condition: NodeId) {
    let condition = ast.copy(condition);
    let value = ast.copy(target);
    let null = null(ast);
    let replacement = when(ast, condition, value, Some(null.into()));
    ast.replace(target, replacement);
}

/// Rewrites `AGG(x) FILTER (WHERE cond)` into a conditional aggregation.
// py: dialects/dialect.py::no_filter_sql
pub fn no_filter_sql(g: &mut Generator, id: NodeId) -> Sql {
    let outer = required(&g.ast, id, "this")?;
    let mut agg = outer;
    if g.ast.is(agg, Kind::IgnoreNulls) {
        agg = required(&g.ast, agg, "this")?;
    }
    let mut agg_arg = match g.ast.is(agg, Kind::Anonymous) {
        true => nodes(&g.ast, agg, "expressions").first().copied(),
        false => g.ast.child(agg, "this"),
    };
    let filter = required(&g.ast, id, "expression")?;
    let condition = required(&g.ast, filter, "this")?;

    if g.ast.is(agg, Kind::WithinGroup) {
        let ordered = [Kind::Mode, Kind::PercentileCont, Kind::PercentileDisc];
        if agg_arg.is_some_and(|a| g.ast.is_any(a, &ordered)) {
            let order = required(&g.ast, agg, "expression")?;
            for item in nodes(&g.ast, order, "expressions") {
                let key = required(&g.ast, item, "this")?;
                filtered(&mut g.ast, key, condition);
            }
            return g.sql(outer);
        }
        match agg_arg.filter(|a| g.ast.is_any(*a, &[Kind::ArrayAgg, Kind::GroupConcat])) {
            Some(inner) => agg_arg = g.ast.child(inner, "this"),
            None => {
                g.unsupported("Unable to rewrite FILTER into the aggregate's arguments")?;
                return g.sql(outer);
            }
        }
    }

    let is_distinct = agg_arg.is_some_and(|a| g.ast.is(a, Kind::Distinct));
    if g.ast.is(agg, Kind::CountIf)
        && !is_distinct
        && let Some(predicate) = agg_arg
    {
        let both = g.ast.and_(&[condition, predicate], true, true)?;
        let count = node(&mut g.ast, Kind::CountIf, both);
        return g.sql(count);
    }
    if g.ast.is(agg, Kind::Count) && agg_arg.is_none_or(|a| g.ast.is_star(a)) {
        let count = node(&mut g.ast, Kind::CountIf, condition);
        return g.sql(count);
    }
    if let Some(order) = agg_arg.filter(|a| g.ast.is(*a, Kind::Order)) {
        agg_arg = g.ast.child(order, "this");
    }
    let targets = match agg_arg.filter(|a| g.ast.is(*a, Kind::Distinct)) {
        Some(distinct) => nodes(&g.ast, distinct, "expressions"),
        None => agg_arg.into_iter().collect(),
    };
    for target in targets {
        filtered(&mut g.ast, target, condition);
    }

    // Where ARRAY_AGG keeps NULLs, the filtered out rows have to be dropped explicitly
    if g.ast.is(agg, Kind::ArrayAgg) && g.dialect.array_agg_includes_nulls == Some(true) {
        g.ast.set(agg, "nulls_excluded", Value::None);
        if agg == outer {
            let ignore = node(&mut g.ast, Kind::IgnoreNulls, agg);
            return g.sql(ignore);
        }
    }
    g.sql(outer)
}

// py: dialects/dialect.py::property_sql
pub fn property_sql(g: &mut Generator, id: NodeId) -> Sql {
    let name = property_name(g, id, true)?;
    Ok(format!("{name}={}", g.sql_key(id, "value")?))
}

/// The keyword arguments of `strposition_sql`.
#[derive(Clone, Copy, Debug)]
pub struct StrPosition {
    pub func_name: &'static str,
    pub supports_position: bool,
    pub supports_occurrence: bool,
    pub use_ansi_position: bool,
}

impl Default for StrPosition {
    fn default() -> Self {
        Self {
            func_name: "STRPOS",
            supports_position: false,
            supports_occurrence: false,
            use_ansi_position: true,
        }
    }
}

// py: dialects/dialect.py::strposition_sql
pub fn strposition_sql(g: &mut Generator, id: NodeId, options: StrPosition) -> Sql {
    let StrPosition {
        func_name,
        supports_position,
        supports_occurrence,
        use_ansi_position,
    } = options;
    let mut string = required(&g.ast, id, "this")?;
    let substr = g.ast.child(id, "substr");
    let mut position = g.ast.child(id, "position");
    let occurrence = g.ast.child(id, "occurrence");
    let zero = g.ast.number("0");
    let one = g.ast.number("1");

    if supports_occurrence && occurrence.is_some() && supports_position && position.is_none() {
        position = Some(one);
    }
    let transpiled = position.filter(|_| !supports_position);
    if let Some(position) = transpiled {
        let args = [("this", string.into()), ("start", position.into())];
        string = g.ast.create(Kind::Substring, args);
    }

    let func = if func_name == "POSITION" && use_ansi_position {
        let found = g.ast.create(
            Kind::In,
            [("this", substr.into()), ("field", string.into())],
        );
        anonymous(&mut g.ast, func_name, vec![found].into())
    } else {
        let mut args: Vec<Value> = match func_name {
            "LOCATE" | "CHARINDEX" => vec![substr.into(), string.into()],
            _ => vec![string.into(), substr.into()],
        };
        if supports_position {
            args.push(position.into());
        }
        if let Some(occurrence) = occurrence {
            if supports_occurrence {
                args.push(occurrence.into());
            } else {
                g.unsupported(&format!(
                    "{func_name} does not support the occurrence parameter."
                ))?;
            }
        }
        anonymous(&mut g.ast, func_name, Value::List(args))
    };

    let Some(position) = transpiled else {
        return g.sql(func);
    };
    let sum = g
        .ast
        .binop(func, Kind::Add, &Convert::Node(position), false);
    let shifted = pair(&mut g.ast, Kind::Sub, sum, one);
    let missing = g.ast.binop(func, Kind::EQ, &Convert::Node(zero), false);
    let wrapped = when(&mut g.ast, missing, zero, Some(shifted.into()));
    g.sql(wrapped)
}

// py: dialects/dialect.py::struct_extract_sql
pub fn struct_extract_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    let key = required(&g.ast, id, "expression")?;
    let name = g.ast.name(key).to_owned();
    let name = g.ast.identifier(&name, None);
    Ok(format!("{this}.{}", g.sql(name)?))
}

/// `array_append_sql(name, swap_params)`.
// py: dialects/dialect.py::array_append_sql
pub fn array_append_sql(g: &mut Generator, id: NodeId, name: &str, swap: bool) -> Sql {
    let this = required(&g.ast, id, "this")?;
    let element = required(&g.ast, id, "expression")?;
    let ordered = |this: NodeId| match swap {
        true => [Value::from(element), this.into()],
        false => [this.into(), element.into()],
    };
    let call = g.func(name, &ordered(this))?;
    let source = g.flag(id, "null_propagation");
    if source == g.dialect.array_funcs_propagates_nulls {
        return Ok(call);
    }
    if source {
        let missing = null(&mut g.ast);
        let condition = pair(&mut g.ast, Kind::Is, this, missing);
        let then = null(&mut g.ast);
        let call = g.ast.create(Kind::Var, [("this", call.into())]);
        let wrapped = when(&mut g.ast, condition, then, Some(call.into()));
        return g.sql(wrapped);
    }
    let empty = array(&mut g.ast, &[]);
    let args = [("this", this.into()), ("expressions", vec![empty].into())];
    let safe = g.ast.create(Kind::Coalesce, args);
    g.func(name, &ordered(safe))
}

/// `generate_series_sql(func_name, exclusive_func_name)`.
// py: dialects/dialect.py::generate_series_sql
pub fn generate_series_sql(
    g: &mut Generator,
    id: NodeId,
    func_name: &str,
    exclusive_func_name: Option<&str>,
) -> Sql {
    let [start, mut end, step] = ["start", "end", "step"].map(|key| arg(&g.ast, id, key));
    let mut name = func_name;
    if g.flag(id, "is_end_exclusive") {
        if let Some(exclusive) = exclusive_func_name {
            name = exclusive;
        } else {
            let descending = step
                .as_node()
                .and_then(|step| int_value(&g.ast, step))
                .is_some_and(|step| step < 0);
            let kind = if descending { Kind::Add } else { Kind::Sub };
            let one = g.ast.number("1");
            end = g
                .ast
                .create(kind, [("this", end), ("expression", one.into())])
                .into();
        }
    }
    g.func(name, &[start, end, step])
}

/// ARRAY_CONCAT of `args`, nested in pairs where the function is binary.
fn concat_call(g: &mut Generator, name: &str, args: &[NodeId]) -> Sql {
    let values: Vec<Value> = args.iter().map(|a| Value::from(*a)).collect();
    if g.flags.array_concat_is_var_len {
        return g.func(name, &values);
    }
    if let [only] = args {
        let empty = array(&mut g.ast, &[]);
        return g.func(name, &[(*only).into(), empty.into()]);
    }
    let (head, tail) = values.split_at(values.len().saturating_sub(2));
    let mut result = g.func(name, tail)?;
    for value in head.iter().rev() {
        result = format!("{name}({}, {result})", g.sql_value(value)?);
    }
    Ok(result)
}

/// `array_concat_sql(name)`.
// py: dialects/dialect.py::array_concat_sql
pub fn array_concat_sql(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let this = required(&g.ast, id, "this")?;
    let exprs = nodes(&g.ast, id, "expressions");
    let all: Vec<_> = std::iter::once(this).chain(exprs.iter().copied()).collect();
    let source = g.flag(id, "null_propagation");
    if source == g.dialect.array_funcs_propagates_nulls
        || g.ast.is(this, Kind::Array)
        || exprs.is_empty()
    {
        return concat_call(g, name, &all);
    }
    if source {
        let mut checks = Vec::new();
        for &item in &all {
            let item = g.ast.copy(item);
            let missing = null(&mut g.ast);
            checks.push(pair(&mut g.ast, Kind::Is, item, missing));
        }
        let mut combined = checks[0];
        for &check in &checks[1..] {
            combined = pair(&mut g.ast, Kind::Or, combined, check);
        }
        let call = concat_call(g, name, &all)?;
        let call = var(&mut g.ast, &call);
        let then = null(&mut g.ast);
        let wrapped = when(&mut g.ast, combined, then, Some(call.into()));
        return g.sql(wrapped);
    }
    let mut wrapped = Vec::new();
    for &item in &all {
        let item = g.ast.copy(item);
        let empty = array(&mut g.ast, &[]);
        let args = [("this", item.into()), ("expressions", vec![empty].into())];
        wrapped.push(g.ast.create(Kind::Coalesce, args));
    }
    concat_call(g, name, &wrapped)
}

// py: dialects/dialect.py::var_map_sql
pub fn var_map_sql(g: &mut Generator, id: NodeId, map_func_name: &str) -> Sql {
    let [keys, values] = ["keys", "values"].map(|key| g.ast.child(id, key));
    let is_array = |id: Option<NodeId>| id.filter(|id| g.ast.is(*id, Kind::Array));
    let (Some(k), Some(v)) = (is_array(keys), is_array(values)) else {
        if keys.is_some() || values.is_some() {
            g.unsupported("Cannot convert array columns into map.")?;
        }
        return g.func(map_func_name, &[keys.into(), values.into()]);
    };
    let mut args = Vec::new();
    for (key, value) in
        nodes(&g.ast, k, "expressions")
            .into_iter()
            .zip(nodes(&g.ast, v, "expressions"))
    {
        args.push(Value::Str(g.sql(key)?));
        args.push(Value::Str(g.sql(value)?));
    }
    g.func(map_func_name, &args)
}

/// Transpiles MONTHS_BETWEEN to dialects without it.
// py: dialects/dialect.py::months_between_sql
pub fn months_between_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut dates = [
        required(&g.ast, id, "this")?,
        required(&g.ast, id, "expression")?,
    ];
    if g.flag(id, "uses_string_timezones") {
        for date in &mut dates {
            if g.ast.is_string(*date) || TEXT_TYPES.contains(&known_type(&g.ast, *date)?) {
                *date = cast(&mut g.ast, *date, DType::TIMESTAMPTZ)?;
            }
        }
    }
    let ast = &mut g.ast;
    let [date1, date2] = dates;
    let date1_cast = cast(ast, date1, DType::DATE)?;
    let date2_cast = cast(ast, date2, DType::DATE)?;
    let month = var(ast, "month");
    let args = [
        ("this", date1_cast.into()),
        ("expression", date2_cast.into()),
        ("unit", month.into()),
    ];
    let whole_months = ast.create(Kind::DateDiff, args);

    let day = |ast: &mut Ast, date| {
        let copy = ast.copy(date);
        node(ast, Kind::Day, copy)
    };
    let day1 = day(ast, date1_cast);
    let day2 = day(ast, date2_cast);
    let [last_day1, last_day2] = [(day1, date1_cast), (day2, date2_cast)].map(|(of, date)| {
        let of = ast.copy(of);
        let copy = ast.copy(date);
        let last = node(ast, Kind::LastDay, copy);
        let last = node(ast, Kind::Day, last);
        pair(ast, Kind::EQ, of, last)
    });
    let [same1, same2] = [day1, day2].map(|d| ast.copy(d));
    let same_day = pair(ast, Kind::EQ, same1, same2);
    let both_last = ast.and_(&[last_day1, last_day2], false, true)?;
    let whole_only = ast.or_(&[same_day, both_last], false, true)?;

    let mut seconds = [date1, date2];
    for (date, date_cast) in seconds.iter_mut().zip([date1_cast, date2_cast]) {
        let time = cast(ast, *date, DType::TIMESTAMP)?;
        let midnight = ast.copy(date_cast);
        let second = var(ast, "second");
        let args = [
            ("this", time.into()),
            ("expression", midnight.into()),
            ("unit", second.into()),
        ];
        *date = ast.create(Kind::DateDiff, args);
    }

    let [seconds1, seconds2] = seconds;
    let part = |ast: &mut Ast, a, b, divisor| {
        let difference = ast.binop(a, Kind::Sub, &Convert::Node(b), false);
        let divisor = ast.number(divisor);
        ast.binop(difference, Kind::Div, &Convert::Node(divisor), false)
    };
    let days = part(ast, day1, day2, "31.0");
    // seconds in 31 days
    let time = part(ast, seconds1, seconds2, "2678400.0");
    let fractional = pair(ast, Kind::Add, days, time);
    let zero = ast.number("0");
    let choice = when(ast, whole_only, zero, Some(fractional.into()));
    let result = ast.binop(whole_months, Kind::Add, &Convert::Node(choice), false);
    g.sql(result)
}

/// `time_format(dialect)(self, expression)`.
// py: dialects/dialect.py::time_format
pub fn time_format(g: &mut Generator, id: NodeId, dialect: &str) -> Res<Option<String>> {
    let format = generator_format_time(g, id)?;
    let default = Dialect::get_or_raise(dialect)?.time_format;
    Ok(format.filter(|format| format != default))
}

// py: generator.py::Generator.format_time
pub fn generator_format_time(g: &mut Generator, id: NodeId) -> Res<Option<String>> {
    let format = g.sql_key(id, "format")?;
    let mapping = g.dialect.inverse_time_mapping;
    let mapping = mapping
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    Ok(format_time(&format, &mapping, None))
}

/// `date_add_interval_sql(data_type, kind)`.
// py: dialects/dialect.py::date_add_interval_sql
pub fn date_add_interval_sql(g: &mut Generator, id: NodeId, data_type: &str, kind: &str) -> Sql {
    let this = g.sql_key(id, "this")?;
    let unit = unit_to_var(&mut g.ast, id, "DAY");
    let args = [
        ("this", arg(&g.ast, id, "expression")),
        ("unit", unit.into()),
    ];
    let interval = g.ast.create(Kind::Interval, args);
    Ok(format!("{data_type}_{kind}({this}, {})", g.sql(interval)?))
}

/// `timestamptrunc_sql(func, zone)`.
// py: dialects/dialect.py::timestamptrunc_sql
pub fn timestamptrunc_sql(g: &mut Generator, id: NodeId, func: &str, zone: bool) -> Sql {
    let unit = weekstart_unit_to_str(g, id, "DAY", false)?;
    let mut args = vec![unit.into(), arg(&g.ast, id, "this")];
    if zone {
        args.push(arg(&g.ast, id, "zone"));
    }
    g.func(func, &args)
}

// py: dialects/dialect.py::no_timestamp_sql
pub fn no_timestamp_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&g.ast, id, "this")?;
    let Some(zone) = g.ast.child(id, "zone") else {
        let target = match g.ast.type_of(id) {
            Some(data_type) => Value::Node(data_type),
            None => return Err(not_ported("optimizer/annotate_types.py::annotate_types")),
        };
        let cast = g.ast.cast(this, &target, &[], true)?;
        return g.sql(cast);
    };
    if is_timezone(&g.ast.name(zone).to_lowercase()) {
        let time = cast(&mut g.ast, this, DType::TIMESTAMP)?;
        let args = [("this", time.into()), ("zone", zone.into())];
        let shifted = g.ast.create(Kind::AtTimeZone, args);
        return g.sql(shifted);
    }
    g.func("TIMESTAMP", &[this.into(), zone.into()])
}

/// Whether Presto's AT TIME ZONE result is only used as a wall clock.
// py: dialects/dialect.py::is_wall_clock_at_time_zone
pub fn is_wall_clock_at_time_zone(ast: &Ast, id: NodeId) -> bool {
    if !ast.get(id, "session_zone").truthy() {
        return true;
    }
    let mut parent = ast[id].parent;
    while let Some(node) = parent.filter(|node| ast.is(*node, Kind::Paren)) {
        parent = ast[node].parent;
    }
    let zoneless = [DType::TIMESTAMP, DType::DATETIME, DType::TIMESTAMPNTZ];
    !(parent.is_some_and(|parent| ast.is(parent, Kind::Predicate))
        || ast
            .child(id, "this")
            .is_some_and(|this| ast.is_type(this, &zoneless)))
}

// py: dialects/dialect.py::session_at_time_zone_sql
pub fn session_at_time_zone_sql(g: &mut Generator, id: NodeId) -> Res<Option<String>> {
    if is_wall_clock_at_time_zone(&g.ast, id) {
        return Ok(None);
    }
    g.unsupported("AT TIME ZONE on a zoneless value or in a comparison is not supported")?;
    let args = [arg(&g.ast, id, "this"), arg(&g.ast, id, "zone")];
    g.func("AT_TIMEZONE", &args).map(Some)
}

fn at_time_zone(ast: &mut Ast, this: NodeId, zone: Value) -> NodeId {
    ast.create(Kind::AtTimeZone, [("this", this.into()), ("zone", zone)])
}

// py: dialects/dialect.py::no_time_sql
pub fn no_time_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&g.ast, id, "this")?;
    let zoned = cast(&mut g.ast, this, DType::TIMESTAMPTZ)?;
    let zone = arg(&g.ast, id, "zone");
    let shifted = at_time_zone(&mut g.ast, zoned, zone);
    let time = cast(&mut g.ast, shifted, DType::TIME)?;
    g.sql(time)
}

// py: dialects/dialect.py::no_datetime_sql
pub fn no_datetime_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&g.ast, id, "this")?;
    let expr = required(&g.ast, id, "expression")?;
    if is_timezone(&g.ast.name(expr).to_lowercase()) {
        let zoned = cast(&mut g.ast, this, DType::TIMESTAMPTZ)?;
        let shifted = at_time_zone(&mut g.ast, zoned, expr.into());
        let time = cast(&mut g.ast, shifted, DType::TIMESTAMP)?;
        return g.sql(time);
    }
    let date = cast(&mut g.ast, this, DType::DATE)?;
    let time = cast(&mut g.ast, expr, DType::TIME)?;
    let sum = pair(&mut g.ast, Kind::Add, date, time);
    let result = cast(&mut g.ast, sum, DType::TIMESTAMP)?;
    g.sql(result)
}

// py: dialects/dialect.py::left_to_substring_sql
pub fn left_to_substring_sql(g: &mut Generator, id: NodeId) -> Sql {
    let start = g.ast.number("1");
    let args = [
        ("this", arg(&g.ast, id, "this")),
        ("start", start.into()),
        ("length", arg(&g.ast, id, "expression")),
    ];
    let substring = g.ast.create(Kind::Substring, args);
    g.sql(substring)
}

// py: dialects/dialect.py::right_to_substring_sql
pub fn right_to_substring_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = arg(&g.ast, id, "this");
    let count = required(&g.ast, id, "expression")?;
    let length = g.ast.create(Kind::Length, [("this", this.clone())]);
    let less = g.ast.binop(count, Kind::Sub, &Convert::Number("1"), false);
    let offset = g.ast.paren(less, true);
    let start = g
        .ast
        .binop(length, Kind::Sub, &Convert::Node(offset), false);
    let args = [("this", this), ("start", start.into())];
    let substring = g.ast.create(Kind::Substring, args);
    g.sql(substring)
}

// py: dialects/dialect.py::timestrtotime_sql
pub fn timestrtotime_sql(g: &mut Generator, id: NodeId, include_precision: bool) -> Sql {
    let dtype = match g.flag(id, "zone") {
        true => DType::TIMESTAMPTZ,
        false => DType::TIMESTAMP,
    };
    let data_type = g.ast.data_type(dtype);
    let this = required(&g.ast, id, "this")?;
    if include_precision && g.ast.is(this, Kind::Literal) {
        let precision = subsecond_precision(g.ast.name(this));
        if precision > 0 {
            let number = g.ast.number(&precision.to_string());
            let param = node(&mut g.ast, Kind::DataTypeParam, number);
            g.ast.set(data_type, "expressions", vec![param]);
        }
    }
    let cast = g
        .ast
        .cast(this, &data_type.into(), g.flags.type_mapping, true)?;
    g.sql(cast)
}

// py: dialects/dialect.py::datestrtodate_sql
pub fn datestrtodate_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&g.ast, id, "this")?;
    let date = cast(&mut g.ast, this, DType::DATE)?;
    g.sql(date)
}

// py: dialects/dialect.py::encode_decode_sql
pub fn encode_decode_sql(g: &mut Generator, id: NodeId, name: &str, replace: bool) -> Sql {
    if let Some(charset) = g.ast.child(id, "charset")
        && !matches!(
            g.ast.name(charset).to_lowercase().as_str(),
            "utf-8" | "utf8"
        )
    {
        let text = g.sql(charset)?;
        g.unsupported(&format!("Expected utf-8 character set, got {text}."))?;
    }
    let replace = match replace {
        true => arg(&g.ast, id, "replace"),
        false => Value::None,
    };
    let args = [arg(&g.ast, id, "this"), replace];
    g.func(name, &args)
}

fn extreme(g: &mut Generator, id: NodeId, many: &str, one: &str) -> Sql {
    unsupported_args(g, id, &["count"])?;
    let name = match g.ast.expressions(id).is_empty() {
        true => one,
        false => many,
    };
    rename_func(g, id, name)
}

// py: dialects/dialect.py::min_or_least
pub fn min_or_least(g: &mut Generator, id: NodeId) -> Sql {
    extreme(g, id, "LEAST", "MIN")
}

// py: dialects/dialect.py::max_or_greatest
pub fn max_or_greatest(g: &mut Generator, id: NodeId) -> Sql {
    extreme(g, id, "GREATEST", "MAX")
}

// py: dialects/dialect.py::count_if_to_sum
pub fn count_if_to_sum(g: &mut Generator, id: NodeId) -> Sql {
    let mut condition = required(&g.ast, id, "this")?;
    if g.ast.is(condition, Kind::Distinct) {
        let first = nodes(&g.ast, condition, "expressions").first().copied();
        condition =
            first.ok_or_else(|| SqlglotError::Value("list index out of range".to_owned()))?;
        g.unsupported("DISTINCT is not supported when converting COUNT_IF to SUM")?;
    }
    let one = g.ast.number("1");
    let zero = g.ast.number("0");
    let choice = when(&mut g.ast, condition, one, Some(zero.into()));
    g.func("sum", &[choice.into()])
}

// py: dialects/dialect.py::trim_sql
pub fn trim_sql(g: &mut Generator, id: NodeId, default_trim_type: &str) -> Sql {
    let remove = g.sql_key(id, "expression")?;
    // The TRIM/LTRIM/RTRIM syntax unless the expression is database specific
    if remove.is_empty() {
        return g.trim_sql(id);
    }
    let target = g.sql_key(id, "this")?;
    let mut position = g.sql_key(id, "position")?;
    if position.is_empty() {
        position = default_trim_type.to_owned();
    }
    let collation = g.sql_key(id, "collation")?;
    let position = match position.is_empty() {
        true => position,
        false => format!("{position} "),
    };
    let collation = match collation.is_empty() {
        true => collation,
        false => format!(" COLLATE {collation}"),
    };
    Ok(format!("TRIM({position}{remove} FROM {target}{collation})"))
}

/// `reduce` over the arguments, where Python raises on an empty list.
fn reduce(
    ast: &mut Ast,
    items: &[NodeId],
    mut join: impl FnMut(&mut Ast, NodeId, NodeId) -> NodeId,
) -> Res {
    let (&first, rest) = items.split_first().ok_or_else(|| {
        SqlglotError::Value("reduce() of empty iterable with no initial value".to_owned())
    })?;
    Ok(rest
        .iter()
        .fold(first, |left, &right| join(ast, left, right)))
}

// py: dialects/dialect.py::concat_to_dpipe_sql
pub fn concat_to_dpipe_sql(g: &mut Generator, id: NodeId) -> Sql {
    // py: generator.py::Generator.convert_concat_args
    let safe = g.dialect.strict_string_concat && g.flag(id, "safe");
    let coalesce = match g.ast.is(id, Kind::ConcatWs) {
        true => g.dialect.concat_ws_coalesce,
        false => g.dialect.concat_coalesce,
    };
    if safe || (!coalesce && g.flag(id, "coalesce")) {
        return Err(not_ported("generator.py::Generator.convert_concat_args"));
    }
    let items = nodes(&g.ast, id, "expressions");
    let mut result = reduce(&mut g.ast, &items, |ast, x, y| pair(ast, Kind::DPipe, x, y))?;
    // A subscript binds tighter than ||
    let subscripted = g.ast[id]
        .parent
        .is_some_and(|parent| g.ast.is(parent, Kind::Bracket))
        && g.ast[id].arg_key == Some("this");
    if subscripted && g.ast.is(result, Kind::DPipe) {
        result = g.ast.paren(result, false);
    }
    g.sql(result)
}

// py: dialects/dialect.py::concat_ws_to_dpipe_sql
pub fn concat_ws_to_dpipe_sql(g: &mut Generator, id: NodeId) -> Sql {
    let items = nodes(&g.ast, id, "expressions");
    let (&delimiter, rest) = items
        .split_first()
        .ok_or_else(|| SqlglotError::Value("not enough values to unpack".to_owned()))?;
    let result = reduce(&mut g.ast, rest, |ast, x, y| {
        let right = pair(ast, Kind::DPipe, delimiter, y);
        pair(ast, Kind::DPipe, x, right)
    })?;
    g.sql(result)
}

// py: dialects/dialect.py::regexp_extract_sql
pub fn regexp_extract_sql(g: &mut Generator, id: NodeId) -> Sql {
    unsupported_args(g, id, &["position", "occurrence", "parameters"])?;
    let default = g.dialect.regexp_extract_default_group.to_string();
    let group = g
        .ast
        .child(id, "group")
        .filter(|group| g.ast.name(*group) != default);
    let name = match g.ast[id].kind {
        Kind::RegexpExtractAll => "REGEXP_EXTRACT_ALL",
        _ => "REGEXP_EXTRACT",
    };
    let args = [
        arg(&g.ast, id, "this"),
        arg(&g.ast, id, "expression"),
        group.into(),
    ];
    g.func(name, &args)
}

// py: dialects/dialect.py::regexp_replace_sql
pub fn regexp_replace_sql(g: &mut Generator, id: NodeId) -> Sql {
    unsupported_args(g, id, &["position", "occurrence", "modifiers"])?;
    let mut replacement = arg(&g.ast, id, "replacement");
    if !replacement.truthy() {
        replacement = g.ast.string("").into();
    }
    let args = [
        arg(&g.ast, id, "this"),
        arg(&g.ast, id, "expression"),
        replacement,
    ];
    g.func("REGEXP_REPLACE", &args)
}

// py: dialects/dialect.py::date_trunc_to_trunc_sql
pub fn date_trunc_to_trunc_sql(g: &mut Generator, id: NodeId) -> Sql {
    unsupported_args(g, id, &["zone", "century_from_zero"])?;
    let mut unit = arg(&g.ast, id, "unit");
    if let Some(part) = unit.as_node() {
        if g.ast.is(part, Kind::WeekStart) {
            let monday = g.ast.name(part).to_uppercase() == "MONDAY";
            if !monday {
                weekstart_name(g, part)?;
            }
            unit = g.ast.string(if monday { "IW" } else { "DAY" }).into();
        } else if g.ast.is_any(part, &[Kind::Literal, Kind::Var]) {
            let name = g.ast.name(part).to_uppercase();
            match lookup(UNIT_TO_TRUNC_FORMAT, &name) {
                Some(mapped) => unit = g.ast.string(mapped).into(),
                None => g.unsupported(&format!("Unexpected interval unit: {name}"))?,
            }
        }
    }
    let args = [arg(&g.ast, id, "this"), unit];
    g.func("TRUNC", &args)
}

// py: dialects/dialect.py::any_value_to_max_sql
pub fn any_value_to_max_sql(g: &mut Generator, id: NodeId) -> Sql {
    let args = [arg(&g.ast, id, "this")];
    g.func("MAX", &args)
}

// py: dialects/dialect.py::bool_xor_sql
pub fn bool_xor_sql(g: &mut Generator, id: NodeId) -> Sql {
    let a = g.sql_key(id, "this")?;
    let b = g.sql_key(id, "expression")?;
    Ok(format!("({a} AND (NOT {b})) OR ((NOT {a}) AND {b})"))
}

// py: dialects/dialect.py::generatedasidentitycolumnconstraint_sql
pub fn generatedasidentitycolumnconstraint_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut start = g.sql_key(id, "start")?;
    let mut increment = g.sql_key(id, "increment")?;
    for part in [&mut start, &mut increment] {
        if part.is_empty() {
            "1".clone_into(part);
        }
    }
    Ok(format!("IDENTITY({start}, {increment})"))
}

/// `arg_max_or_min_no_count(name)`.
// py: dialects/dialect.py::arg_max_or_min_no_count
pub fn arg_max_or_min_no_count(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    unsupported_args(g, id, &["count"])?;
    let args = [arg(&g.ast, id, "this"), arg(&g.ast, id, "expression")];
    g.func(name, &args)
}

// py: dialects/dialect.py::ts_or_ds_add_cast
pub fn ts_or_ds_add_cast(ast: &mut Ast, id: NodeId) -> Res {
    let original = required(ast, id, "this")?;
    let mut this = ast.copy(original);
    let return_type = ast.return_type(id)?;
    if ast.is_type(return_type, &[DType::DATE]) {
        // Through TIMESTAMP first, since some dialects cannot cast timestamp strings to DATE
        this = cast(ast, this, DType::TIMESTAMP)?;
    }
    let cast = ast.cast(this, &return_type.into(), &[], true)?;
    ast.replace(original, cast);
    Ok(id)
}

/// `remove_ts_or_ds_to_date(to_sql, args)`; `None` for `to_sql` is the function fallback.
// py: dialects/dialect.py::remove_ts_or_ds_to_date
pub fn remove_ts_or_ds_to_date(
    g: &mut Generator,
    id: NodeId,
    to_sql: Option<fn(&mut Generator, NodeId) -> Sql>,
    keys: &[&'static str],
) -> Sql {
    for &key in keys {
        if let Some(value) = g.ast.child(id, key)
            && g.ast
                .is_any(value, &[Kind::TsOrDsToDate, Kind::TsOrDsToTimestamp])
            && !g.flag(value, "format")
        {
            let this = arg(&g.ast, value, "this");
            g.ast.set(id, key, this);
        }
    }
    match to_sql {
        Some(to_sql) => to_sql(g, id),
        None => g.function_fallback_sql(id),
    }
}

/// `date_delta_sql(name, cast)`.
// py: dialects/dialect.py::date_delta_sql
pub fn date_delta_sql(g: &mut Generator, id: NodeId, name: &str, cast: bool) -> Sql {
    if cast && g.ast.is(id, Kind::TsOrDsAdd) {
        ts_or_ds_add_cast(&mut g.ast, id)?;
    }
    let unit = unit_to_var(&mut g.ast, id, "DAY");
    let args = [
        unit.into(),
        arg(&g.ast, id, "expression"),
        arg(&g.ast, id, "this"),
    ];
    g.func(name, &args)
}

// py: dialects/dialect.py::date_delta_to_binary_sql
pub fn date_delta_to_binary_sql(g: &mut Generator, id: NodeId, mut binary: NodeId) -> Sql {
    if let Some(parent) = g.ast[id].parent
        && g.ast
            .is_any(parent, &[Kind::Binary, Kind::Unary, Kind::AtTimeZone])
        && !(g.ast.is(parent, Kind::Paren)
            || (g.ast.is_any(parent, &[Kind::Add, Kind::Sub])
                && g.ast.child(parent, "this") == Some(id)))
    {
        binary = g.ast.paren(binary, false);
    }
    g.sql(binary)
}

/// `date_delta_to_binary_interval_op(cast)`.
// py: dialects/dialect.py::date_delta_to_binary_interval_op
pub fn date_delta_to_binary_interval_op(g: &mut Generator, id: NodeId, to_cast: bool) -> Sql {
    let mut this = required(&g.ast, id, "this")?;
    let unit = unit_to_var(&mut g.ast, id, "DAY");
    let mut to_type = None;
    if to_cast {
        if g.ast.is(id, Kind::TsOrDsAdd) {
            to_type = Some(Value::Node(g.ast.return_type(id)?));
        } else if g.ast.is_string(this) {
            let timed = [
                Kind::DatetimeAdd,
                Kind::DatetimeSub,
                Kind::TimestampAdd,
                Kind::TimestampSub,
            ];
            to_type = Some(Value::DType(match g.ast.is_any(id, &timed) {
                true => DType::DATETIME,
                false => DType::DATE,
            }));
        }
    }
    if let Some(to_type) = to_type {
        this = g.ast.cast(this, &to_type, &[], true)?;
    }
    let expr = required(&g.ast, id, "expression")?;
    let interval = match g.ast.is(expr, Kind::Interval) {
        true => expr,
        false => {
            let args = [("this", expr.into()), ("unit", unit.into())];
            g.ast.create(Kind::Interval, args)
        }
    };
    // py: dialects/dialect.py::DATETIME_ADD
    let additions = [
        Kind::DateAdd,
        Kind::TimeAdd,
        Kind::DatetimeAdd,
        Kind::TsOrDsAdd,
        Kind::TimestampAdd,
    ];
    let kind = match g.ast.is_any(id, &additions) {
        true => Kind::Add,
        false => Kind::Sub,
    };
    let binary = g.ast.binop(this, kind, &Convert::Node(interval), false);
    date_delta_to_binary_sql(g, id, binary)
}

/// The unit as a string literal.
// py: dialects/dialect.py::unit_to_str
pub fn unit_to_str(ast: &mut Ast, id: NodeId, default: &str) -> Option<NodeId> {
    let Some(unit) = ast.child(id, "unit") else {
        return (!default.is_empty()).then(|| ast.string(default));
    };
    match ast[unit].kind {
        Kind::WeekStart => Some(ast.string("WEEK")),
        Kind::Var | Kind::Literal => {
            let name = ast.name(unit).to_owned();
            Some(ast.string(&name))
        }
        _ => Some(unit),
    }
}

// py: dialects/dialect.py::weekstart_unit_to_str
pub fn weekstart_unit_to_str(
    g: &mut Generator,
    id: NodeId,
    default: &str,
    century_from_zero: bool,
) -> Res<Option<NodeId>> {
    if let Some(unit) = g.ast.child(id, "unit") {
        if g.ast.is(unit, Kind::WeekStart) {
            let name = weekstart_name(g, unit)?;
            return Ok(Some(g.ast.string(name)));
        }
        let name = g.ast.name(unit).to_owned();
        if g.ast.is(unit, Kind::Literal)
            && matches!(
                name.to_uppercase().as_str(),
                "WEEK_OF_MONTH" | "WEEK_OF_YEAR"
            )
        {
            g.unsupported(&format!("Unexpected interval unit: {name}"))?;
        }
        if g.ast.is_any(unit, &[Kind::Literal, Kind::Var]) {
            let mapping = Dialect::get_or_raise("")?.date_part_mapping;
            let part = map_date_part(&mut g.ast, unit, mapping);
            if g.ast.name(part).to_uppercase() == "CENTURY"
                && g.flag(id, "century_from_zero") != century_from_zero
            {
                g.unsupported("Cannot preserve century boundaries starting at different years")?;
            }
        }
    }
    Ok(unit_to_str(&mut g.ast, id, default))
}

// py: dialects/dialect.py::unit_to_var
pub fn unit_to_var(ast: &mut Ast, id: NodeId, default: &str) -> Option<NodeId> {
    let unit = ast.child(id, "unit");
    if let Some(unit) = unit.filter(|unit| !ast.is(*unit, Kind::Literal)) {
        return Some(unit);
    }
    let value = unit.map_or(default, |unit| ast.name(unit)).to_owned();
    (!value.is_empty()).then(|| var(ast, &value))
}

/// The ISO day number of a dialect's week start, `offset` days after Monday.
// py: dialects/dialect.py::week_offset_to_dow
pub fn week_offset_to_dow(offset: i64) -> i64 {
    offset.rem_euclid(7) + 1
}

fn week_unit_day(name: &str) -> Option<i64> {
    let day = WEEK_START_DAY_TO_DOW.iter().find(|(day, _)| *day == name);
    day.map(|(_, dow)| *dow)
}

// py: dialects/dialect.py::week_unit_to_dow
pub fn week_unit_to_dow(ast: &Ast, unit: NodeId) -> Option<i64> {
    let name = ast.name(unit).to_uppercase();
    match () {
        _ if ast.is(unit, Kind::Var) && matches!(name.as_str(), "WEEK" | "ISOWEEK") => Some(1),
        _ if ast.is(unit, Kind::WeekStart) => week_unit_day(&name),
        _ => None,
    }
}

/// `map_date_part(part, mapping=mapping)`; pass the dialect's `date_part_mapping`.
// py: dialects/dialect.py::map_date_part
pub fn map_date_part(ast: &mut Ast, part: NodeId, mapping: &[(&str, &str)]) -> NodeId {
    let parts = ["catalog", "db", "table", "this"];
    if ast.is(part, Kind::Column)
        && parts
            .iter()
            .filter(|key| ast.child(part, key).is_some())
            .count()
            != 1
    {
        return part;
    }
    let name = ast.name(part).to_uppercase();
    let found = mapping.iter().find(|(key, _)| *key == name);
    match found {
        Some(&(_, mapped)) => match ast.is_string(part) {
            true => ast.string(mapped),
            false => var(ast, mapped),
        },
        None => part,
    }
}

// py: dialects/dialect.py::no_last_day_sql
pub fn no_last_day_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = arg(&g.ast, id, "this");
    let month = g.ast.string("month");
    let args = [("unit", month.into()), ("this", this)];
    let truncated = g.ast.create(Kind::DateTrunc, args);
    let mut step = |kind, this: NodeId, unit: &str| {
        let one = g.ast.number("1");
        let unit = var(&mut g.ast, unit);
        let args = [
            ("this", this.into()),
            ("expression", one.into()),
            ("unit", unit.into()),
        ];
        g.ast.create(kind, args)
    };
    let next = step(Kind::DateAdd, truncated, "month");
    let last = step(Kind::DateSub, next, "day");
    let date = cast(&mut g.ast, last, DType::DATE)?;
    g.sql(date)
}

// py: dialects/dialect.py::json_path_key_only_name
pub fn json_path_key_only_name(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.ast.child(id, "this");
    if this.is_some_and(|this| g.ast.is(this, Kind::JSONPathWildcard)) {
        g.unsupported("Unsupported wildcard in JSONPathKey expression")?;
    }
    Ok(g.ast.name(id).to_owned())
}

/// `json_extract_segments(name, quoted_index, op)`.
// py: dialects/dialect.py::json_extract_segments
pub fn json_extract_segments(
    g: &mut Generator,
    id: NodeId,
    name: &str,
    quoted_index: bool,
    op: Option<&str>,
) -> Sql {
    let path = g.ast.child(id, "expression");
    let Some(path) = path.filter(|path| g.ast.is(*path, Kind::JSONPath)) else {
        return rename_func(g, id, name);
    };
    let mut segments = Vec::new();
    for segment in nodes(&g.ast, path, "expressions") {
        let mut text = g.sql(segment)?;
        if text.is_empty() {
            continue;
        }
        if g.ast.is(segment, Kind::JSONPathPart)
            && (quoted_index || !g.ast.is(segment, Kind::JSONPathSubscript))
        {
            let escaped = g.escape_str(&text, true);
            text = format!("{}{escaped}{}", g.dialect.quote_start, g.dialect.quote_end);
        }
        segments.push(Value::Str(text));
    }
    if let Some(op) = op {
        let mut sqls = vec![g.sql_key(id, "this")?];
        sqls.extend(segments.iter().filter_map(Value::as_str).map(str::to_owned));
        return Ok(sqls.join(&format!(" {op} ")));
    }
    let mut args = vec![arg(&g.ast, id, "this")];
    args.extend(segments);
    g.func(name, &args)
}

// py: dialects/dialect.py::filter_array_using_unnest
pub fn filter_array_using_unnest(g: &mut Generator, id: NodeId) -> Sql {
    let mut condition = required(&g.ast, id, "expression")?;
    let lambda = nodes(&g.ast, condition, "expressions");
    let is_lambda = g.ast.is(condition, Kind::Lambda);
    let alias = if let (true, &[only]) = (is_lambda, lambda.as_slice()) {
        condition = required(&g.ast, condition, "this")?;
        only
    } else if g.ast.is(condition, Kind::Predicate) {
        g.ast.identifier("_u", None)
    } else if g.ast.is(id, Kind::ArrayRemove) {
        let left = column(&mut g.ast, "_u");
        condition = pair(&mut g.ast, Kind::NEQ, left, condition);
        g.ast.identifier("_u", None)
    } else {
        g.unsupported("Unsupported filter condition")?;
        return Ok(String::new());
    };
    let this = arg(&g.ast, id, "this").as_node();
    let expressions = Value::from(this.into_iter().collect::<Vec<_>>());
    let unnest = g.ast.create(Kind::Unnest, [("expressions", expressions)]);
    let columns = [Name::Node(alias)];
    let source = g.ast.alias_(unnest, None, Some(&columns), None, true)?;
    let projection = match g.ast.is(alias, Kind::Identifier) {
        true => {
            let name = g.ast.copy(alias);
            node(&mut g.ast, Kind::Column, name)
        }
        false => alias,
    };
    let select = g.ast.create(Kind::Select, []);
    g.ast.query_select(select, &[projection], true, false)?;
    g.ast.from_(select, source, false);
    g.ast.where_(select, &[condition], true, false)?;
    let filtered = array(&mut g.ast, &[select]);
    g.sql(filtered)
}

/// `exp.ArrayFilter(this=array, expression=exp.Lambda(this=condition, expressions=[x]))`.
fn array_filter(ast: &mut Ast, this: Value, condition: NodeId, variable: NodeId) -> NodeId {
    let args = [
        ("this", condition.into()),
        ("expressions", vec![variable].into()),
    ];
    let lambda = ast.create(Kind::Lambda, args);
    ast.create(
        Kind::ArrayFilter,
        [("this", this), ("expression", lambda.into())],
    )
}

// py: dialects/dialect.py::array_compact_sql
pub fn array_compact_sql(g: &mut Generator, id: NodeId) -> Sql {
    let variable = g.ast.identifier("_u", None);
    let missing = null(&mut g.ast);
    let is_null = pair(&mut g.ast, Kind::Is, variable, missing);
    let condition = g.ast.not_(is_null, true);
    let this = arg(&g.ast, id, "this");
    let filter = array_filter(&mut g.ast, this, condition, variable);
    g.sql(filter)
}

/// `keep` builds the condition from the lambda variable and the removed value.
// py: dialects/dialect.py::remove_from_array_using_filter
pub fn remove_from_array_using_filter(
    g: &mut Generator,
    id: NodeId,
    keep: Option<fn(&mut Ast, NodeId, NodeId) -> NodeId>,
    supports_nullable_arrays: bool,
) -> Sql {
    let mut removed = required(&g.ast, id, "expression")?;
    let taken: Vec<String> = g
        .ast
        .find_all(removed, &[Kind::Identifier], true)
        .map(|i| g.ast.name(i).to_lowercase())
        .collect();
    let variable = find_new_name(&taken, "_u");
    let variable = g.ast.identifier(&variable, None);
    if g.ast
        .is_any(removed, &[Kind::Predicate, Kind::Connector, Kind::Not])
    {
        removed = g.ast.paren(removed, true);
    }
    let condition = match keep {
        Some(keep) => keep(&mut g.ast, variable, removed),
        None => pair(&mut g.ast, Kind::NullSafeNEQ, variable, removed),
    };
    let this = arg(&g.ast, id, "this");
    let filter = array_filter(&mut g.ast, this, condition, variable);
    let filtered = g.sql(filter)?;
    if !g.flag(id, "null_propagation") {
        return Ok(filtered);
    }
    let mut operand = g.ast.unnest(removed);
    if g.ast
        .is_any(operand, &[Kind::Literal, Kind::Boolean, Kind::Array])
    {
        return Ok(filtered);
    }
    while g.ast.is(operand, Kind::Neg) {
        let this = required(&g.ast, operand, "this")?;
        operand = g.ast.unnest(this);
    }
    if g.ast.is_number(operand) {
        return Ok(filtered);
    }
    if supports_nullable_arrays {
        let missing = null(&mut g.ast);
        let condition = g.ast.is_(removed, &Convert::Node(missing));
        let then = null(&mut g.ast);
        let otherwise = var(&mut g.ast, &filtered);
        let wrapped = when(&mut g.ast, condition, then, Some(otherwise.into()));
        return g.sql(wrapped);
    }
    g.unsupported("ClickHouse cannot return a NULL array when the ARRAY_REMOVE target is NULL")?;
    Ok(filtered)
}

// py: dialects/dialect.py::to_number_with_nls_param
pub fn to_number_with_nls_param(g: &mut Generator, id: NodeId) -> Sql {
    let args = ["this", "format", "nlsparam"].map(|key| arg(&g.ast, id, key));
    g.func("TO_NUMBER", &args)
}

fn sha(g: &mut Generator, id: NodeId) -> Sql {
    let mut length = g.ast.text(id, "length").to_owned();
    if length.is_empty() {
        length = "256".to_owned();
    }
    let args = [arg(&g.ast, id, "this")];
    g.func(&format!("SHA{length}"), &args)
}

// py: dialects/dialect.py::sha256_sql
pub fn sha256_sql(g: &mut Generator, id: NodeId) -> Sql {
    sha(g, id)
}

// py: dialects/dialect.py::sha2_digest_sql
pub fn sha2_digest_sql(g: &mut Generator, id: NodeId) -> Sql {
    sha(g, id)
}

// py: dialects/dialect.py::sequence_sql
pub fn sequence_sql(g: &mut Generator, id: NodeId) -> Sql {
    let [mut start, mut end, step] = ["start", "end", "step"].map(|key| g.ast.child(id, key));
    let target_of = |ast: &Ast, side: Option<NodeId>| {
        let cast = side.filter(|side| ast.is(*side, Kind::Cast))?;
        ast.child(cast, "to")
    };
    let from_start = target_of(&g.ast, start);
    let target = from_start.or_else(|| target_of(&g.ast, end));
    if let (Some(first), Some(last)) = (start, end) {
        if let Some(target) = target
            && g.ast.is_type(target, &[DType::DATE, DType::TIMESTAMP])
        {
            if from_start.is_some() {
                end = Some(g.ast.cast(last, &target.into(), &[], true)?);
            } else {
                start = Some(g.ast.cast(first, &target.into(), &[], true)?);
            }
        }
        if g.flag(id, "is_end_exclusive")
            && let (Some(first), Some(last)) = (start, end)
        {
            let step_value = step.unwrap_or_else(|| g.ast.number("1"));
            let less = pair(&mut g.ast, Kind::Sub, last, step_value);
            let end = g.ast.paren(less, false);
            let parts: Vec<_> = [Some(first), Some(end), step]
                .into_iter()
                .flatten()
                .collect();
            let call = anonymous(&mut g.ast, "SEQUENCE", parts.into());
            let zero = g.ast.number("0");
            let ast = &mut g.ast;
            let mut compare = |kind, left, right| {
                let left = ast.copy(left);
                let right = ast.copy(right);
                pair(ast, kind, left, right)
            };
            let no_step = compare(Kind::EQ, step_value, zero);
            let up = compare(Kind::GT, step_value, zero);
            let past = compare(Kind::GT, first, end);
            let down = compare(Kind::LT, step_value, zero);
            let before = compare(Kind::LT, first, end);
            let rising = g.ast.and_(&[up, past], true, true)?;
            let falling = g.ast.and_(&[down, before], true, true)?;
            let empty = g.ast.or_(&[no_step, rising, falling], true, true)?;
            let none = array(&mut g.ast, &[]);
            let choice = when(&mut g.ast, empty, none, Some(call.into()));
            let choice = g.simplify_unless_literal(choice)?;
            return g.sql(choice);
        }
    }
    g.func("SEQUENCE", &[start.into(), end.into(), step.into()])
}

// py: dialects/dialect.py::explode_to_unnest_sql
pub fn explode_to_unnest_sql(g: &mut Generator, id: NodeId, left_join_unnest: bool) -> Sql {
    let this = required(&g.ast, id, "this")?;
    let alias = g.ast.child(id, "alias");
    let inner = g.ast.child(this, "this");
    let mut joined = None;
    if let (true, Some(alias)) = (g.ast.is(this, Kind::Posexplode), alias) {
        // `pos` is 0-based in Spark and 1-based with ORDINALITY, which also swaps the columns
        let columns = nodes(&g.ast, alias, "columns");
        let Some((&pos, rest)) = columns.split_first() else {
            return Err(SqlglotError::Value("list index out of range".to_owned()));
        };
        let less = g.ast.binop(pos, Kind::Sub, &Convert::Number("1"), false);
        let shifted = g
            .ast
            .alias_(less, Some(Name::Node(pos)), None, None, true)?;
        let mut projections = vec![shifted];
        projections.extend_from_slice(rest);
        let mut names = rest.to_vec();
        names.push(pos);
        let table = arg(&g.ast, alias, "this");
        let args = [("this", table), ("columns", names.into())];
        let table = g.ast.create(Kind::TableAlias, args);
        let args = [
            (
                "expressions",
                Value::from(inner.into_iter().collect::<Vec<_>>()),
            ),
            ("offset", true.into()),
            ("alias", table.into()),
        ];
        let unnest = g.ast.create(Kind::Unnest, args);
        let select = g.ast.create(Kind::Select, []);
        g.ast.query_select(select, &projections, true, false)?;
        g.ast.from_(select, unnest, false);
        let subquery = g.ast.subquery(select, None, true)?;
        joined = Some(node(&mut g.ast, Kind::Lateral, subquery));
    } else if g.ast.is(this, Kind::Explode) {
        let args = [
            (
                "expressions",
                Value::from(inner.into_iter().collect::<Vec<_>>()),
            ),
            ("alias", alias.into()),
        ];
        joined = Some(g.ast.create(Kind::Unnest, args));
    }
    let Some(joined) = joined else {
        return g.lateral_sql(id);
    };
    if g.flag(id, "outer") || g.ast.is(this, Kind::ExplodeOuter) {
        if left_join_unnest {
            let on = boolean(&mut g.ast, true);
            let args = [
                ("this", joined.into()),
                ("side", "LEFT".into()),
                ("on", on.into()),
            ];
            let join = g.ast.create(Kind::Join, args);
            return g.sql(join);
        }
        g.unsupported("LEFT JOIN UNNEST is not supported, NULL or empty arrays are dropped")?;
    }
    let args = [("this", joined.into()), ("kind", "cross".into())];
    let join = g.ast.create(Kind::Join, args);
    g.sql(join)
}

// py: dialects/dialect.py::timestampdiff_sql
pub fn timestampdiff_sql(g: &mut Generator, id: NodeId) -> Sql {
    let args = ["unit", "expression", "this"].map(|key| arg(&g.ast, id, key));
    g.func("TIMESTAMPDIFF", &args)
}

// py: dialects/dialect.py::no_make_interval_sql
pub fn no_make_interval_sql(g: &mut Generator, id: NodeId, sep: &str) -> Sql {
    let entries: Vec<(&'static str, Value)> = g.ast[id].args.entries().to_vec();
    let mut parts = Vec::new();
    for (unit, value) in entries {
        let Some(mut value) = value.as_node() else {
            continue;
        };
        if g.ast.is(value, Kind::Kwarg) {
            let Some(inner) = g.ast.child(value, "expression") else {
                continue;
            };
            value = inner;
        }
        let sql = match g.ast.is_string(value) {
            true => g.ast.name(value).to_owned(),
            false => g.sql(value)?,
        };
        parts.push(Value::Str(format!("{sql} {unit}")));
    }
    let joined = g.format_args(&parts, sep)?;
    let literal = g.ast.string(&joined);
    Ok(format!("INTERVAL {}", g.sql(literal)?))
}

// py: dialects/dialect.py::length_or_char_length_sql
pub fn length_or_char_length_sql(g: &mut Generator, id: NodeId) -> Sql {
    let name = match g.flag(id, "binary") {
        true => "LENGTH",
        false => "CHAR_LENGTH",
    };
    let args = [arg(&g.ast, id, "this")];
    g.func(name, &args)
}

/// The keyword arguments of `groupconcat_sql`.
#[derive(Clone, Copy, Debug)]
pub struct GroupConcat {
    pub func_name: &'static str,
    pub sep: Option<&'static str>,
    pub within_group: bool,
    pub on_overflow: bool,
}

impl Default for GroupConcat {
    fn default() -> Self {
        Self {
            func_name: "LISTAGG",
            sep: Some(","),
            within_group: true,
            on_overflow: false,
        }
    }
}

// py: dialects/dialect.py::groupconcat_sql
pub fn groupconcat_sql(g: &mut Generator, id: NodeId, options: GroupConcat) -> Sql {
    let mut this = g.ast.child(id, "this");
    let separator = match (g.ast.child(id, "separator"), options.sep) {
        (Some(separator), _) => g.sql(separator)?,
        (None, Some(sep)) if !sep.is_empty() => {
            let literal = g.ast.string(sep);
            g.sql(literal)?
        }
        _ => String::new(),
    };
    let mut overflow = g.sql_key(id, "on_overflow")?;
    overflow = match options.on_overflow && !overflow.is_empty() {
        true => format!(" ON OVERFLOW {overflow}"),
        false => String::new(),
    };
    let mut limit = None;
    if let Some(node) = this.filter(|node| g.ast.is(*node, Kind::Limit))
        && let Some(inner) = g.ast.child(node, "this")
    {
        limit = Some(node);
        g.ast.pop(inner);
        this = Some(inner);
    }
    let order = this.filter(|node| g.ast.is(*node, Kind::Order));
    if let Some(inner) = order.and_then(|order| g.ast.child(order, "this")) {
        g.ast.pop(inner);
        this = Some(inner);
    }
    let tail = format!("{separator}{overflow}");
    let tail = match tail.is_empty() {
        true => Value::None,
        false => Value::Str(tail),
    };
    let args = g.format_args(&[this.into(), tail], ", ")?;
    let mut listagg = anonymous(&mut g.ast, options.func_name, vec![args.clone()].into());
    let call = listagg;
    let mut modifiers = match limit {
        Some(limit) => g.sql(limit)?,
        None => String::new(),
    };
    if let Some(order) = order {
        if options.within_group {
            listagg = pair(&mut g.ast, Kind::WithinGroup, call, order);
        } else {
            modifiers = format!("{}{modifiers}", g.sql(order)?);
        }
    }
    if !modifiers.is_empty() {
        let text = format!("{args}{modifiers}");
        g.ast.set(listagg, "expressions", vec![text]);
    }
    g.sql(listagg)
}

/// Whether an ArraySort is ascending and puts NULLs first; `None` if either is not a literal.
// py: dialects/dialect.py::array_sort_order
pub fn array_sort_order(ast: &Ast, id: NodeId) -> Option<(bool, Option<bool>)> {
    let value = |node| ast.is(node, Kind::Boolean).then(|| ast.this(node).truthy());
    let asc = match ast.child(id, "asc") {
        Some(node) => value(node)?,
        None => true,
    };
    match ast.child(id, "nulls_first") {
        Some(node) => Some((asc, Some(value(node)?))),
        None => Some((asc, None)),
    }
}

// py: dialects/dialect.py::regexp_replace_global_modifier
pub fn regexp_replace_global_modifier(ast: &mut Ast, id: NodeId) -> Option<NodeId> {
    let modifiers = ast.child(id, "modifiers");
    let occurrence = ast.child(id, "occurrence");
    let global = !ast.get(id, "single_replace").truthy()
        && occurrence.is_none_or(|o| int_value(ast, o) == Some(0));
    if global && modifiers.is_none_or(|m| ast.is_string(m)) {
        let value = modifiers.map_or("", |m| ast.name(m));
        let value = format!("{value}g");
        return Some(ast.string(&value));
    }
    modifiers
}

// py: dialects/dialect.py::nth_value_from_sql
pub fn nth_value_from_sql(g: &mut Generator, id: NodeId) -> Sql {
    let args = [arg(&g.ast, id, "this"), arg(&g.ast, id, "offset")];
    let this = g.func("NTH_VALUE", &args)?;
    Ok(match g.ast.get(id, "from_first") {
        Value::None => this,
        first if first.truthy() => format!("{this} FROM FIRST"),
        _ => format!("{this} FROM LAST"),
    })
}

// py: dialects/dialect.py::getbit_sql
pub fn getbit_sql(g: &mut Generator, id: NodeId) -> Sql {
    let value = required(&g.ast, id, "this")?;
    let position = required(&g.ast, id, "expression")?;
    if !g.flag(id, "zero_is_msb") && g.ast.is_type(id, SIGNED_AND_UNSIGNED_TYPES) {
        let shifted = pair(&mut g.ast, Kind::BitwiseRightShift, value, position);
        let one = g.ast.number("1");
        let masked = pair(&mut g.ast, Kind::BitwiseAnd, shifted, one);
        return g.sql(masked);
    }
    g.func("GET_BIT", &[value.into(), position.into()])
}

/// `jarowinkler_similarity(func)`.
// py: dialects/dialect.py::jarowinkler_similarity
pub fn jarowinkler_similarity(g: &mut Generator, id: NodeId, func: &str) -> Sql {
    let mut args = ["this", "expression"].map(|key| arg(&g.ast, id, key));
    if g.flag(id, "case_insensitive") {
        args = args.map(|this| g.ast.create(Kind::Upper, [("this", this)]).into());
    }
    g.func(func, &args)
}

// ---- parser builders ----

/// Lambda over one array, or an anonymous function for the other forms.
// py: dialects/dialect.py::build_array_lambda_func
pub fn build_array_lambda_func(
    ast: &mut Ast,
    args: &[NodeId],
    kind: Kind,
    name: &str,
    supports_mask: bool,
) -> NodeId {
    let predicate = args.first().copied();
    let is_mask = supports_mask && predicate.is_none_or(|p| !ast.is(p, Kind::Lambda));
    if is_mask || args.len() > 2 {
        return anonymous(ast, name, args.to_vec().into());
    }
    let pair = [("this", nth(args, 1)), ("expression", predicate.into())];
    ast.create(kind, pair)
}

/// `build_formatted_time(kind, dialect_override, default)`; Python's `default=True` is
/// `Some(target.time_format)`.
// py: dialects/dialect.py::build_formatted_time
pub fn build_formatted_time(
    ast: &mut Ast,
    args: &[NodeId],
    kind: Kind,
    target: &Dialect,
    default: Option<&str>,
) -> NodeId {
    let format = match args.get(1) {
        Some(&format) => Some(format),
        None => default.filter(|d| !d.is_empty()).map(|d| ast.string(d)),
    };
    let format = format.map(|format| target_format_time(ast, format, target));
    let pair = [("this", nth(args, 0)), ("format", format.into())];
    ast.create(kind, pair)
}

/// `Dialect.format_time` of an expression or string literal.
// py: dialects/dialect.py::Dialect.format_time
pub(crate) fn target_format_time(ast: &mut Ast, format: NodeId, target: &Dialect) -> NodeId {
    if !ast.is_string(format) {
        return format;
    }
    let mapping = target
        .time_mapping
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let text = ast.name(format).to_owned();
    match format_time(&text, &mapping, None) {
        Some(converted) => ast.string(&converted),
        None => format,
    }
}

/// `build_date_delta(kind, unit_mapping, default_unit, supports_timezone)`.
// py: dialects/dialect.py::build_date_delta
pub fn build_date_delta(
    ast: &mut Ast,
    args: &[NodeId],
    kind: Kind,
    unit_mapping: &[(&str, &str)],
    default_unit: Option<&str>,
    supports_timezone: bool,
) -> NodeId {
    let unit_based = args.len() >= 3;
    let this = match unit_based {
        true => nth(args, 2),
        false => nth(args, 0),
    };
    let mut unit = None;
    if unit_based || default_unit.is_some_and(|d| !d.is_empty()) {
        let mut part = match (unit_based, default_unit) {
            (false, Some(default)) => ast.string(default),
            _ => args[0],
        };
        if !unit_mapping.is_empty() {
            let name = ast.name(part).to_owned();
            let lower = name.to_lowercase();
            let mapped = unit_mapping.iter().find(|(key, _)| *key == lower);
            let name = mapped.map_or(name.as_str(), |(_, value)| value);
            part = var(ast, name);
        }
        unit = Some(part);
    }
    let pair = [
        ("this", this),
        ("expression", nth(args, 1)),
        ("unit", unit.into()),
    ];
    let node = ast.create(kind, pair);
    if supports_timezone && args.len() == 4 {
        ast.set(node, "zone", args[3]);
    }
    node
}

/// `build_date_delta_with_interval(kind, default_unit)`.
// py: dialects/dialect.py::build_date_delta_with_interval
pub fn build_date_delta_with_interval(
    ast: &mut Ast,
    args: &[NodeId],
    kind: Kind,
    default_unit: Option<&str>,
) -> Res {
    let [this, interval, ..] = *args else {
        return Ok(ast.create(kind, [("this", nth(args, 0))]));
    };
    let (expression, unit) = if ast.is(interval, Kind::Interval) {
        let unit = unit_to_str(ast, interval, "DAY");
        (arg(ast, interval, "this"), unit)
    } else {
        let Some(default) = default_unit else {
            // Python's message holds the interval as SQL
            let base = Dialect::get_or_raise("")?;
            let sql = base.generate(ast, interval, Default::default())?;
            return Err(SqlglotError::parse(format!(
                "INTERVAL expression expected but got '{sql}'"
            )));
        };
        (interval.into(), Some(ast.string(default)))
    };
    let pair = [
        ("this", this.into()),
        ("expression", expression),
        ("unit", unit.into()),
    ];
    Ok(ast.create(kind, pair))
}

// py: dialects/dialect.py::date_trunc_to_time
pub fn date_trunc_to_time(ast: &mut Ast, args: &[NodeId]) -> NodeId {
    let unit = nth(args, 0);
    let this = args.get(1).copied();
    let is_date = this.is_some_and(|t| ast.is(t, Kind::Cast) && ast.is_type(t, &[DType::DATE]));
    let this = ("this", this.into());
    match is_date {
        true => ast.create(Kind::DateTrunc, [("unit", unit), this]),
        false => ast.create(Kind::TimestampTrunc, [this, ("unit", unit)]),
    }
}

// py: dialects/dialect.py::build_dayofweek_zero_based
pub fn build_dayofweek_zero_based(ast: &mut Ast, args: &[NodeId]) -> NodeId {
    let pair = [("this", nth(args, 0)), ("zero_based", true.into())];
    ast.create(Kind::DayOfWeek, pair)
}

// py: dialects/dialect.py::build_timestamp_trunc
pub fn build_timestamp_trunc(ast: &mut Ast, args: &[NodeId]) -> NodeId {
    let parts = [
        ("this", nth(args, 1)),
        ("unit", nth(args, 0)),
        ("zone", nth(args, 2)),
    ];
    ast.create(Kind::TimestampTrunc, parts)
}

/// The keyword arguments of `build_trunc`.
#[derive(Clone, Copy, Debug)]
pub struct Trunc<'a> {
    pub date_trunc_unabbreviate: bool,
    pub default_date_trunc_unit: Option<&'a str>,
    pub date_trunc_requires_part: bool,
    pub fractions_supported: bool,
}

impl Default for Trunc<'_> {
    fn default() -> Self {
        Self {
            date_trunc_unabbreviate: true,
            default_date_trunc_unit: None,
            date_trunc_requires_part: true,
            fractions_supported: false,
        }
    }
}

/// TRUNC of a date or of a number, told apart by the argument types.
// py: dialects/dialect.py::build_trunc
pub fn build_trunc(ast: &mut Ast, args: &[NodeId], options: Trunc) -> Res {
    let this = args.first().copied();
    let second = args.get(1).copied();
    let first_type = this.map(|t| known_type(ast, t)).transpose()?;
    let second_type = second.map(|s| known_type(ast, s)).transpose()?;
    let is = |dtype: Option<DType>, set: &[DType]| dtype.is_some_and(|d| set.contains(&d));
    let default = options.default_date_trunc_unit.filter(|d| !d.is_empty());

    if (is(first_type, TEMPORAL_TYPES) && (second.is_some() || default.is_some()))
        || is(second_type, TEXT_TYPES)
    {
        let unit = match second {
            Some(second) => second,
            None => ast.string(default.unwrap_or("")),
        };
        let parts = [
            ("this", this.into()),
            ("unit", unit.into()),
            ("unabbreviate", options.date_trunc_unabbreviate.into()),
        ];
        return Ok(ast.create(Kind::DateTrunc, parts));
    }
    if is(first_type, NUMERIC_TYPES)
        || is(second_type, NUMERIC_TYPES)
        || (!options.date_trunc_requires_part && second.is_none())
    {
        let parts = [
            ("this", this.into()),
            ("decimals", second.into()),
            ("fractions_supported", options.fractions_supported.into()),
        ];
        return Ok(ast.create(Kind::Trunc, parts));
    }
    Ok(anonymous(ast, "TRUNC", args.to_vec().into()))
}

// py: dialects/dialect.py::build_formatted_trunc
pub fn build_formatted_trunc(ast: &mut Ast, args: &[NodeId], dialect: &Dialect) -> Res {
    let options = Trunc {
        date_trunc_unabbreviate: false,
        default_date_trunc_unit: Some("DD"),
        ..Trunc::default()
    };
    let trunc = build_trunc(ast, args, options)?;
    if ast.is(trunc, Kind::DateTrunc)
        && let Some(unit) = ast.child(trunc, "unit")
        && ast.is_string(unit)
    {
        let found = lookup(TRUNC_FORMAT_TO_UNIT, &ast.name(unit).to_uppercase());
        let offset = dialect.week_offset;
        if found == Some("ISOWEEK") || (found == Some("WEEK") && offset != 0) {
            let start = match found {
                Some("ISOWEEK") => 1,
                _ => week_offset_to_dow(offset),
            };
            let day = WEEK_START_DAY_TO_DOW.iter().find(|(_, dow)| *dow == start);
            let day = var(ast, day.map_or("MONDAY", |(day, _)| day));
            let week = node(ast, Kind::WeekStart, day);
            ast.set(trunc, "unit", week);
        } else if let Some(found) = found {
            let literal = ast.string(found);
            ast.set(trunc, "unit", literal);
        }
    }
    Ok(trunc)
}

// py: dialects/dialect.py::is_parse_json
pub fn is_parse_json(ast: &Ast, id: NodeId) -> bool {
    ast.is(id, Kind::ParseJSON) || (ast.is(id, Kind::Cast) && ast.is_type(id, &[DType::JSON]))
}

// py: dialects/dialect.py::isnull_to_is_null
pub fn isnull_to_is_null(ast: &mut Ast, args: &[NodeId], negate: bool) -> NodeId {
    let mut this = args.first().copied();
    let wrapped = [Kind::Predicate, Kind::Connector, Kind::Not, Kind::Escape];
    if let Some(inner) = this.filter(|t| ast.is_any(*t, &wrapped)) {
        this = Some(node(ast, Kind::Paren, inner));
    }
    let missing = null(ast);
    let pair = [("this", this.into()), ("expression", missing.into())];
    let mut test = ast.create(Kind::Is, pair);
    if negate {
        test = node(ast, Kind::Not, test);
    }
    node(ast, Kind::Paren, test)
}

/// `build_json_extract_path(kind, zero_based_indexing, arrow_req_json_type, json_type)`.
// py: dialects/dialect.py::build_json_extract_path
pub fn build_json_extract_path(
    ast: &mut Ast,
    args: &[NodeId],
    kind: Kind,
    zero_based: bool,
    arrow_req_json_type: bool,
    json_type: Option<&str>,
) -> Res {
    let root = ast.create(Kind::JSONPathRoot, []);
    let mut segments = vec![root];
    for &item in args.iter().skip(1) {
        if !ast.is(item, Kind::Literal) {
            // Non literals cannot be transpiled safely
            let rest = match args.get(2..).unwrap_or(&[]) {
                [] => Value::None,
                rest => rest.to_vec().into(),
            };
            let parts = [
                ("this", nth(args, 0)),
                ("expression", nth(args, 1)),
                ("expressions", rest),
            ];
            return Ok(ast.create(kind, parts));
        }
        let text = ast.name(item).to_owned();
        let segment = if is_int(&text) && (!arrow_req_json_type || !ast.is_string(item)) {
            let index: i64 = text
                .trim()
                .parse()
                .map_err(|_| not_ported("a JSON subscript beyond 64 bits"))?;
            let index = if zero_based { index } else { index - 1 };
            ast.create(Kind::JSONPathSubscript, [("this", index.into())])
        } else {
            ast.create(Kind::JSONPathKey, [("this", text.into())])
        };
        segments.push(segment);
    }
    let path = ast.create(Kind::JSONPath, [("expressions", segments.into())]);
    let mut parts = vec![("this", nth(args, 0)), ("expression", path.into())];
    if !matches!(kind, Kind::JSONBExtract | Kind::JSONBExtractScalar) {
        parts.push(("only_json_types", arrow_req_json_type.into()));
    }
    if let Some(json_type) = json_type {
        parts.push(("json_type", json_type.into()));
    }
    Ok(ast.create(kind, parts))
}

/// `build_default_decimal_type(precision, scale)`.
// py: dialects/dialect.py::build_default_decimal_type
pub fn build_default_decimal_type(
    ast: &mut Ast,
    dtype: NodeId,
    precision: Option<i64>,
    scale: Option<i64>,
) -> NodeId {
    let (Some(precision), true) = (precision, ast.expressions(dtype).is_empty()) else {
        return dtype;
    };
    let params: Vec<_> = [Some(precision), scale]
        .into_iter()
        .flatten()
        .map(|number| {
            let number = ast.number(&number.to_string());
            node(ast, Kind::DataTypeParam, number)
        })
        .collect();
    let parts = [
        ("this", Value::DType(DType::DECIMAL)),
        ("expressions", params.into()),
        ("nested", false.into()),
    ];
    ast.create(Kind::DataType, parts)
}

// py: dialects/dialect.py::build_timestamp_from_parts
pub fn build_timestamp_from_parts(ast: &mut Ast, args: &[NodeId]) -> NodeId {
    if args.len() == 2 {
        return anonymous(ast, "TIMESTAMP_FROM_PARTS", args.to_vec().into());
    }
    let args = args.iter().map(|a| Value::from(*a)).collect();
    ast.from_arg_list(Kind::TimestampFromParts, args)
}

/// `build_like(kind, not_like)`.
// py: dialects/dialect.py::build_like
pub fn build_like(ast: &mut Ast, args: &[NodeId], kind: Kind, not_like: bool) -> NodeId {
    let pair = [("this", nth(args, 0)), ("expression", nth(args, 1))];
    let mut like = ast.create(kind, pair);
    if let Some(&escape) = args.get(2) {
        let pair = [("this", like.into()), ("expression", escape.into())];
        like = ast.create(Kind::Escape, pair);
    }
    if not_like {
        like = node(ast, Kind::Not, like);
    }
    like
}

/// `build_regexp_extract(kind)`.
// py: dialects/dialect.py::build_regexp_extract
pub fn build_regexp_extract(
    ast: &mut Ast,
    args: &[NodeId],
    kind: Kind,
    dialect: &Dialect,
) -> NodeId {
    let group = match args.get(2) {
        Some(&group) => group,
        None => ast.number(&dialect.regexp_extract_default_group.to_string()),
    };
    let mut parts = vec![
        ("this", nth(args, 0)),
        ("expression", nth(args, 1)),
        ("group", group.into()),
        ("parameters", nth(args, 3)),
    ];
    if kind == Kind::RegexpExtract {
        let overflow = dialect.regexp_extract_position_overflow_returns_null;
        parts.push(("null_if_pos_overflow", overflow.into()));
    }
    ast.create(kind, parts)
}

// py: dialects/dialect.py::build_replace_with_optional_replacement
pub fn build_replace_with_optional_replacement(ast: &mut Ast, args: &[NodeId]) -> NodeId {
    let replacement = match args.get(2) {
        Some(&replacement) => replacement,
        None => ast.string(""),
    };
    let parts = [
        ("this", nth(args, 0)),
        ("expression", nth(args, 1)),
        ("replacement", replacement.into()),
    ];
    ast.create(Kind::Replace, parts)
}

// py: dialects/dialect.py::build_timetostr_or_tochar
pub fn build_timetostr_or_tochar(ast: &mut Ast, args: &[NodeId], dialect: &Dialect) -> Res {
    if let [this, _] = *args
        && TEMPORAL_TYPES.contains(&known_type(ast, this)?)
    {
        return Ok(build_formatted_time(
            ast,
            args,
            Kind::TimeToStr,
            dialect,
            Some(dialect.time_format),
        ));
    }
    let args = args.iter().map(|a| Value::from(*a)).collect();
    Ok(ast.from_arg_list(Kind::ToChar, args))
}

// py: dialects/dialect.py::pivot_column_names
pub fn pivot_column_names(
    ast: &mut Ast,
    aggregations: &[NodeId],
    dialect: &str,
) -> Result<Vec<String>, SqlglotError> {
    let dialect = Dialect::get_or_raise(dialect)?;
    let options = GeneratorOptions {
        normalize_functions: Some("lower".to_owned()),
        ..GeneratorOptions::default()
    };
    let mut names = Vec::with_capacity(aggregations.len());
    for &agg in aggregations {
        if ast.is(agg, Kind::Alias) {
            names.push(ast.alias(agg).to_owned());
            continue;
        }
        // Identifiers are unquoted, `_parse_pivot` quotes the whole name again
        let mut copy = Ast::new();
        let root = copy.copy_from(ast, agg);
        let identifiers: Vec<NodeId> = copy
            .walk(root, true)
            .filter(|&node| copy.is(node, Kind::Identifier))
            .collect();
        for identifier in identifiers {
            copy.set(identifier, "quoted", false);
        }
        names.push(Generator::new(dialect.clone(), options.clone(), copy)?.generate(root)?);
    }
    Ok(names)
}
