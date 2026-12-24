//! Port of `sqlglot/parsers/singlestore.py`.

use super::mysql::{self, ShowArgs, show, show_of};
use super::{ColumnOperatorFn, FunctionFn, Key, ParseFn, ParserPort, Table};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::{Dialect, helpers};
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &["_parse_vector_expressions"],
    hooks,
    parser,
    function,
    column_operator,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.types.parse_vector_expressions = parse_vector_expressions;
}

// py: parsers/singlestore.py::SingleStoreParser._parse_vector_expressions
fn parse_vector_expressions(p: &mut Parser, expressions: Vec<NodeId>) -> Res<Vec<NodeId>> {
    let &[size, element] = expressions.as_slice() else {
        return Ok(expressions);
    };
    let mut name = p.ast.name(element).to_uppercase();
    let aliases = p.dialect.vector_type_aliases.unwrap_or_default();
    if let Some((_, alias)) = aliases.iter().find(|(key, _)| *key == name) {
        name = (*alias).to_owned();
    }
    Ok(vec![p.data_type_from_str(&name, false)?, size])
}

// py: parsers/singlestore.py::SingleStoreParser.UNARY_PARSERS
// py: parsers/singlestore.py::SingleStoreParser.FUNCTION_PARSERS
// py: parsers/singlestore.py::SingleStoreParser.ALTER_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::Unary, Key::Token(TokenType::PLUS)) => super::doris::parse_pos,
        (Table::FunctionParser, Key::Str("JSON_AGG")) => |p| {
            let this = p.parse_term(true)?;
            let order = p.parse_order(None, false, false)?;
            let pair = [("this", this.into()), ("order", order.into())];
            Ok(Some(p.ast.create(Kind::JSONArrayAgg, pair)))
        },
        (Table::Alter, Key::Str("CHANGE")) => |p| {
            let this = p.parse_column()?;
            let to = p.parse_column()?;
            p.expression(Kind::RenameColumn, [("this", this.into()), ("to", to.into())])
                .map(Some)
        },
        _ => return None,
    })
}

// py: parsers/singlestore.py::SingleStoreParser.SHOW_PARSERS
pub(super) fn show_args(name: &str) -> Option<ShowArgs> {
    Some(match name {
        "AGGREGATES" => show("AGGREGATES"),
        "CDC EXTRACTOR POOL" => show("CDC EXTRACTOR POOL"),
        "CREATE AGGREGATE" => show_of("CREATE AGGREGATE", ""),
        "CREATE PIPELINE" => show_of("CREATE PIPELINE", ""),
        "CREATE PROJECTION" => show_of("CREATE PROJECTION", ""),
        "DATABASE STATUS" => show("DATABASE STATUS"),
        "DISTRIBUTED_PLANCACHE STATUS" => show("DISTRIBUTED_PLANCACHE STATUS"),
        "FULLTEXT SERVICE METRICS LOCAL" => show("FULLTEXT SERVICE METRICS LOCAL"),
        "FULLTEXT SERVICE METRICS FOR NODE" => show_of("FULLTEXT SERVICE METRICS FOR NODE", ""),
        "FULLTEXT SERVICE STATUS" => show("FULLTEXT SERVICE STATUS"),
        "FUNCTIONS" => show("FUNCTIONS"),
        "GROUPS" => show("GROUPS"),
        "GROUPS FOR ROLE" => show_of("GROUPS FOR ROLE", ""),
        "GROUPS FOR USER" => show_of("GROUPS FOR USER", ""),
        "INDEXES" | "KEYS" => show_of("INDEX", "FROM"),
        "LINKS" => show_of("LINKS", "ON"),
        "LOAD ERRORS" => show("LOAD ERRORS"),
        "LOAD WARNINGS" => show("LOAD WARNINGS"),
        "PARTITIONS" => show_of("PARTITIONS", "ON"),
        "PIPELINES" => show("PIPELINES"),
        "PLAN" => show_of("PLAN", ""),
        "PLANCACHE" => show("PLANCACHE"),
        "PROCEDURES" => show("PROCEDURES"),
        "PROJECTIONS" => show_of("PROJECTIONS", "ON TABLE"),
        "REPLICATION STATUS" => show("REPLICATION STATUS"),
        "REPRODUCTION" => show("REPRODUCTION"),
        "RESOURCE POOLS" => show("RESOURCE POOLS"),
        "ROLES" => show("ROLES"),
        "ROLES FOR USER" => show_of("ROLES FOR USER", ""),
        "ROLES FOR GROUP" => show_of("ROLES FOR GROUP", ""),
        "STATUS EXTENDED" => show("STATUS EXTENDED"),
        "USERS" => show("USERS"),
        "USERS FOR ROLE" => show_of("USERS FOR ROLE", ""),
        "USERS FOR GROUP" => show_of("USERS FOR GROUP", ""),
        _ => return None,
    })
}

/// `seq_get(args, index)`.
fn arg(args: &[NodeId], index: usize) -> Value {
    args.get(index).copied().into()
}

