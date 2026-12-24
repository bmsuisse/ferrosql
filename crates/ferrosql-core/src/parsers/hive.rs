//! Port of `sqlglot/parsers/hive.py`.

use super::{FunctionFn, Key, ParseFn, ParserPort, Table};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::dialects::helpers;
use crate::expressions::{Convert, Name};
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &[
        "_parse_types",
        "_parse_partition_and_order",
        "_parse_parameter",
        "_to_prop_eq",
        "build_cast",
    ],
    hooks,
    parser,
    function,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.types.parse_types = parse_types;
    hooks.functions.parse_partition_and_order = parse_partition_and_order;
    hooks.primary.parse_parameter = parse_parameter;
    hooks.functions.to_prop_eq = to_prop_eq;
    hooks.functions.build_cast = build_cast;
}

// py: parsers/hive.py::HiveParser.NO_PAREN_FUNCTION_PARSERS
// py: parsers/hive.py::HiveParser.PROPERTY_PARSERS
// py: parsers/hive.py::HiveParser.ALTER_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    let Key::Str(name) = key else {
        return None;
    };
    Some(match (table, name) {
        (Table::FunctionParser, "PERCENTILE") => {
            |p| parse_distinct_arg_function(p, Kind::Quantile, 0)
        }
        (Table::FunctionParser, "PERCENTILE_APPROX") => {
            |p| parse_distinct_arg_function(p, Kind::ApproxQuantile, 0)
        }
        (Table::NoParenFunction, "TRANSFORM") => parse_transform,
        (Table::Property, "SERDEPROPERTIES") => |p| {
            let expressions = p.parse_wrapped_csv(false, |p| {
                Ok(p.parse_property()?.into_iter().next())
            })?;
            p.expression(Kind::SerdeProperties, [("expressions", expressions.into())])
                .map(Some)
        },
        (Table::Property, "USING") => parse_using_property,
        (Table::Alter, "CHANGE") => parse_alter_table_change,
        (Table::Alter, "REPLACE") => parse_alter_table_replace_columns,
        _ => return None,
    })
}

// py: parser.py::Parser._parse_distinct_arg_function
pub(super) fn parse_distinct_arg_function(p: &mut Parser, kind: Kind, distinct_index: usize) -> Res {
    let args = p.parse_distinct_args(distinct_index)?;
    let args = args.into_iter().map(Value::Node).collect();
    Ok(Some(p.ast.from_arg_list(kind, args)))
}

/// `seq_get(args, index)`.
pub(super) fn arg(args: &[NodeId], index: usize) -> Value {
    args.get(index).copied().into()
}

/// `exp_class(this=seq_get(args, 0))`.
pub(super) fn of_first(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    p.ast.create(kind, [("this", arg(args, 0))])
}

/// `exp_class(this=exp.TsOrDsToDate(this=seq_get(args, 0)))`.
pub(super) fn of_date(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    let date = of_first(p, Kind::TsOrDsToDate, args);
    p.ast.create(kind, [("this", date.into())])
}

/// `build_formatted_time(kind, default)`; `default=True` is `TIME_FORMAT` without its quotes.
pub(super) fn formatted_time(p: &mut Parser, args: &[NodeId], kind: Kind, default: bool) -> NodeId {
    let dialect: &Dialect = &p.dialect;
    let format = default.then(|| dialect.time_format.trim_matches('\''));
    helpers::build_formatted_time(&mut p.ast, args, kind, dialect, format)
}

fn from_values(p: &mut Parser, kind: Kind, args: Vec<NodeId>) -> NodeId {
    let args = args.into_iter().map(Value::Node).collect();
    p.ast.from_arg_list(kind, args)
}

