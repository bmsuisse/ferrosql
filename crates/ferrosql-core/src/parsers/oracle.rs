//! Port of `sqlglot/parsers/oracle.py`.

use super::{FunctionFn, Key, ModifierFn, ParseFn, ParserPort, Table};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::expressions::Name;
use crate::parser::query::TableArgs;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &[
        "_parse_column_ops",
        "_parse_connect_with_prior",
        "_parse_hint_function_call",
        "_parse_insert_table",
        "_parse_into",
        "_match_recognize_binds_to_join",
    ],
    hooks,
    parser,
    function,
    modifier,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.primary.parse_column_ops = parse_column_ops;
    hooks.query.parse_connect_with_prior = |p| p.parse_assignment();
    hooks.query.parse_hint_function_call = parse_hint_function_call;
    hooks.query.parse_into_clause = parse_into;
    hooks.dml.parse_insert_table = parse_insert_table;
    hooks.expr.parse_type_literal = parse_type_literal;
    hooks.query.match_recognize_binds_to_join = match_recognize_binds_to_join;
}

const STORAGE_OPTIONS: [&str; 11] = [
    "INITIAL",
    "NEXT",
    "MINEXTENTS",
    "MAXEXTENTS",
    "MAXSIZE",
    "PCTINCREASE",
    "FREELISTS",
    "FREELIST",
    "BUFFER_POOL",
    "FLASH_CACHE",
    "CELL_FLASH_CACHE",
];

// py: parsers/oracle.py::OracleParser.NO_PAREN_FUNCTION_PARSERS
// py: parsers/oracle.py::OracleParser.FUNCTION_PARSERS
// py: parsers/oracle.py::OracleParser.PROPERTY_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::NoParenFunction, Key::Str("NEXT")) => crate::parsers::tsql::parse_next_value_for,
        (Table::NoParenFunction, Key::Str("PRIOR")) => |p| {
            let this = p.parse_bitwise()?;
            p.expression(Kind::Prior, [("this", this.into())]).map(Some)
        },
        (Table::NoParenFunction, Key::Str("SYSDATE")) => |p| {
            p.expression(Kind::CurrentTimestamp, [("sysdate", true.into())])
                .map(Some)
        },
        (Table::NoParenFunction, Key::Str("UID")) => {
            |p| p.expression(Kind::CurrentUserId, []).map(Some)
        }
        (Table::NoParenFunction, Key::Str("USER")) => {
            |p| p.expression(Kind::CurrentUser, []).map(Some)
        }
        (Table::NoParenFunction, Key::Str("DBMS_RANDOM")) => parse_dbms_random,
        (Table::FunctionParser, Key::Str("JSON_ARRAY")) => parse_oracle_json_array,
        (Table::FunctionParser, Key::Str("JSON_ARRAYAGG")) => parse_oracle_json_arrayagg,
        (Table::FunctionParser, Key::Str("JSON_EXISTS")) => parse_json_exists,
        (Table::FunctionParser, Key::Str("JSON_VALUE")) => |p| p.parse_json_value(true),
        (Table::FunctionParser, Key::Str("LISTAGG")) => |p| p.parse_string_agg(),
        (Table::FunctionParser, Key::Str("TO_NUMBER")) => parse_to_number,
        (Table::Property, Key::Str("GLOBAL")) => |p| parse_temporary(p, "GLOBAL"),
        (Table::Property, Key::Str("PRIVATE")) => |p| parse_temporary(p, "PRIVATE"),
        (Table::Property, Key::Str("FORCE")) => {
            |p| p.expression(Kind::ForceProperty, []).map(Some)
        }
        (Table::Property, Key::Str("TABLESPACE")) => |p| {
            let this = p.parse_id_var_default()?;
            p.expression(Kind::TableSpaceProperty, [("this", this.into())])
                .map(Some)
        },
        (Table::Property, Key::Str("PCTFREE" | "PCTUSED" | "INITRANS" | "MAXTRANS")) => {
            parse_physical_property
        }
        (Table::Property, Key::Str("LOGGING" | "NOLOGGING")) => |p| {
            let name = p.prev_upper();
            p.expression(Kind::PhysicalProperty, [("this", name.into())])
                .map(Some)
        },
        (Table::Property, Key::Str("STORAGE")) => parse_storage,
        _ => return None,
    })
}

