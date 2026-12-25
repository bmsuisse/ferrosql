//! Port of `sqlglot/parsers/doris.py`.

use super::mysql::{self, Partitioned};
use super::{FunctionFn, Key, ParseFn, ParserPort, Table};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::errors::SqlglotError;
use crate::expressions::Name;
use crate::parser::port::json_with_path;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &[
        "_parse_alter_table_modify",
        "_parse_partition_property",
        "_parse_partition_range_value",
        "_parse_range",
        "_parse_refresh",
        "_parse_types",
    ],
    hooks,
    parser,
    function,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.ddl.parse_refresh = parse_refresh;
    hooks.expr.parse_range = parse_range;
    hooks.types.parse_types = parse_types;
    hooks.expr.parse_type_literal = parse_type_literal;
}

// py: parsers/doris.py::DorisParser.TYPE_LITERAL_PARSERS
fn parse_type_literal(p: &mut Parser, dtype: DType, this: Option<NodeId>, data_type: NodeId) -> Res {
    if dtype != DType::DATETIME {
        return p.parse_type_literal_base(dtype, this, data_type);
    }
    if p.ast.expressions(data_type).is_empty() {
        p.expression(Kind::TsOrDsToDatetime, [("this", this.into())])
    } else {
        p.expression(Kind::Cast, [("this", this.into()), ("to", data_type.into())])
    }
    .map(Some)
}

// py: parsers/doris.py::DorisParser.UNARY_PARSERS
// py: parsers/doris.py::DorisParser.FUNCTION_PARSERS
// py: parsers/doris.py::DorisParser.PROPERTY_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::Unary, Key::Token(TokenType::PLUS)) => parse_pos,
        (Table::FunctionParser, Key::Str("GROUP_CONCAT")) => |p| p.parse_string_agg(),
        (Table::Property, Key::Str("UNIQUE" | "KEY")) => {
            |p| parse_composite_key_property(p, Kind::UniqueKeyProperty)
        }
        (Table::Property, Key::Str("BUILD")) => parse_build_property,
        (Table::Property, Key::Str("REFRESH")) => parse_refresh_property,
        _ => return None,
    })
}

/// `exp.Pos(this=self._parse_unary())`.
pub(super) fn parse_pos(p: &mut Parser) -> Res {
    let this = p.parse_unary()?;
    p.expression(Kind::Pos, [("this", this.into())]).map(Some)
}

// py: parser.py::Parser._parse_composite_key_property
pub(super) fn parse_composite_key_property(p: &mut Parser, kind: Kind) -> Res {
    p.match_text_seq(&["KEY"]);
    let expressions = p.parse_wrapped_id_vars(false)?;
    p.expression(kind, [("expressions", expressions.into())])
        .map(Some)
}

/// `seq_get(args, index)`.
fn arg(args: &[NodeId], index: usize) -> Value {
    args.get(index).copied().into()
}

// py: parsers/doris.py::_build_date_trunc
fn build_date_trunc(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let is_unit_like = args.first().is_some_and(|&e| {
        p.ast.is_string(e) && !p.ast.name(e).chars().any(char::is_numeric)
    });
    let (unit, this) = match is_unit_like {
        true => (0, 1),
        false => (1, 0),
    };
    let pair = [("this", arg(&args, this)), ("unit", arg(&args, unit))];
    Ok(p.ast.create(Kind::TimestampTrunc, pair))
}

// py: parsers/doris.py::_build_named_struct
fn build_named_struct(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let valid = args.len().is_multiple_of(2) && args.iter().step_by(2).all(|&k| p.ast.is_string(k));
    if !valid {
        let pair = [("this", "NAMED_STRUCT".into()), ("expressions", args.into())];
        return Ok(p.ast.create(Kind::Anonymous, pair));
    }
    let mut fields = Vec::new();
    for &[key, value] in args.as_chunks::<2>().0 {
        let name = p.ast.name(key).to_owned();
        let key = p.ast.to_identifier(Name::Str(&name), None, true)?;
        let pair = [("this", key.into()), ("expression", value.into())];
        fields.push(p.ast.create(Kind::PropertyEQ, pair));
    }
    Ok(p.ast.create(Kind::Struct, [("expressions", fields.into())]))
}

fn date_add(p: &mut Parser, args: &[NodeId], kind: Kind) -> Res<NodeId> {
    helpers::build_date_delta_with_interval(&mut p.ast, args, kind, Some("DAY"))
}