// py: parsers/hive.py::HiveParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "COLLECT_LIST" => |p, args| {
            let pair = [("this", arg(&args, 0)), ("nulls_excluded", true.into())];
            Ok(p.ast.create(Kind::ArrayAgg, pair))
        },
        "CONCAT_WS" => |p, args| {
            let safe = !p.dialect.strict_string_concat;
            let coalesce = p.dialect.concat_ws_coalesce;
            Ok(p.ast.create(
                Kind::ConcatWs,
                [
                    ("expressions", args.into()),
                    ("safe", safe.into()),
                    ("coalesce", coalesce.into()),
                    ("flatten", true.into()),
                ],
            ))
        },
        "DATE_ADD" => |p, args| Ok(day_add(p, arg(&args, 0), arg(&args, 1))),
        "DATE_FORMAT" => |p, args| {
            let this = of_first(p, Kind::TimeStrToTime, &args);
            let mut parts = vec![this];
            parts.extend(args.get(1).copied());
            Ok(formatted_time(p, &parts, Kind::TimeToStr, false))
        },
        "DATE_SUB" => build_date_add,
        "DATEDIFF" => |p, args| {
            let this = of_first(p, Kind::TsOrDsToDate, &args);
            let pair = [("this", arg(&args, 1))];
            let expression = p.ast.create(Kind::TsOrDsToDate, pair);
            Ok(p.ast.create(
                Kind::DateDiff,
                [("this", this.into()), ("expression", expression.into())],
            ))
        },
        "DAY" => |p, args| Ok(of_date(p, Kind::Day, &args)),
        "FIRST" => |p, args| Ok(with_ignore_nulls(p, Kind::First, &args)),
        "FIRST_VALUE" => |p, args| Ok(with_ignore_nulls(p, Kind::FirstValue, &args)),
        "FROM_UNIXTIME" => |p, args| Ok(formatted_time(p, &args, Kind::UnixToStr, true)),
        "GET_JSON_OBJECT" => |p, args| {
            let path = to_json_path(p, args.get(1).copied());
            let pair = [("this", arg(&args, 0)), ("expression", path.into())];
            Ok(p.ast.create(Kind::JSONExtractScalar, pair))
        },
        "ISNOTNULL" => |p, args| Ok(helpers::isnull_to_is_null(&mut p.ast, &args, true)),
        "LAST" => |p, args| Ok(with_ignore_nulls(p, Kind::Last, &args)),
        "LAST_VALUE" => |p, args| Ok(with_ignore_nulls(p, Kind::LastValue, &args)),
        "MAP" => build_var_map,
        "MONTH" => |p, args| {
            let date = from_values(p, Kind::TsOrDsToDate, args);
            Ok(p.ast.create(Kind::Month, [("this", date.into())]))
        },
        "NAMED_STRUCT" => build_named_struct,
        "REGEXP_EXTRACT" => |p, args| {
            let kind = Kind::RegexpExtract;
            Ok(helpers::build_regexp_extract(&mut p.ast, &args, kind, &p.dialect))
        },
        "REGEXP_EXTRACT_ALL" => |p, args| {
            let kind = Kind::RegexpExtractAll;
            Ok(helpers::build_regexp_extract(&mut p.ast, &args, kind, &p.dialect))
        },
        "STR_TO_MAP" => |p, args| {
            let pair_delim = match args.get(1) {
                Some(&delim) => delim,
                None => p.ast.string(","),
            };
            let key_value_delim = match args.get(2) {
                Some(&delim) => delim,
                None => p.ast.string(":"),
            };
            Ok(p.ast.create(
                Kind::StrToMap,
                [
                    ("this", arg(&args, 0)),
                    ("pair_delim", pair_delim.into()),
                    ("key_value_delim", key_value_delim.into()),
                ],
            ))
        },
        "TO_DATE" => |p, args| {
            let node = formatted_time(p, &args, Kind::TsOrDsToDate, false);
            p.ast.set(node, "safe", true);
            Ok(node)
        },
        "UNIX_TIMESTAMP" => |p, mut args| {
            if args.is_empty() {
                args.push(p.ast.create(Kind::CurrentTimestamp, []));
            }
            Ok(formatted_time(p, &args, Kind::StrToUnix, true))
        },
        "YEAR" => |p, args| {
            let date = from_values(p, Kind::TsOrDsToDate, args);
            Ok(p.ast.create(Kind::Year, [("this", date.into())]))
        },
        _ => return None,
    })
}