// py: parsers/oracle.py::OracleParser.QUERY_MODIFIER_PARSERS
fn modifier(token: TokenType) -> Option<ModifierFn> {
    Some(match token {
        TokenType::ORDER_SIBLINGS_BY => {
            |p| Ok(("order", p.parse_order(None, false, true)?.into()))
        }
        TokenType::WITH => |p| {
            let options: Vec<NodeId> = parse_query_restrictions(p)?.into_iter().collect();
            Ok(("options", options.into()))
        },
        _ => return None,
    })
}

fn arg(args: &[NodeId], index: usize) -> Value {
    args.get(index).copied().into()
}

// py: parsers/oracle.py::_build_str_to_time
fn build_str_to_time(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    let node = helpers::build_formatted_time(&mut p.ast, args, kind, &p.dialect, None);
    p.ast.set(node, "nlsparam", arg(args, 2));
    node
}

// py: parsers/oracle.py::OracleParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "ADD_MONTHS" => |p, args| {
            let pairs = [
                ("this", arg(&args, 0)),
                ("expression", arg(&args, 1)),
                ("preserve_end_of_month", true.into()),
            ];
            Ok(p.ast.create(Kind::AddMonths, pairs))
        },
        "CONVERT" => |p, args| {
            let args = args.into_iter().map(Value::Node).collect();
            Ok(p.ast.from_arg_list(Kind::ConvertToCharset, args))
        },
        "L2_DISTANCE" => |p, args| {
            let args = args.into_iter().map(Value::Node).collect();
            Ok(p.ast.from_arg_list(Kind::EuclideanDistance, args))
        },
        "NVL" => |p, args| {
            let rest: Vec<NodeId> = args.iter().skip(1).copied().collect();
            let pairs = [
                ("this", arg(&args, 0)),
                ("expressions", rest.into()),
                ("is_nvl", true.into()),
            ];
            Ok(p.ast.create(Kind::Coalesce, pairs))
        },
        "SQUARE" => |p, args| {
            let two = p.ast.number("2");
            let pairs = [("this", arg(&args, 0)), ("expression", two.into())];
            Ok(p.ast.create(Kind::Pow, pairs))
        },
        "TO_CHAR" => |p, args| {
            helpers::build_timetostr_or_tochar(
                &mut p.ast, &args, &p.dialect,
            )
        },
        // py: parsers/oracle.py::_build_to_timestamp
        "TO_TIMESTAMP" => |p, args| {
            if args.len() == 1 {
                return Ok(helpers::anonymous(&mut p.ast, "TO_TIMESTAMP", args.into()));
            }
            Ok(build_str_to_time(p, &args, Kind::StrToTime))
        },
        "TO_DATE" => |p, args| Ok(build_str_to_time(p, &args, Kind::StrToDate)),
        "TRUNC" => |p, args| {
            helpers::build_formatted_trunc(
                &mut p.ast, &args, &p.dialect,
            )
        },
        "VARIANCE" => |p, args| {
            let pairs = [
                ("this", arg(&args, 0)),
                ("single_value_returns_zero", true.into()),
            ];
            Ok(p.ast.create(Kind::Variance, pairs))
        },
        _ => return None,
    })
}

fn parse_temporary(p: &mut Parser, this: &str) -> Res {
    if !p.match_text_seq(&["TEMPORARY"]) {
        return Ok(None);
    }
    p.expression(Kind::TemporaryProperty, [("this", this.into())])
        .map(Some)
}