// py: parsers/doris.py::DorisParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "ADDDATE" | "DATE_ADD" => |p, args| date_add(p, &args, Kind::DateAdd),
        "DATE_SUB" | "SUBDATE" => |p, args| date_add(p, &args, Kind::DateSub),
        "ARRAY" => |p, args| {
            let subquery = matches!(args[..], [only] if p.ast.is(only, Kind::Subquery));
            let pair = [
                ("expressions", args.into()),
                ("value_constructor", subquery.into()),
            ];
            Ok(p.ast.create(Kind::Array, pair))
        },
        "ARRAY_FILTER" => |p, args| {
            let kind = Kind::ArrayFilter;
            let name = "ARRAY_FILTER";
            Ok(helpers::build_array_lambda_func(
                &mut p.ast, &args, kind, name, true,
            ))
        },
        "ARRAY_FIRST" => |p, args| {
            let kind = Kind::ArrayFirst;
            let name = "ARRAY_FIRST";
            Ok(helpers::build_array_lambda_func(
                &mut p.ast, &args, kind, name, false,
            ))
        },
        "ARRAY_LAST" => |p, args| {
            let kind = Kind::ArrayLast;
            let name = "ARRAY_LAST";
            Ok(helpers::build_array_lambda_func(
                &mut p.ast, &args, kind, name, false,
            ))
        },
        "COLLECT_SET" => |p, args| {
            if args.len() == 2 {
                let pair = [("this", "COLLECT_SET".into()), ("expressions", args.into())];
                return Ok(p.ast.create(Kind::AnonymousAggFunc, pair));
            }
            let args = args.into_iter().map(Value::Node).collect();
            Ok(p.ast.from_arg_list(Kind::ArrayUniqueAgg, args))
        },
        "DATE_TRUNC" => build_date_trunc,
        "GET_JSON_STRING" => |p, args| {
            if args.len() > 2 {
                let message = "GET_JSON_STRING requires exactly two arguments";
                return Err(SqlglotError::parse(message.to_owned()));
            }
            json_with_path(p, Kind::JSONExtractScalar, args)
        },
        "MAP" => crate::parser::port::var_map,
        "NAMED_STRUCT" => build_named_struct,
        _ => return None,
    })
}

// py: parsers/doris.py::DorisParser._parse_alter_table_modify
pub(super) fn parse_alter_table_modify(p: &mut Parser) -> Res {
    let (action, value) = if p.match_(TokenType::COMMENT) {
        let this = p.parse_string()?;
        let action = p.expression(Kind::SchemaCommentProperty, [("this", this.into())])?;
        (action, p.ast.child(action, "this"))
    } else {
        let Some(modify) = mysql::parse_alter_table_modify(p, false)? else {
            return Ok(None);
        };
        if !p.ast.is(modify, Kind::ModifyColumn) {
            return Ok(Some(modify));
        }
        let column = p.ast.child(modify, "this");
        let Some(column) = column.filter(|&column| p.ast.child(column, "kind").is_none()) else {
            return Ok(Some(modify));
        };
        let comment = p
            .ast
            .find(column, &[Kind::CommentColumnConstraint], true);
        let Some(comment) = comment else {
            return Ok(Some(modify));
        };
        (modify, p.ast.child(comment, "this"))
    };

    // Table comments are raw text. Doris versions differ on escapes in column
    // comments, so keep their original spelling for a Doris round trip.
    if !p.sql.is_empty()
        && let Some(value) = value
        && p.ast.is_string(value)
    {
        let meta = |key| match p.ast[value].meta.get(key) {
            Value::Int(position) => usize::try_from(*position).ok(),
            _ => None,
        };
        if let (Some(start), Some(end)) = (meta("start"), meta("end")) {
            let length = (end + 1).saturating_sub(start);
            let literal: String = p.sql.chars().skip(start).take(length).collect();
            if p.ast.is(action, Kind::SchemaCommentProperty) {
                let mut inner = literal.chars();
                inner.next();
                inner.next_back();
                p.ast.set(value, "this", inner.as_str());
            }
            let this = p.ast.get(value, "this").clone();
            let source = Value::List(vec![this, literal.into()]);
            p.ast[value].meta.insert("doris_modify_comment".into(), source);
        }
    }
    Ok(Some(action))
}