pub(super) fn day_add(p: &mut Parser, this: Value, expression: Value) -> NodeId {
    let unit = p.ast.string("DAY");
    p.ast.create(
        Kind::TsOrDsAdd,
        [
            ("this", this),
            ("expression", expression),
            ("unit", unit.into()),
        ],
    )
}

// py: parsers/hive.py::build_with_ignore_nulls
pub(super) fn with_ignore_nulls(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    let this = of_first(p, kind, args);
    let ignore = args.get(1).is_some_and(|&flag| {
        p.ast.is(flag, Kind::Boolean) && *p.ast.this(flag) == Value::Bool(true)
    });
    match ignore {
        true => p.ast.create(Kind::IgnoreNulls, [("this", this.into())]),
        false => this,
    }
}

// py: parser.py::build_var_map
fn build_var_map(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    if !args.len().is_multiple_of(2) {
        if let [star] = args[..]
            && p.ast.is_star(star)
        {
            return Ok(p.ast.create(Kind::StarMap, [("this", star.into())]));
        }
        p.raise_error("Map constructors require an even number of arguments")?;
    }
    let (mut keys, mut values) = (Vec::new(), Vec::new());
    for pair in args.as_chunks::<2>().0 {
        keys.push(pair[0]);
        values.push(pair[1]);
    }
    let keys = p.ast.create(Kind::Array, [("expressions", keys.into())]);
    let values = p.ast.create(Kind::Array, [("expressions", values.into())]);
    Ok(p.ast.create(
        Kind::VarMap,
        [("keys", keys.into()), ("values", values.into())],
    ))
}

/// `Dialect.to_json_path`.
// py: dialects/dialect.py::Dialect.to_json_path
fn to_json_path(p: &mut Parser, path: Option<NodeId>) -> Option<NodeId> {
    let node = path?;
    if !p.ast.is(node, Kind::Literal) {
        return path;
    }
    let mut text = p.ast.name(node).to_owned();
    if p.ast.is_number(node) {
        text = format!("[{text}]");
    }
    match crate::jsonpath::parse(&text, p.dialect.data.name) {
        Ok((ast, root)) => Some(p.ast.copy_from(&ast, root)),
        Err(_) => path,
    }
}

// py: parsers/hive.py::_build_named_struct
fn build_named_struct(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let mut expressions = Vec::new();
    for pair in args.as_chunks::<2>().0 {
        let name = p.ast.name(pair[0]).to_owned();
        let key = p.ast.to_identifier(Name::Str(&name), None, true)?;
        expressions.push(p.ast.create(
            Kind::PropertyEQ,
            [("this", key.into()), ("expression", pair[1].into())],
        ));
    }
    Ok(p.ast
        .create(Kind::Struct, [("expressions", expressions.into())]))
}

// py: parsers/hive.py::_build_date_add
fn build_date_add(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let expression = args
        .get(1)
        .map(|&node| p.ast.binop(node, Kind::Mul, &Convert::Number("-1"), false));
    Ok(day_add(p, arg(&args, 0), expression.into()))
}