// py: parsers/oracle.py::OracleParser._parse_physical_property
fn parse_physical_property(p: &mut Parser) -> Res {
    let name = p.prev_upper();
    let value = p.parse_number()?;
    if value.is_none() {
        p.raise_error(&format!("Expected value for {name}"))?;
    }
    let pairs = [("this", name.into()), ("value", value.into())];
    p.expression(Kind::PhysicalProperty, pairs).map(Some)
}

fn parse_storage_options(p: &mut Parser) -> Res<Vec<NodeId>> {
    let mut options = Vec::new();
    while p.match_texts(&STORAGE_OPTIONS) {
        let mut name = p.prev_upper();
        if name == "FREELIST" {
            if !p.match_text_seq(&["GROUPS"]) {
                p.raise_error("Expected GROUPS after FREELIST")?;
            }
            name = "FREELIST GROUPS".to_owned();
        }

        let value = if matches!(
            name.as_str(),
            "BUFFER_POOL" | "FLASH_CACHE" | "CELL_FLASH_CACHE"
        ) {
            let other = match name.as_str() {
                "BUFFER_POOL" => "RECYCLE",
                _ => "NONE",
            };
            let choices: [(&str, &[&str]); 3] = [("KEEP", &[]), ("DEFAULT", &[]), (other, &[])];
            p.parse_var_from_options(&choices, true)?
        } else if matches!(name.as_str(), "MAXEXTENTS" | "MAXSIZE")
            && p.match_text_seq(&["UNLIMITED"])
        {
            Some(p.ast.var(Name::Str("UNLIMITED"))?)
        } else {
            let mut value = p.parse_number()?;
            if let Some(number) = value
                && matches!(name.as_str(), "INITIAL" | "NEXT" | "MAXSIZE")
                && p.match_texts(&["K", "M", "G", "T", "P", "E"])
            {
                let text = format!("{}{}", p.ast.name(number), p.prev_upper());
                value = Some(p.ast.var(Name::Str(&text))?);
            }
            value
        };
        if value.is_none() {
            p.raise_error(&format!("Expected value for {name}"))?;
        }
        let pairs = [("this", name.into()), ("value", value.into())];
        options.push(p.expression(Kind::PhysicalProperty, pairs)?);
    }
    Ok(options)
}

// py: parsers/oracle.py::OracleParser._parse_storage
fn parse_storage(p: &mut Parser) -> Res {
    let options = p.parse_wrapped(false, parse_storage_options)?;
    p.expression(Kind::StorageProperty, [("expressions", options.into())])
        .map(Some)
}

// py: parsers/oracle.py::OracleParser._parse_to_number
fn parse_to_number(p: &mut Parser) -> Res {
    let this = p.parse_bitwise()?;
    let mut default = None;
    if p.match_(TokenType::DEFAULT) {
        default = p.parse_bitwise()?;
        p.match_text_seq(&["ON", "CONVERSION", "ERROR"]);
    }
    let (mut format, mut nlsparam) = (None, None);
    if p.match_(TokenType::COMMA) {
        format = p.parse_bitwise()?;
        if p.match_(TokenType::COMMA) {
            nlsparam = p.parse_bitwise()?;
        }
    }
    let pairs = [
        ("this", this.into()),
        ("format", format.into()),
        ("nlsparam", nlsparam.into()),
        ("default", default.into()),
    ];
    p.expression(Kind::ToNumber, pairs).map(Some)
}

// py: parsers/oracle.py::OracleParser._parse_dbms_random
fn parse_dbms_random(p: &mut Parser) -> Res {
    if p.match_text_seq(&[".", "VALUE"]) {
        let (mut lower, mut upper) = (None, None);
        if p.peek(TokenType::L_PAREN) {
            let bounds = p.parse_wrapped_csv(false, Parser::parse_bitwise)?;
            if let [a, b] = bounds[..] {
                (lower, upper) = (Some(a), Some(b));
            }
        }
        let pairs = [("lower", lower.into()), ("upper", upper.into())];
        return Ok(Some(p.ast.create(Kind::Rand, pairs)));
    }
    p.retreat(p.index - 1);
    Ok(None)
}