/// A node with `keys[i]=seq_get(args, positions[i])`.
fn from_positions(
    p: &mut Parser,
    kind: Kind,
    args: &[NodeId],
    keys: &[(&'static str, usize)],
) -> NodeId {
    let pairs: Vec<_> = keys.iter().map(|&(key, i)| (key, arg(args, i))).collect();
    p.ast.create(kind, pairs)
}

// py: parsers/singlestore.py::cast_to_time6
fn cast_to_time6(p: &mut Parser, expression: Value) -> NodeId {
    let six = p.ast.number("6");
    let param = p.ast.create(Kind::DataTypeParam, [("this", six.into())]);
    let to = p.ast.create(
        Kind::DataType,
        [
            ("this", DType::TIME.into()),
            ("expressions", vec![param].into()),
        ],
    );
    p.ast
        .create(Kind::Cast, [("this", expression), ("to", to.into())])
}

/// `exp.TimeToStr(this=this, format=MySQL.format_time(exp.Literal.string(format)))`.
fn time_to_str(p: &mut Parser, this: Value, format: &str) -> Res<NodeId> {
    let format = p.ast.string(format);
    let format = mysql::mysql_format_time(p, Some(format))?;
    Ok(p.ast
        .create(Kind::TimeToStr, [("this", this), ("format", format)]))
}

/// `HOUR` and its siblings: a part of the time as an integer.
fn time_part(p: &mut Parser, args: &[NodeId], format: &str) -> Res<NodeId> {
    let time = cast_to_time6(p, arg(args, 0));
    let text = time_to_str(p, time.into(), format)?;
    helpers::cast(&mut p.ast, text, DType::INT)
}

/// `build_formatted_time(kind, "mysql")`, or for the parser's own dialect.
fn formatted(p: &mut Parser, args: &[NodeId], kind: Kind, mysql: bool) -> Res<NodeId> {
    let target = match mysql {
        true => Dialect::get_or_raise("mysql")?,
        false => p.dialect.clone(),
    };
    Ok(helpers::build_formatted_time(
        &mut p.ast, args, kind, &target, None,
    ))
}

fn json_path(
    p: &mut Parser,
    args: &[NodeId],
    kind: Kind,
    json_type: Option<&str>,
) -> Res<NodeId> {
    helpers::build_json_extract_path(&mut p.ast, args, kind, true, false, json_type)
}

fn array_contains(p: &mut Parser, args: &[NodeId], json_type: &str) -> Res<NodeId> {
    Ok(p.ast.create(
        Kind::JSONArrayContains,
        [
            ("this", arg(args, 1)),
            ("expression", arg(args, 0)),
            ("json_type", json_type.into()),
        ],
    ))
}

// py: parsers/singlestore.py::SingleStoreParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "TO_DATE" => |p, args| formatted(p, &args, Kind::TsOrDsToDate, false),
        "TO_TIMESTAMP" => |p, args| formatted(p, &args, Kind::StrToTime, false),
        "TO_CHAR" => |p, args| formatted(p, &args, Kind::ToChar, false),
        "STR_TO_DATE" => |p, args| formatted(p, &args, Kind::StrToDate, true),
        "DATE_FORMAT" => |p, args| formatted(p, &args, Kind::TimeToStr, true),
        "FROM_UNIXTIME" => |p, args| formatted(p, &args, Kind::UnixToTime, true),
        "TIME_FORMAT" => |p, args| {
            let time = cast_to_time6(p, arg(&args, 0));
            let format = mysql::mysql_format_time(p, args.get(1).copied())?;
            let pair = [("this", time.into()), ("format", format)];
            Ok(p.ast.create(Kind::TimeToStr, pair))
        },
        "HOUR" => |p, args| time_part(p, &args, "%k"),
        "MICROSECOND" => |p, args| time_part(p, &args, "%f"),
        "SECOND" => |p, args| time_part(p, &args, "%s"),
        "MINUTE" => |p, args| time_part(p, &args, "%i"),
        "MONTHNAME" => |p, args| time_to_str(p, arg(&args, 0), "%M"),
        "DAYNAME" => |p, args| time_to_str(p, arg(&args, 0), "%W"),
        "WEEKDAY" => |p, args| {
            let day = from_positions(p, Kind::DayOfWeek, &args, &[("this", 0)]);
            let five = p.ast.number("5");
            let pair = [("this", day.into()), ("expression", five.into())];
            let sum = p.ast.create(Kind::Add, pair);
            let paren = p.ast.create(Kind::Paren, [("this", sum.into())]);
            let seven = p.ast.number("7");
            let pair = [("this", paren.into()), ("expression", seven.into())];
            Ok(p.ast.create(Kind::Mod, pair))
        },
        "TIME_BUCKET" => |p, args| {
            let keys = [("this", 0), ("expression", 1), ("origin", 2)];
            Ok(from_positions(p, Kind::DateBin, &args, &keys))
        },
        "BSON_EXTRACT_BSON" => |p, args| json_path(p, &args, Kind::JSONBExtract, None),
        "BSON_EXTRACT_STRING" => {
            |p, args| json_path(p, &args, Kind::JSONBExtractScalar, Some("STRING"))
        }
        "BSON_EXTRACT_DOUBLE" => {
            |p, args| json_path(p, &args, Kind::JSONBExtractScalar, Some("DOUBLE"))
        }
        "BSON_EXTRACT_BIGINT" => {
            |p, args| json_path(p, &args, Kind::JSONBExtractScalar, Some("BIGINT"))
        }
        "JSON_EXTRACT_JSON" => |p, args| json_path(p, &args, Kind::JSONExtract, None),
        "JSON_EXTRACT_STRING" => {
            |p, args| json_path(p, &args, Kind::JSONExtractScalar, Some("STRING"))
        }
        "JSON_EXTRACT_DOUBLE" => {
            |p, args| json_path(p, &args, Kind::JSONExtractScalar, Some("DOUBLE"))
        }
        "JSON_EXTRACT_BIGINT" => {
            |p, args| json_path(p, &args, Kind::JSONExtractScalar, Some("BIGINT"))
        }
        "JSON_ARRAY_CONTAINS_STRING" => |p, args| array_contains(p, &args, "STRING"),
        "JSON_ARRAY_CONTAINS_DOUBLE" => |p, args| array_contains(p, &args, "DOUBLE"),
        "JSON_ARRAY_CONTAINS_JSON" => |p, args| array_contains(p, &args, "JSON"),
        "JSON_KEYS" => |p, args| {
            let rest = args.get(1..).unwrap_or(&[]).to_vec();
            let pair = [("this", arg(&args, 0)), ("expressions", rest.into())];
            Ok(p.ast.create(Kind::JSONKeys, pair))
        },
        "JSON_BUILD_ARRAY" => |p, args| {
            Ok(p.ast
                .create(Kind::JSONArray, [("expressions", args.into())]))
        },
        "JSON_BUILD_OBJECT" => |p, args| {
            Ok(p.ast
                .create(Kind::JSONObject, [("expressions", args.into())]))
        },
        "TIMESTAMPDIFF" => |p, args| {
            let keys = [("this", 2), ("expression", 1), ("unit", 0)];
            Ok(from_positions(p, Kind::TimestampDiff, &args, &keys))
        },
        "APPROX_PERCENTILE" => |p, args| {
            let keys = [("this", 0), ("quantile", 1), ("error_tolerance", 2)];
            Ok(from_positions(p, Kind::ApproxQuantile, &args, &keys))
        },
        "REGEXP_MATCH" => |p, args| {
            let keys = [("this", 0), ("expression", 1), ("parameters", 2)];
            Ok(from_positions(p, Kind::RegexpExtractAll, &args, &keys))
        },
        "REGEXP_SUBSTR" => |p, args| {
            let keys = [
                ("this", 0),
                ("expression", 1),
                ("position", 2),
                ("occurrence", 3),
                ("parameters", 4),
            ];
            Ok(from_positions(p, Kind::RegexpExtract, &args, &keys))
        },
        "REDUCE" => |p, args| {
            let keys = [("initial", 0), ("this", 1), ("merge", 2)];
            Ok(from_positions(p, Kind::Reduce, &args, &keys))
        },
        _ => return None,
    })
}