// py: parsers/doris.py::DorisParser._parse_types
fn parse_types(
    p: &mut Parser,
    check_func: bool,
    schema: bool,
    allow_identifiers: bool,
    with_collation: bool,
) -> Res {
    let name = p.curr_upper();
    let dtype = p.parse_types_base(check_func, schema, allow_identifiers, with_collation)?;
    let plain_decimal = dtype.is_some_and(|d| {
        p.ast.is(d, Kind::DataType)
            && p.ast.expressions(d).is_empty()
            && p.ast.is_type(d, &[DType::DECIMAL])
    });
    let size = match (plain_decimal, name.as_str()) {
        (true, "DECIMALV2") => ["9", "0"],
        (true, "DECIMALV3") => ["38", "9"],
        _ => return Ok(dtype),
    };
    let params = size.map(|number| {
        let literal = p.ast.number(number);
        p.ast
            .create(Kind::DataTypeParam, [("this", literal.into())])
    });
    let decimal = p.ast.create(
        Kind::DataType,
        [
            ("this", DType::DECIMAL.into()),
            ("expressions", params.to_vec().into()),
            ("nested", false.into()),
        ],
    );
    Ok(Some(decimal))
}

const MATCH_OPERATORS: &[&str] = &[
    "MATCH",
    "MATCH_ALL",
    "MATCH_ANY",
    "MATCH_PHRASE",
    "MATCH_PHRASE_EDGE",
    "MATCH_PHRASE_PREFIX",
    "MATCH_REGEXP",
];

// py: parsers/doris.py::DorisParser._parse_range
fn parse_range(p: &mut Parser, this: Option<NodeId>, parse_is: bool) -> Res {
    let mut this = match this {
        Some(this) => Some(this),
        None => p.parse_bitwise()?,
    };
    let index = p.index;
    let negate = p.match_(TokenType::NOT);

    if p.curr_type() == TokenType::VAR && p.match_texts(MATCH_OPERATORS) {
        let upper = p.prev_upper();
        let kind = upper.split_once('_').map(|(_, kind)| kind);
        let Some(expression) = p.parse_bitwise()? else {
            // Preserve implicit aliases named after MATCH operators.
            p.retreat(index);
            return mysql_range(p, this, parse_is);
        };
        let mut analyzer = None;
        if p.match_text_seq(&["USING", "ANALYZER"]) {
            analyzer = match p.parse_string()? {
                Some(analyzer) => Some(analyzer),
                None => p.parse_id_var(false, None)?,
            };
            if analyzer.is_none() {
                p.raise_error("Expected an analyzer name after USING ANALYZER")?;
            }
        }
        let matched = p.expression(
            Kind::Match,
            [
                ("this", this.into()),
                ("expression", expression.into()),
                ("kind", kind.into()),
                ("analyzer", analyzer.into()),
            ],
        )?;
        this = Some(match negate {
            true => p.expression(Kind::Not, [("this", matched.into())])?,
            false => matched,
        });
    } else if negate {
        p.retreat(index);
    }
    mysql_range(p, this, parse_is)
}

/// `super()._parse_range`.
fn mysql_range(p: &mut Parser, this: Option<NodeId>, parse_is: bool) -> Res {
    let mut hooks = ParserHooks::BASE;
    (mysql::PORT.hooks)(&mut hooks);
    (hooks.expr.parse_range)(p, this, parse_is)
}

// py: parsers/doris.py::DorisParser._parse_partition_property
pub(super) fn parse_partition_property(p: &mut Parser) -> Res<Vec<NodeId>> {
    match mysql::partition_property(p, parse_partition_range_value)? {
        Partitioned::Nothing => Ok(vec![p.parse_partitioned_by()?]),
        Partitioned::Property(property) => Ok(vec![property]),
        Partitioned::Expressions(expressions) => {
            Ok(partition_by_range(p, expressions, "FROM", parse_partitioning_granularity_dynamic)?
                .into_iter()
                .collect())
        }
    }
}

/// The `PARTITION BY RANGE (a) (...)` tail that Doris and StarRocks share.
pub(super) fn partition_by_range(
    p: &mut Parser,
    expressions: Vec<NodeId>,
    keyword: &str,
    dynamic: ParseFn,
) -> Res {
    p.match_l_paren(None)?;
    let create_expressions: Value = match p.peek_text_seq(&[keyword]) {
        true => p.parse_csv(dynamic)?.into(),
        false => Value::None,
    };
    p.match_r_paren(None)?;
    p.expression(
        Kind::PartitionByRangeProperty,
        [
            ("partition_expressions", expressions.into()),
            ("create_expressions", create_expressions),
        ],
    )
    .map(Some)
}

/// `self._parse_wrapped(self._parse_string)`.
pub(super) fn wrapped_string(p: &mut Parser) -> Res {
    p.parse_wrapped(false, |p| p.parse_string())
}