// py: parsers/hive.py::HiveParser.build_cast
fn build_cast(p: &mut Parser, strict: bool, mut args: Vec<(&'static str, Value)>) -> Res<NodeId> {
    if p.prev_upper() == "BD"
        && let Some(this) = args
            .iter()
            .find(|(key, _)| *key == "this")
            .and_then(|(_, value)| value.as_node())
    {
        let text = p.ast.name(this).to_owned();
        let (mut digits, exponent) = decimal_tuple(&text);
        let (mut precision, mut scale) = (digits.len() as i64, -exponent);
        if p.flags.normalize_decimal_literals == Some(true) {
            if digits.bytes().all(|digit| digit == b'0') {
                (precision, scale) = (1, 0);
            } else {
                while scale > 0 && digits.ends_with('0') {
                    digits.pop();
                    precision -= 1;
                    scale -= 1;
                }
            }
        }
        if scale < 0 && p.flags.decimal_literals_allow_negative_scale != Some(true) {
            precision -= scale;
            scale = 0;
        }
        // Unsuffixed exponent literals can be DOUBLE, so cast from text to avoid rounding.
        let this = match scale < 0 {
            true => this,
            false => p.ast.string(&text),
        };
        let params: Vec<NodeId> = [precision.max(scale), scale]
            .into_iter()
            .map(|value| {
                let number = p.ast.number(&value.to_string());
                p.ast
                    .create(Kind::DataTypeParam, [("this", number.into())])
            })
            .collect();
        let to = p.ast.create(
            Kind::DataType,
            [("this", DType::DECIMAL.into()), ("expressions", params.into())],
        );
        for (key, value) in &mut args {
            match *key {
                "this" => *value = this.into(),
                "to" => *value = to.into(),
                _ => {}
            }
        }
    }
    p.build_cast_base(strict, args)
}

/// The digits and the exponent of `Decimal(text).as_tuple()` for a number literal.
fn decimal_tuple(text: &str) -> (String, i64) {
    let (mantissa, exponent) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
    let (int, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits: String = int
        .chars()
        .chain(fraction.chars())
        .filter(char::is_ascii_digit)
        .skip_while(|&digit| digit == '0')
        .collect();
    let exponent = exponent.parse::<i64>().unwrap_or(0) - fraction.len() as i64;
    match digits.is_empty() {
        true => ("0".to_owned(), exponent),
        false => (digits, exponent),
    }
}

// py: parsers/hive.py::HiveParser._parse_transform
fn parse_transform(p: &mut Parser) -> Res {
    if !p.peek(TokenType::L_PAREN) {
        p.retreat(p.index - 1);
        return Ok(None);
    }
    let args = p.parse_wrapped_csv(false, |p| p.parse_lambda(false))?;
    let row_format_before = p.parse_row_format(true)?;
    let record_writer = match p.match_text_seq(&["RECORDWRITER"]) {
        true => p.parse_string()?,
        false => None,
    };
    if !p.match_(TokenType::USING) {
        return Ok(Some(from_values(p, Kind::Transform, args)));
    }
    let command_script = p.parse_string()?;
    p.match_(TokenType::ALIAS);
    let schema = p.parse_schema(None)?;
    let row_format_after = p.parse_row_format(true)?;
    let record_reader = match p.match_text_seq(&["RECORDREADER"]) {
        true => p.parse_string()?,
        false => None,
    };
    p.expression(
        Kind::QueryTransform,
        [
            ("expressions", args.into()),
            ("command_script", command_script.into()),
            ("schema", schema.into()),
            ("row_format_before", row_format_before.into()),
            ("record_writer", record_writer.into()),
            ("row_format_after", row_format_after.into()),
            ("record_reader", record_reader.into()),
        ],
    )
    .map(Some)
}

// py: parsers/hive.py::HiveParser._parse_types
fn parse_types(
    p: &mut Parser,
    check_func: bool,
    schema: bool,
    allow_identifiers: bool,
    with_collation: bool,
) -> Res {
    let this = p.parse_types_base(check_func, schema, allow_identifiers, with_collation)?;
    if let Some(this) = this
        && !schema
    {
        let types: Vec<NodeId> = p.ast.find_all(this, &[Kind::DataType], true).collect();
        for node in types {
            if p.ast.is_type(node, &[DType::CHAR, DType::VARCHAR]) {
                p.ast.set(node, "this", DType::TEXT);
                p.ast.set(node, "expressions", Value::None);
            }
        }
    }
    Ok(this)
}

// py: parsers/hive.py::HiveParser._parse_alter_table_change
fn parse_alter_table_change(p: &mut Parser) -> Res {
    p.match_(TokenType::COLUMN);
    let this = p.parse_field(true, None, false)?;
    if p.flags.change_column_alter_syntax == Some(true) && p.match_text_seq(&["TYPE"]) {
        let dtype = p.parse_types(false, true, true, false)?;
        return p
            .expression(
                Kind::AlterColumn,
                [("this", this.into()), ("dtype", dtype.into())],
            )
            .map(Some);
    }
    let column_new = p.parse_field(true, None, false)?;
    let dtype = p.parse_types(false, true, true, false)?;
    let comment = match p.match_(TokenType::COMMENT) {
        true => Value::from(p.parse_string()?),
        false => Value::Bool(false),
    };
    if this.is_none() || column_new.is_none() || dtype.is_none() {
        p.raise_error(
            "Expected 'CHANGE COLUMN' to be followed by 'column_name' 'column_name' 'data_type'",
        )?;
    }
    p.expression(
        Kind::AlterColumn,
        [
            ("this", this.into()),
            ("rename_to", column_new.into()),
            ("dtype", dtype.into()),
            ("comment", comment),
        ],
    )
    .map(Some)
}

// py: parsers/hive.py::HiveParser._parse_alter_table_replace_columns
fn parse_alter_table_replace_columns(p: &mut Parser) -> Res {
    if !p.match_text_seq(&["COLUMNS"]) {
        return Ok(None);
    }
    let expressions = p.try_parse(
        false,
        |found: &Vec<NodeId>| !found.is_empty(),
        |p| p.parse_wrapped_csv(true, |p| p.parse_field_def()),
    )?;
    if expressions.is_empty() {
        return Ok(None);
    }
    p.expression(Kind::ReplaceColumns, [("expressions", expressions.into())])
        .map(Some)
}

// py: parsers/hive.py::HiveParser._parse_using_property
fn parse_using_property(p: &mut Parser) -> Res {
    if p.match_texts(&["JAR", "FILE", "ARCHIVE"]) {
        let kind = p.prev_upper();
        let this = p.parse_string()?;
        return p
            .expression(
                Kind::UsingProperty,
                [("this", this.into()), ("kind", kind.into())],
            )
            .map(Some);
    }
    p.parse_property_assignment(Kind::FileFormatProperty, &Default::default())
        .map(Some)
}

// py: parsers/hive.py::HiveParser._parse_partition_and_order
fn parse_partition_and_order(p: &mut Parser) -> Res<(Vec<NodeId>, Option<NodeId>)> {
    let partition = match p.match_(TokenType::DISTRIBUTE_BY) {
        true => p.parse_csv(|p| p.parse_assignment())?,
        false => p.parse_partition_by()?,
    };
    let skip_order_token = p.match_(TokenType::SORT_BY);
    let order = p.parse_order_base(None, skip_order_token, false)?;
    Ok((partition, order))
}

// py: parsers/hive.py::HiveParser._parse_parameter
fn parse_parameter(p: &mut Parser) -> Res {
    p.match_(TokenType::L_BRACE);
    let this = match p.parse_identifier()? {
        Some(this) => Some(this),
        None => p.parse_primary_or_var()?,
    };
    let expression = match p.match_(TokenType::COLON) {
        true => Value::from(match p.parse_identifier()? {
            Some(expression) => Some(expression),
            None => p.parse_primary_or_var()?,
        }),
        false => Value::Bool(false),
    };
    p.match_(TokenType::R_BRACE);
    p.expression(
        Kind::Parameter,
        [("this", this.into()), ("expression", expression)],
    )
    .map(Some)
}

// py: parsers/hive.py::HiveParser._to_prop_eq
fn to_prop_eq(p: &mut Parser, expression: NodeId, index: usize) -> Res<NodeId> {
    if p.ast.is_star(expression) {
        return Ok(expression);
    }
    let key = match p.ast.is(expression, Kind::Column) {
        true => p.ast.get(expression, "this").clone(),
        false => {
            let name = format!("col{}", index + 1);
            p.ast.to_identifier(Name::Str(&name), None, true)?.into()
        }
    };
    p.expression(
        Kind::PropertyEQ,
        [("this", key), ("expression", expression.into())],
    )
}