// py: parsers/singlestore.py::SingleStoreParser.COLUMN_OPERATORS
fn column_operator(token: TokenType) -> Option<ColumnOperatorFn> {
    Some(match token {
        TokenType::COLON_GT => |p, this, to| cast_operator(p, Kind::Cast, this, to),
        TokenType::NCOLON_GT => |p, this, to| cast_operator(p, Kind::TryCast, this, to),
        TokenType::DCOLON => |p, this, path| path_operator(p, this, path, Kind::JSONExtract, None),
        TokenType::DCOLONDOLLAR => |p, this, path| {
            path_operator(p, this, path, Kind::JSONExtractScalar, Some("STRING"))
        },
        TokenType::DCOLONPERCENT => |p, this, path| {
            path_operator(p, this, path, Kind::JSONExtractScalar, Some("DOUBLE"))
        },
        TokenType::DCOLONQMARK => |p, this, path| {
            let name = path.map(|path| p.ast.name(path).to_owned());
            p.expression(
                Kind::JSONExists,
                [
                    ("this", this.into()),
                    ("path", name.into()),
                    ("from_dcolonqmark", true.into()),
                ],
            )
            .map(Some)
        },
        _ => return None,
    })
}

fn cast_operator(p: &mut Parser, kind: Kind, this: Option<NodeId>, to: Option<NodeId>) -> Res {
    p.expression(kind, [("this", this.into()), ("to", to.into())])
        .map(Some)
}

fn path_operator(
    p: &mut Parser,
    this: Option<NodeId>,
    path: Option<NodeId>,
    kind: Kind,
    json_type: Option<&str>,
) -> Res {
    let name = path.map_or_else(String::new, |path| p.ast.name(path).to_owned());
    let name = p.ast.string(&name);
    let args: Vec<NodeId> = this.into_iter().chain([name]).collect();
    json_path(p, &args, kind, json_type).map(Some)
}