// py: parsers/doris.py::DorisParser._parse_partitioning_granularity_dynamic
fn parse_partitioning_granularity_dynamic(p: &mut Parser) -> Res {
    p.match_text_seq(&["FROM"]);
    let start = wrapped_string(p)?;
    p.match_text_seq(&["TO"]);
    let end = wrapped_string(p)?;
    p.match_text_seq(&["INTERVAL"]);
    let number = p.parse_number()?;
    let unit = p.parse_var(true, None, false)?;
    let every = p.expression(
        Kind::Interval,
        [("this", number.into()), ("unit", unit.into())],
    )?;
    p.expression(
        Kind::PartitionByRangePropertyDynamic,
        [
            ("start", start.into()),
            ("end", end.into()),
            ("every", every.into()),
        ],
    )
    .map(Some)
}

// py: parsers/doris.py::DorisParser._parse_partition_range_value
fn parse_partition_range_value(p: &mut Parser) -> Res {
    let name = mysql::parse_partition_range_value(p)?;
    if let Some(name) = name
        && p.ast.is(name, Kind::Partition)
    {
        return Ok(Some(name));
    }
    p.match_text_seq(&["VALUES"]);
    // Doris-specific bracket syntax: VALUES [(...), (...))
    p.match_(TokenType::L_BRACKET);
    let mut values = Vec::new();
    p.parse_csv(|p| {
        let items = p.parse_wrapped_csv(false, |p| p.parse_expression())?;
        values.push(Value::List(items.iter().copied().map(Value::Node).collect()));
        Ok(items.first().copied())
    })?;
    p.match_(TokenType::R_BRACKET);
    p.match_(TokenType::R_PAREN);
    let args = [("this", name.into()), ("expressions", Value::List(values))];
    let range = p.expression(Kind::PartitionRange, args)?;
    p.expression(Kind::Partition, [("expressions", vec![range].into())])
        .map(Some)
}

// py: parsers/doris.py::DorisParser._parse_build_property
fn parse_build_property(p: &mut Parser) -> Res {
    let this = p.parse_var(false, None, true)?;
    p.expression(Kind::BuildProperty, [("this", this.into())])
        .map(Some)
}

/// `self._match_texts(texts) and self._prev.text.upper()`.
pub(super) fn matched_word(p: &mut Parser, texts: &[&str]) -> Value {
    match p.match_texts(texts) {
        true => p.prev_upper().into(),
        false => false.into(),
    }
}

// py: parsers/doris.py::DorisParser._parse_refresh
fn parse_refresh(p: &mut Parser) -> Res {
    if !p.match_text_seq(&["MATERIALIZED", "VIEW"]) {
        return p.parse_refresh_base();
    }
    let this = p.parse_table_parts_default()?;
    let mut method = None;
    let mut partitions: Value = Value::None;
    if p.match_texts(&["AUTO", "COMPLETE"]) {
        method = Some(p.prev_upper());
    } else if p.match_texts(&["PARTITION", "PARTITIONS"]) {
        fn name(p: &mut Parser) -> Res {
            let name = p.parse_id_var(false, None)?;
            if name.is_none() {
                p.raise_error("Expected a partition name")?;
            }
            Ok(name)
        }
        let names = if p.prev_type() == TokenType::PARTITION && !p.peek(TokenType::L_PAREN) {
            name(p)?.into_iter().collect()
        } else {
            p.parse_wrapped_csv(false, name)?
        };
        partitions = names.into();
    } else {
        p.raise_error("Expected AUTO, COMPLETE, or a partition list")?;
    }
    p.expression(
        Kind::Refresh,
        [
            ("this", this.into()),
            ("kind", "MATERIALIZED VIEW".into()),
            ("method", method.into()),
            ("partitions", partitions),
        ],
    )
    .map(Some)
}

// py: parsers/doris.py::DorisParser._parse_refresh_property
fn parse_refresh_property(p: &mut Parser) -> Res {
    let method = p.parse_var(false, None, true)?;
    p.match_(TokenType::ON);
    let kind = matched_word(p, &["MANUAL", "COMMIT", "SCHEDULE"]);
    let (every, unit): (Value, _) = match p.match_text_seq(&["EVERY"]) {
        true => (p.parse_number()?.into(), p.parse_var(true, None, false)?),
        false => (false.into(), None),
    };
    let starts: Value = match p.match_text_seq(&["STARTS"]) {
        true => p.parse_string()?.into(),
        false => false.into(),
    };
    p.expression(
        Kind::RefreshTriggerProperty,
        [
            ("method", method.into()),
            ("kind", kind),
            ("every", every),
            ("unit", unit.into()),
            ("starts", starts),
        ],
    )
    .map(Some)
}