// py: parsers/oracle.py::OracleParser._parse_oracle_json_array
fn parse_oracle_json_array(p: &mut Parser) -> Res {
    let expressions = p.parse_csv(|p| {
        let this = p.parse_bitwise()?;
        p.parse_format_json(this)
    })?;
    parse_json_array(p, Kind::JSONArray, [("expressions", expressions.into())])
}

// py: parsers/oracle.py::OracleParser._parse_oracle_json_arrayagg
fn parse_oracle_json_arrayagg(p: &mut Parser) -> Res {
    let this = p.parse_bitwise()?;
    let this = p.parse_format_json(this)?;
    let order = p.parse_order(None, false, true)?;
    let args = [("this", this.into()), ("order", order.into())];
    parse_json_array(p, Kind::JSONArrayAgg, args)
}

// py: parsers/oracle.py::OracleParser._parse_json_array
fn parse_json_array<const N: usize>(
    p: &mut Parser,
    kind: Kind,
    args: [(&'static str, Value); N],
) -> Res {
    let null_handling = p.parse_on_handling("NULL", &["NULL", "ABSENT"])?;
    let return_type = match p.match_text_seq(&["RETURNING"]) {
        true => Value::from(p.parse_type(true, false)?),
        false => false.into(),
    };
    let strict = p.match_text_seq(&["STRICT"]);
    let node = p.ast.create(
        kind,
        [
            ("null_handling", null_handling),
            ("return_type", return_type),
            ("strict", strict.into()),
        ],
    );
    p.ast.init(node, args);
    p.finish(node, Vec::new()).map(Some)
}

// py: parsers/oracle.py::OracleParser._parse_hint_function_call
fn parse_hint_function_call(p: &mut Parser) -> Res {
    if !p.has_curr() || !p.has_next() || p.next_type() != TokenType::L_PAREN {
        return Ok(None);
    }
    let name = p.curr().text.clone();
    p.advance_by(2);
    // py: parsers/oracle.py::OracleParser._parse_hint_args
    let mut args = Vec::new();
    while let Some(arg) = p.parse_var(false, None, false)? {
        args.push(arg);
    }
    let pairs = [("this", name.into()), ("expressions", args.into())];
    let this = p.expression(Kind::Anonymous, pairs)?;
    p.match_r_paren(Some(this))?;
    Ok(Some(this))
}

// py: parsers/oracle.py::OracleParser._parse_query_restrictions
fn parse_query_restrictions(p: &mut Parser) -> Res {
    let read_only: &[&str] = &["READ", "ONLY"];
    let check_option: &[&str] = &["CHECK", "OPTION"];
    let restrictions = [read_only, check_option];
    let options: [(&str, &[&[&str]]); 1] = [("WITH", &restrictions)];
    let Some(kind) = p.parse_var_from_options(&options, false)? else {
        return Ok(None);
    };
    let constraint = match p.match_(TokenType::CONSTRAINT) {
        true => Value::from(p.parse_field(false, None, false)?),
        false => false.into(),
    };
    let pairs = [("this", kind.into()), ("expression", constraint)];
    p.expression(Kind::QueryOption, pairs).map(Some)
}

// py: parsers/oracle.py::OracleParser._parse_json_exists
fn parse_json_exists(p: &mut Parser) -> Res {
    let this = p.parse_bitwise()?;
    let this = p.parse_format_json(this)?;
    p.match_(TokenType::COMMA);
    let path = p.parse_bitwise()?;
    let path = p.to_json_path(path)?;
    let passing = match p.match_text_seq(&["PASSING"]) {
        true => Value::from(p.parse_csv(|p| {
            let this = p.parse_bitwise()?;
            p.parse_alias(this, false)
        })?),
        false => false.into(),
    };
    let on_condition = p.parse_on_condition()?;
    let pairs = [
        ("this", this.into()),
        ("path", path.into()),
        ("passing", passing),
        ("on_condition", on_condition.into()),
    ];
    p.expression(Kind::JSONExists, pairs).map(Some)
}

// py: parsers/oracle.py::OracleParser._parse_into
fn parse_into(p: &mut Parser) -> Res {
    let bulk_collect = p.match_(TokenType::BULK_COLLECT_INTO);
    if !bulk_collect && !p.match_(TokenType::INTO) {
        return Ok(None);
    }
    let index = p.index;
    let expressions = p.parse_expressions()?;
    if expressions.len() == 1 {
        p.retreat(index);
        p.match_(TokenType::TABLE);
        let this = p.parse_table(TableArgs {
            schema: true,
            ..Default::default()
        })?;
        let pairs = [
            ("this", this.into()),
            ("bulk_collect", bulk_collect.into()),
        ];
        return p.expression(Kind::Into, pairs).map(Some);
    }
    let pairs = [
        ("bulk_collect", bulk_collect.into()),
        ("expressions", expressions.into()),
    ];
    p.expression(Kind::Into, pairs).map(Some)
}

// py: parsers/oracle.py::OracleParser._parse_column_ops
fn parse_column_ops(p: &mut Parser, this: Option<NodeId>) -> Res {
    let this = p.parse_column_ops_base(this)?;
    let Some(node) = this else {
        return Ok(None);
    };
    let index = p.index;
    let span = p.try_parse(false, Option::is_some, |p| p.parse_interval_span(node, true))?;
    if let Some(span) = span
        && p.ast
            .child(span, "unit")
            .is_some_and(|unit| p.ast.is(unit, Kind::IntervalSpan))
    {
        return Ok(Some(span));
    }
    p.retreat(index);
    Ok(this)
}

// py: parsers/oracle.py::OracleParser._parse_insert_table
fn parse_insert_table(p: &mut Parser) -> Res {
    // Oracle does not use AS for INSERT INTO alias
    let this = p.parse_table_parts(true, false, false)?;
    let Some(table) = this.filter(|&t| p.ast.is(t, Kind::Table)) else {
        return Ok(this);
    };
    let partition = p.parse_partition()?;
    p.ast.set(table, "partition", partition);
    if let Some(name) = p.parse_id_var(false, None)? {
        let alias = p.ast.create(Kind::TableAlias, [("this", name.into())]);
        p.ast.set(table, "alias", alias);
    }
    // Now parse the schema (column list) if present
    p.parse_schema(this)
}

// py: parsers/oracle.py::OracleParser.TYPE_LITERAL_PARSERS
fn parse_type_literal(p: &mut Parser, dtype: DType, this: Option<NodeId>, data_type: NodeId) -> Res {
    let Some(literal) = this else {
        return p.parse_type_literal_base(dtype, this, data_type);
    };
    match dtype {
        DType::DATE => p
            .expression(Kind::DateStrToDate, [("this", literal.into())])
            .map(Some),
        // https://docs.oracle.com/en/database/oracle/oracle-database/19/refrn/NLS_TIMESTAMP_FORMAT.html
        DType::TIMESTAMP => {
            let format = p.ast.string("%Y-%m-%d %H:%M:%S.%f");
            Ok(Some(build_str_to_time(p, &[literal, format], Kind::StrToTime)))
        }
        _ => p.parse_type_literal_base(dtype, this, data_type),
    }
}

// py: parsers/oracle.py::OracleParser._match_recognize_binds_to_join
fn match_recognize_binds_to_join(p: &mut Parser, join: NodeId) -> bool {
    !p.ast.get(join, "on").truthy()
        && !p.ast.get(join, "using").truthy()
        && p.match_recognize_binds_to_join_base(join)
}
