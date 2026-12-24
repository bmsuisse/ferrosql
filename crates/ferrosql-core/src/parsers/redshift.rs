//! Port of `sqlglot/parsers/redshift.py`.

use super::postgres::parse_date_part;
use super::{FunctionFn, Key, ParseFn, ParserPort, Table};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::expressions::Name;
use crate::parser::query::TableArgs;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &["_parse_convert", "_parse_projections", "_parse_table"],
    hooks,
    parser,
    function,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.query.parse_table = parse_table;
    hooks.functions.parse_convert = parse_convert;
    hooks.statement.parse_projections = parse_projections;
}

// py: parsers/redshift.py::RedshiftParser.NO_PAREN_FUNCTION_PARSERS
// py: parsers/redshift.py::RedshiftParser.FUNCTION_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    let Key::Str(name) = key else {
        return None;
    };
    Some(match (table, name) {
        (Table::NoParenFunction, "APPROXIMATE") => parse_approximate_count,
        (Table::NoParenFunction, "SYSDATE") => |p| {
            p.expression(Kind::CurrentTimestamp, [("sysdate", true.into())])
                .map(Some)
        },
        (Table::FunctionParser, "LISTAGG") => |p| p.parse_string_agg(),
        (Table::FunctionParser, "DATE_PART") => |p| {
            // Quoted "date_part" takes an expression, like PGDATE_PART.
            let part = match p.token(p.index - 2).token_type {
                TokenType::IDENTIFIER => p.parse_assignment()?,
                _ => p.parse_var_or_string(true)?,
            };
            parse_date_part(p, part)
        },
        (Table::FunctionParser, "PGDATE_PART") => |p| {
            let part = p.parse_assignment()?;
            parse_date_part(p, part)
        },
        (Table::FunctionParser, "OBJECT_TRANSFORM") => parse_object_transform,
        _ => return None,
    })
}

fn arg(args: &[NodeId], index: usize) -> Value {
    args.get(index).copied().into()
}

// py: parsers/redshift.py::_build_date_delta
fn build_date_delta(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    let mapping = p.dialect.date_part_mapping;
    let unit = args
        .first()
        .map(|&part| helpers::map_date_part(&mut p.ast, part, mapping));
    let pairs = [
        ("this", arg(args, 2)),
        ("expression", arg(args, 1)),
        ("unit", unit.into()),
    ];
    let node = p.ast.create(kind, pairs);
    if kind == Kind::TsOrDsAdd {
        let timestamp = p.ast.data_type(DType::TIMESTAMP);
        p.ast.set(node, "return_type", timestamp);
    }
    node
}

// py: parsers/redshift.py::RedshiftParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "ADD_MONTHS" => |p, args| {
            let unit = p.ast.var(Name::Str("month"))?;
            let timestamp = p.ast.data_type(DType::TIMESTAMP);
            let pairs = [
                ("this", arg(&args, 0)),
                ("expression", arg(&args, 1)),
                ("unit", unit.into()),
                ("return_type", timestamp.into()),
            ];
            Ok(p.ast.create(Kind::TsOrDsAdd, pairs))
        },
        // py: parser.py::build_convert_timezone
        "CONVERT_TIMEZONE" => |p, args| {
            Ok(match args.len() {
                2 => {
                    let source = p.ast.string("UTC");
                    let pairs = [
                        ("source_tz", source.into()),
                        ("target_tz", arg(&args, 0)),
                        ("timestamp", arg(&args, 1)),
                    ];
                    p.ast.create(Kind::ConvertTimezone, pairs)
                }
                _ => {
                    let args = args.into_iter().map(Value::Node).collect();
                    p.ast.from_arg_list(Kind::ConvertTimezone, args)
                }
            })
        },
        "DATEADD" | "DATE_ADD" => |p, args| Ok(build_date_delta(p, Kind::TsOrDsAdd, &args)),
        "DATEDIFF" | "DATE_DIFF" => |p, args| Ok(build_date_delta(p, Kind::TsOrDsDiff, &args)),
        "REGEXP_SUBSTR" => |p, args| {
            let pairs = [
                ("this", arg(&args, 0)),
                ("expression", arg(&args, 1)),
                ("position", arg(&args, 2)),
                ("occurrence", arg(&args, 3)),
                ("parameters", arg(&args, 4)),
            ];
            Ok(p.ast.create(Kind::RegexpExtract, pairs))
        },
        "SPLIT_TO_ARRAY" => |p, args| {
            let separator = match args.get(1) {
                Some(&separator) => separator,
                None => p.ast.string(","),
            };
            let pairs = [("this", arg(&args, 0)), ("expression", separator.into())];
            Ok(p.ast.create(Kind::StringToArray, pairs))
        },
        "ARRAY_CONTAINS" => |p, args| {
            let pairs = [
                ("this", arg(&args, 0)),
                ("expression", arg(&args, 1)),
                ("check_null", arg(&args, 2)),
            ];
            Ok(p.ast.create(Kind::ArrayContains, pairs))
        },
        _ => return None,
    })
}

// py: parsers/redshift.py::RedshiftParser._parse_table
fn parse_table(p: &mut Parser, args: TableArgs) -> Res {
    // Redshift supports UNPIVOTing SUPER objects, e.g. `UNPIVOT foo.obj[0] AS val AT attr`
    let unpivot = p.match_(TokenType::UNPIVOT);
    let table = p.parse_table_base(TableArgs {
        parse_partition: false,
        consume_pipe: false,
        ..args
    })?;
    if !unpivot {
        return Ok(table);
    }
    let pairs = [("this", table.into()), ("unpivot", true.into())];
    p.expression(Kind::Pivot, pairs).map(Some)
}

// py: parsers/redshift.py::RedshiftParser._parse_convert
fn parse_convert(p: &mut Parser, _strict: bool, safe: Option<bool>) -> Res {
    let to = p.parse_types(false, false, true, false)?;
    p.match_(TokenType::COMMA);
    let this = p.parse_bitwise()?;
    let pairs = [("this", this.into()), ("to", to.into()), ("safe", safe.into())];
    p.expression(Kind::Cast, pairs).map(Some)
}

// py: parsers/redshift.py::RedshiftParser._parse_object_transform
fn parse_object_transform(p: &mut Parser) -> Res {
    let this = p.parse_column()?;
    let keep = match p.match_(TokenType::KEEP) {
        true => p.parse_csv(|p| p.parse_primary())?,
        false => Vec::new(),
    };
    let set = match p.match_(TokenType::SET) {
        true => p.parse_csv(|p| p.parse_expression())?,
        false => Vec::new(),
    };
    let pairs = [
        ("this", this.into()),
        ("keep", keep.into()),
        ("set_", set.into()),
    ];
    p.expression(Kind::ObjectTransform, pairs).map(Some)
}

// py: parsers/redshift.py::RedshiftParser._parse_approximate_count
fn parse_approximate_count(p: &mut Parser) -> Res {
    let index = p.index - 1;
    if let Some(func) = p.parse_function_default()?
        && let Some(this) = p.ast.child(func, "this")
    {
        if p.ast.is(func, Kind::Count) && p.ast.is(this, Kind::Distinct) {
            let first = helpers::nodes(&p.ast, this, "expressions").first().copied();
            return p
                .expression(Kind::ApproxDistinct, [("this", first.into())])
                .map(Some);
        }
        if p.ast.is(func, Kind::WithinGroup)
            && p.ast.is(this, Kind::PercentileDisc)
            && let Some(order) = p.ast.child(func, "expression")
        {
            let ordered = helpers::nodes(&p.ast, order, "expressions").first().copied();
            let value = ordered.and_then(|ordered| p.ast.child(ordered, "this"));
            let quantile = p.ast.get(this, "this").clone();
            let pairs = [("this", value.into()), ("quantile", quantile)];
            return p.expression(Kind::ApproxQuantile, pairs).map(Some);
        }
    }
    p.retreat(index);
    Ok(None)
}

// py: parsers/redshift.py::RedshiftParser._parse_projections
fn parse_projections(p: &mut Parser) -> Res<(Vec<NodeId>, Option<Vec<NodeId>>)> {
    let (mut projections, _) = p.parse_projections_base()?;
    if p.prev_upper() == "EXCLUDE" && p.has_curr() {
        p.retreat(p.index - 1);
    }
    // EXCLUDE always comes at the end of the projection list and applies to it as a whole
    let exclude = match p.match_text_seq(&["EXCLUDE"]) {
        true => p.parse_wrapped_csv(true, |p| p.parse_expression())?,
        false => Vec::new(),
    };
    if !exclude.is_empty()
        && let Some(last) = projections.last_mut()
        && p.ast.is(*last, Kind::Alias)
        && p.ast.alias(*last).to_uppercase() == "EXCLUDE"
        && let Some(this) = p.ast.child(*last, "this")
    {
        p.ast.pop(this);
        *last = this;
    }
    Ok((projections, Some(exclude)))
}
