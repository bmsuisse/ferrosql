//! Port of `sqlglot/parsers/duckdb.py`, with `DuckDB.to_json_path` of the dialect.

use super::{FunctionFn, Key, ParseFn, ParserPort, RangeFn, Table};
use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::{Dialect, TokenSet, helpers};
use crate::generator::{Generator, GeneratorOptions};
use crate::helper::is_int;
use crate::parser::query::TableArgs;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &[
        "_parse_bracket",
        "_parse_bracket_key_value",
        "_parse_expression",
        "_parse_function_properties",
        "_parse_join",
        "_parse_lambda",
        "_parse_primary",
        "_parse_property",
        "_parse_struct_types",
        "_parse_table",
        "_parse_table_alias",
        "_parse_table_sample",
        "_parse_trigger_execute",
        "_pivot_column_names",
    ],
    hooks,
    parser,
    function,
    range,
    column_operator: |token| (crate::parser::port::PORT.column_operator)(token),
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.ddl.parse_function_properties = parse_function_properties;
    hooks.ddl.parse_property = parse_property;
    hooks.ddl.parse_trigger_execute = parse_trigger_execute;
    hooks.expr.parse_expression = parse_expression;
    hooks.expr.parse_operator_entry = parse_operator_entry;
    hooks.functions.parse_lambda = parse_lambda;
    hooks.primary.parse_bracket = parse_bracket;
    hooks.primary.parse_bracket_key_value = parse_bracket_key_value;
    hooks.primary.parse_primary = parse_primary;
    hooks.query.parse_join = parse_join;
    hooks.query.parse_table = parse_table;
    hooks.query.parse_table_sample = parse_table_sample;
    hooks.query.pivot_column_names = pivot_column_names;
    hooks.statement.parse_table_alias = parse_table_alias;
    hooks.types.parse_struct_types = |p, _| p.parse_field_def();
}

// py: parsers/duckdb.py::DuckDBParser.STATEMENT_PARSERS
// py: parsers/duckdb.py::DuckDBParser.PLACEHOLDER_PARSERS
// py: parsers/duckdb.py::DuckDBParser.NO_PAREN_FUNCTION_PARSERS
// py: parsers/duckdb.py::DuckDBParser.FUNCTION_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::Statement, Key::Token(token)) => statement(token)?,
        (Table::Placeholder, Key::Token(TokenType::PARAMETER)) => parse_parameter,
        (Table::NoParenFunction, Key::Str("MAP")) => parse_map,
        (Table::NoParenFunction, Key::Str("@")) => |p| {
            let this = p.parse_bitwise()?;
            // Built without `self.expression`, so a missing operand is not reported
            Ok(Some(p.ast.create(Kind::Abs, [("this", this.into())])))
        },
        (Table::FunctionParser, Key::Str(name)) => function_parser(name)?,
        _ => return None,
    })
}

fn statement(token: TokenType) -> Option<ParseFn> {
    Some(match token {
        TokenType::ATTACH => |p| parse_attach_detach(p, true),
        TokenType::CONNECT => |p| {
            let mut this = p.parse_string()?;
            if this.is_none() {
                this = p.parse_id_var_default()?;
            }
            p.expression(Kind::ConnectTo, [("this", this.into())])
                .map(Some)
        },
        TokenType::DETACH => |p| parse_attach_detach(p, false),
        TokenType::DISCONNECT => |p| p.expression(Kind::Disconnect, []).map(Some),
        TokenType::FORCE => parse_force,
        TokenType::INSTALL => |p| parse_install(p, false),
        TokenType::SHOW => parse_show,
        _ => return None,
    })
}

fn function_parser(name: &str) -> Option<ParseFn> {
    Some(match name {
        "GROUP_CONCAT" | "LISTAGG" | "STRINGAGG" => |p| p.parse_string_agg(),
        "ARG_MAX_NULL" | "ARG_MIN_NULL" => |p| p.parse_distinct_arg_function(),
        "APPROX_QUANTILE" => |p| distinct_arg_function(p, Kind::ApproxQuantile).map(Some),
        "MAX" => |p| parse_min_max(p, Kind::Max, "Max"),
        "MIN" => |p| parse_min_max(p, Kind::Min, "Min"),
        "QUANTILE" => |p| distinct_arg_function(p, Kind::Quantile).map(Some),
        "QUANTILE_CONT" => |p| distinct_arg_function(p, Kind::PercentileCont).map(Some),
        "QUANTILE_DISC" => |p| distinct_arg_function(p, Kind::PercentileDisc).map(Some),
        _ => return None,
    })
}

// py: parser.py::Parser._parse_distinct_arg_function
fn distinct_arg_function(p: &mut Parser, kind: Kind) -> Res<NodeId> {
    let args = p.parse_distinct_args(0)?;
    Ok(p.ast
        .from_arg_list(kind, args.into_iter().map(Value::Node).collect()))
}

// py: parsers/duckdb.py::DuckDBParser._parse_min_max
fn parse_min_max(p: &mut Parser, kind: Kind, name: &str) -> Res {
    let node = distinct_arg_function(p, kind)?;
    if p.ast.expressions(node).len() > 1 {
        p.raise_error(&format!("Expected at most 2 arguments for {name}"))?;
    }
    let count = p.ast.expressions(node).first().cloned();
    p.ast.set(node, "count", count.unwrap_or(Value::None));
    p.ast.set(node, "expressions", Value::None);
    Ok(Some(node))
}

fn parse_parameter(p: &mut Parser) -> Res {
    let tokens = p.flags.id_var_tokens;
    if !p.match_(TokenType::NUMBER) && !p.match_set(&tokens) {
        return Ok(None);
    }
    let this: Value = match p.prev_type() {
        TokenType::IDENTIFIER => p.identifier_expression(Some(true))?.into(),
        _ => p.prev_text().into(),
    };
    p.expression(Kind::Placeholder, [("this", this)]).map(Some)
}

// py: parsers/duckdb.py::DuckDBParser.RANGE_PARSERS
// py: parsers/duckdb.py::DuckDBParser._parse_tilde
fn range(token: TokenType) -> Option<RangeFn> {
    Some(match token {
        // `~` matches anywhere in the string since DuckDB 2.0, and the whole string before it
        TokenType::TILDE => |p, this| {
            let kind = match p.dialect.version >= (2, 0, 0) {
                true => Kind::RegexpLike,
                false => Kind::RegexpFullMatch,
            };
            p.binary_range(kind, false, this)
        },
        _ => return None,
    })
}

// py: parsers/duckdb.py::DuckDBParser.FUNCTIONS
// py: parsers/duckdb.py::DuckDBParser.EXTRACT_FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "ARRAY_DISTINCT" | "LIST_DISTINCT" => |p, args| {
            let parts = [("this", arg(&args, 0)), ("check_null", false.into())];
            Ok(p.ast.create(Kind::ArrayDistinct, parts))
        },
        "ANY_VALUE" => |p, args| {
            let args = args.into_iter().map(Value::Node).collect();
            let value = p.ast.from_arg_list(Kind::AnyValue, args);
            Ok(p.ast
                .create(Kind::IgnoreNulls, [("this", value.into())]))
        },
        "ARG_MAX_NULL" => |p, args| Ok(arg_with_nulls(p, Kind::ArgMax, args)),
        "ARG_MIN_NULL" => |p, args| Ok(arg_with_nulls(p, Kind::ArgMin, args)),
        "ARRAY_PREPEND" | "LIST_PREPEND" => |p, args| {
            let parts = [("this", arg(&args, 1)), ("expression", arg(&args, 0))];
            Ok(p.ast.create(Kind::ArrayPrepend, parts))
        },
        "ARRAY_REVERSE_SORT" => |p, args| list_sort(p, "ARRAY_REVERSE_SORT", true, args),
        "ARRAY_SORT" => |p, args| list_sort(p, "ARRAY_SORT", false, args),
        "LIST_REVERSE_SORT" => |p, args| list_sort(p, "LIST_REVERSE_SORT", true, args),
        "LIST_SORT" => |p, args| list_sort(p, "LIST_SORT", false, args),
        "ARRAY_SLICE" | "LIST_SLICE" => |p, args| {
            Ok(p.ast.create(
                Kind::ArraySlice,
                [
                    ("this", arg(&args, 0)),
                    ("start", arg(&args, 1)),
                    ("end", arg(&args, 2)),
                    ("step", arg(&args, 3)),
                    ("is_length", false.into()),
                ],
            ))
        },
        "DATEDIFF" | "DATE_DIFF" => date_diff,
        "DATE_TRUNC" | "DATETRUNC" => date_trunc,
        "DAYOFWEEK" | "DOW" | "WEEKDAY" => {
            |p, args| Ok(helpers::build_dayofweek_zero_based(&mut p.ast, &args))
        }
        "DECODE" => |p, args| Ok(charset(p, Kind::Decode, &args)),
        "ENCODE" => |p, args| Ok(charset(p, Kind::Encode, &args)),
        "EPOCH_MS" => |p, args| Ok(unix_to_time(p, &args, "3")),
        "FORMAT" => |p, mut args| {
            let first = (!args.is_empty()).then(|| args.remove(0));
            Ok(p.ast.create(
                Kind::Format,
                [
                    ("this", first.into()),
                    ("expressions", args.into()),
                    ("is_fmt", true.into()),
                ],
            ))
        },
        "GENERATE_SERIES" => |p, args| Ok(generate_series(p, args, false)),
        "RANGE" => |p, args| Ok(generate_series(p, args, true)),
        "GET_BIT" => |p, args| {
            Ok(p.ast.create(
                Kind::Getbit,
                [
                    ("this", arg(&args, 0)),
                    ("expression", arg(&args, 1)),
                    ("zero_is_msb", true.into()),
                ],
            ))
        },
        "JSON_ARRAY" => |p, args| {
            Ok(p.ast
                .create(Kind::JSONArray, [("expressions", args.into())]))
        },
        "JSON_EXTRACT_PATH" => |p, args| {
            crate::parser::port::json_with_path(p, Kind::JSONExtract, args)
        },
        "JSON_EXTRACT_STRING" => |p, args| {
            crate::parser::port::json_with_path(p, Kind::JSONExtractScalar, args)
        },
        "LIST_CONCAT" => |p, mut args| {
            let first = (!args.is_empty()).then(|| args.remove(0));
            let propagates = p.dialect.array_funcs_propagates_nulls;
            Ok(p.ast.create(
                Kind::ArrayConcat,
                [
                    ("this", first.into()),
                    ("expressions", args.into()),
                    ("null_propagation", propagates.into()),
                ],
            ))
        },
        "LIST_VALUE" => |p, args| {
            let query = matches!(args.as_slice(), &[only] if p.ast.is(only, Kind::Query));
            Ok(p.ast.create(
                Kind::Array,
                [
                    ("expressions", args.into()),
                    ("value_constructor", query.into()),
                ],
            ))
        },
        "MAKE_TIMESTAMP" => |p, args| Ok(make_timestamp(p, &args)),
        "REGEXP_EXTRACT" => |p, args| Ok(regexp_extract(p, &args, Kind::RegexpExtract)),
        "REGEXP_EXTRACT_ALL" => |p, args| Ok(regexp_extract(p, &args, Kind::RegexpExtractAll)),
        "REGEXP_REPLACE" => |p, args| {
            Ok(p.ast.create(
                Kind::RegexpReplace,
                [
                    ("this", arg(&args, 0)),
                    ("expression", arg(&args, 1)),
                    ("replacement", arg(&args, 2)),
                    ("modifiers", arg(&args, 3)),
                    ("single_replace", true.into()),
                ],
            ))
        },
        "SHA256" => |p, args| {
            let length = p.ast.number("256");
            let parts = [("this", arg(&args, 0)), ("length", length.into())];
            Ok(p.ast.create(Kind::SHA2, parts))
        },
        "STRFTIME" => |p, args| Ok(formatted_time(p, &args, Kind::TimeToStr)),
        "STRPTIME" => |p, args| Ok(formatted_time(p, &args, Kind::StrToTime)),
        "XOR" => |p, args| {
            let parts = [("this", arg(&args, 0)), ("expression", arg(&args, 1))];
            Ok(p.ast.create(Kind::BitwiseXor, parts))
        },
        _ => return None,
    })
}

fn arg(args: &[NodeId], index: usize) -> Value {
    args.get(index).copied().into()
}

// py: parser.py::build_arg_max_or_min_with_nulls
fn arg_with_nulls(p: &mut Parser, kind: Kind, args: Vec<NodeId>) -> NodeId {
    let args = args.into_iter().map(Value::Node).collect();
    let node = p.ast.from_arg_list(kind, args);
    p.ast.set(node, "include_nulls", true);
    node
}

fn charset(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    let charset = p.ast.string("utf-8");
    let parts = [("this", arg(args, 0)), ("charset", charset.into())];
    p.ast.create(kind, parts)
}

/// `exp.UnixToTime(this=..., scale=10**scale)`.
fn unix_to_time(p: &mut Parser, args: &[NodeId], scale: &str) -> NodeId {
    let scale = p.ast.number(scale);
    let parts = [("this", arg(args, 0)), ("scale", scale.into())];
    p.ast.create(Kind::UnixToTime, parts)
}

fn regexp_extract(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    helpers::build_regexp_extract(&mut p.ast, args, kind, &p.dialect)
}

fn formatted_time(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    helpers::build_formatted_time(&mut p.ast, args, kind, &p.dialect, None)
}

// py: parsers/duckdb.py::_build_list_sort
fn list_sort(p: &mut Parser, name: &str, desc: bool, args: Vec<NodeId>) -> Res<NodeId> {
    let mut orders: Vec<NodeId> = args.iter().skip(1).copied().collect();
    if desc {
        orders.insert(0, p.ast.string("DESC"));
    }
    let order = list_sort_order_name(&p.ast, orders.first().copied(), "ASC");
    let nulls = list_sort_order_name(&p.ast, orders.get(1).copied(), "NULLS LAST");
    let valid = matches!(order.as_deref(), Some("ASC" | "DESC"))
        && matches!(nulls.as_deref(), Some("NULLS FIRST" | "NULLS LAST"));
    if !valid {
        let parts = [("this", name.into()), ("expressions", args.into())];
        return Ok(p.ast.create(Kind::Anonymous, parts));
    }
    let asc = (order.as_deref() == Some("DESC"))
        .then(|| p.ast.create(Kind::Boolean, [("this", false.into())]));
    let first = nulls.as_deref() == Some("NULLS FIRST");
    let nulls_first = p.ast.create(Kind::Boolean, [("this", first.into())]);
    Ok(p.ast.create(
        Kind::ArraySort,
        [
            ("this", arg(&args, 0)),
            ("asc", asc.into()),
            ("nulls_first", nulls_first.into()),
        ],
    ))
}

// py: parsers/duckdb.py::_list_sort_order_name
fn list_sort_order_name(ast: &Ast, order: Option<NodeId>, default: &str) -> Option<String> {
    match order {
        None => Some(default.to_owned()),
        Some(order) => ast.is_string(order).then(|| ast.name(order).to_uppercase()),
    }
}

/// `unit.name.upper()` of a `Literal` or `Var`.
fn unit_name(ast: &Ast, unit: Option<NodeId>) -> Option<String> {
    let unit = unit.filter(|&unit| ast.is_any(unit, &[Kind::Literal, Kind::Var]))?;
    Some(ast.name(unit).to_uppercase())
}

// py: parsers/duckdb.py::_build_date_trunc
fn date_trunc(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let trunc = helpers::date_trunc_to_time(&mut p.ast, &args);
    if let Some(unit) = p.ast.child(trunc, "unit")
        && p.ast.is_any(unit, &[Kind::Literal, Kind::Var])
    {
        let base = Dialect::get_or_raise("")?;
        let part = helpers::map_date_part(&mut p.ast, unit, &base);
        if p.ast.name(part).eq_ignore_ascii_case("CENTURY") {
            // DuckDB truncates centuries to multiples of 100, rather than years 1, 101, etc.
            p.ast.set(trunc, "century_from_zero", true);
        }
    }
    Ok(trunc)
}

// py: parsers/duckdb.py::_build_date_diff
fn date_diff(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    // DATE_DIFF counts the unit boundaries crossed, except for WEEK
    let boundary = unit_name(&p.ast, args.first().copied())
        .is_some_and(|name| !matches!(name.as_str(), "WEEK" | "WEEKS" | "W"));
    Ok(p.ast.create(
        Kind::DateDiff,
        [
            ("this", arg(&args, 2)),
            ("expression", arg(&args, 1)),
            ("unit", arg(&args, 0)),
            ("date_part_boundary", boundary.then_some(true).into()),
        ],
    ))
}

// py: parsers/duckdb.py::_build_generate_series
fn generate_series(p: &mut Parser, mut args: Vec<NodeId>, end_exclusive: bool) -> NodeId {
    if args.len() == 1 {
        // DuckDB uses 0 as a default for the series' start when it's omitted
        args.insert(0, p.ast.number("0"));
    }
    let args = args.into_iter().map(Value::Node).collect();
    let series = p.ast.from_arg_list(Kind::GenerateSeries, args);
    p.ast.set(series, "is_end_exclusive", end_exclusive);
    series
}

// py: parsers/duckdb.py::_build_make_timestamp
fn make_timestamp(p: &mut Parser, args: &[NodeId]) -> NodeId {
    if args.len() == 1 {
        return unix_to_time(p, args, "6");
    }
    p.ast.create(
        Kind::TimestampFromParts,
        [
            ("year", arg(args, 0)),
            ("month", arg(args, 1)),
            ("day", arg(args, 2)),
            ("hour", arg(args, 3)),
            ("min", arg(args, 4)),
            ("sec", arg(args, 5)),
        ],
    )
}

// py: parsers/duckdb.py::DuckDBParser.TYPE_CONVERTERS
pub(crate) fn convert_type(ast: &mut Ast, dtype: DType, node: NodeId) -> NodeId {
    match dtype {
        DType::DECIMAL => helpers::build_default_decimal_type(ast, node, Some(18), Some(3)),
        DType::TEXT => {
            ast.set(node, "expressions", Value::None);
            node
        }
        _ => node,
    }
}

// py: parsers/duckdb.py::DuckDBParser._parse_trigger_execute
fn parse_trigger_execute(p: &mut Parser) -> Res {
    let body = p.try_parse(false, |body: &Option<NodeId>| body.is_some(), |p| {
        p.parse_statement()
    })?;
    Ok(body.filter(|_| !p.has_curr()))
}

// py: parsers/duckdb.py::DuckDBParser._parse_property
fn parse_property(p: &mut Parser) -> Res<Vec<NodeId>> {
    if p.curr().text.eq_ignore_ascii_case("DEFER_BINDING")
        && p.match_any(&[TokenType::VAR, TokenType::IDENTIFIER])
    {
        let node = p.parse_property_assignment(Kind::DeferBindingProperty, &Default::default())?;
        return Ok(vec![node]);
    }
    p.parse_property_base()
}

// py: parsers/duckdb.py::DuckDBParser._parse_function_properties
fn parse_function_properties(p: &mut Parser) -> Res {
    if !p.match_(TokenType::TABLE) {
        return p.parse_function_properties_base();
    }
    let table = p.ast.var(crate::expressions::Name::Str("TABLE"))?;
    let schema = p.ast.create(Kind::Schema, [("this", table.into())]);
    let returns = p.ast.create(
        Kind::ReturnsProperty,
        [("this", schema.into()), ("is_table", true.into())],
    );
    let parts = [("expressions", vec![returns].into())];
    Ok(Some(p.ast.create(Kind::Properties, parts)))
}

// py: parsers/duckdb.py::DuckDBParser._parse_lambda
fn parse_lambda(p: &mut Parser, alias: bool) -> Res {
    let index = p.index;
    if !p.match_text_seq(&["LAMBDA"]) {
        return p.parse_lambda_base(alias);
    }
    let expressions = p.parse_csv(|p| p.parse_lambda_arg())?;
    if !p.match_(TokenType::COLON) {
        p.retreat(index);
        return Ok(None);
    }
    let body = p.parse_assignment()?;
    let this = p.replace_lambda(body, &expressions)?;
    p.expression(
        Kind::Lambda,
        [("this", this.into()), ("expressions", expressions.into())],
    )
    .map(Some)
}

// py: parsers/duckdb.py::DuckDBParser._parse_expression
fn parse_expression(p: &mut Parser) -> Res {
    // DuckDB supports prefix aliases, e.g. foo: 1
    if p.next_type() != TokenType::COLON {
        return p.parse_expression_base();
    }
    let tokens = p.flags.alias_tokens;
    let alias = p.parse_id_var(true, Some(tokens))?;
    p.match_(TokenType::COLON);
    let mut comments = p.prev_comments.clone();
    let this = p.parse_assignment()?;
    if let Some(this) = this {
        // Moves the comment next to the alias in `alias: expr /* comment */`
        comments.extend(p.ast.pop_comments(this));
    }
    let parts = [("this", this.into()), ("alias", alias.into())];
    let node = p.ast.create(Kind::Alias, parts);
    p.finish(node, comments).map(Some)
}

// py: parsers/duckdb.py::DuckDBParser._parse_table
fn parse_table(p: &mut Parser, args: TableArgs) -> Res {
    // DuckDB supports prefix aliases, e.g. FROM foo: bar
    let mut prefix = None;
    if p.next_type() == TokenType::COLON {
        let tokens = args.alias_tokens.unwrap_or(p.flags.table_alias_tokens);
        let alias = p.parse_table_alias(Some(tokens))?;
        p.match_(TokenType::COLON);
        prefix = alias.map(|alias| (alias, p.prev_comments.clone()));
    }
    let table = p.parse_table_base(TableArgs {
        consume_pipe: false,
        ..args
    })?;
    if let (Some(table), Some((alias, mut comments))) = (table, prefix) {
        // Moves the comment next to the alias in `alias: table /* comment */`
        comments.extend(p.ast.pop_comments(table));
        let mut all = p.ast.pop_comments(alias);
        all.extend(comments);
        p.ast.add_comments(alias, &all, false);
        p.ast.set(table, "alias", alias);
    }
    Ok(table)
}

// py: parsers/duckdb.py::DuckDBParser._parse_table_alias
fn parse_table_alias(p: &mut Parser, alias_tokens: Option<TokenSet>) -> Res {
    if (p.peek_text_seq(&["NEAREST"]) && p.next_type() == TokenType::NUMBER)
        || p.peek_text_seq(&["APPROX", "NEAREST"])
    {
        return Ok(None);
    }
    p.parse_table_alias_base(alias_tokens)
}

// py: parsers/duckdb.py::DuckDBParser._parse_join
fn parse_join(
    p: &mut Parser,
    mut skip_join_token: bool,
    parse_bracket: bool,
    alias_tokens: Option<TokenSet>,
) -> Res {
    let mut join_type = None;
    if p.match_text_seq(&["JOIN", "BY", "(", "TYPE"]) {
        join_type = p.parse_var(true, None, false)?;
        p.match_r_paren(None)?;
        skip_join_token = true;
    }
    let Some(join) = p.parse_join_base(skip_join_token, parse_bracket, alias_tokens)? else {
        return Ok(None);
    };

    if let Some(join_type) = join_type {
        let name = p.ast.name(join_type).to_uppercase();
        let mut parts: Vec<&str> = name.strip_suffix("_JOIN").unwrap_or(&name).split('_').collect();
        if let Some(&side @ ("LEFT" | "RIGHT" | "FULL")) = parts.first() {
            p.ast.set(join, "side", side);
            parts.remove(0);
        }
        let kind = parts.join(" ");
        p.ast
            .set(join, "kind", (!kind.is_empty()).then_some(kind));
    }

    let approximate = p.match_text_seq(&["APPROX", "NEAREST"]);
    if approximate || p.match_text_seq(&["NEAREST"]) {
        if p.ast.text(join, "kind").eq_ignore_ascii_case("CROSS") {
            p.ast.set(join, "kind", Value::None);
        }
        let count = p.parse_number()?;
        if !p.match_text_seq(&["BY"]) {
            p.raise_error("Expected BY after NEAREST count")?;
        }
        if !p.match_texts(&["DISTANCE", "SIMILARITY"]) {
            p.raise_error("Expected DISTANCE or SIMILARITY after BY")?;
        }
        let similarity = p.prev_upper() == "SIMILARITY";
        let this = p.parse_disjunction()?;
        let nearest = p.expression(
            Kind::Nearest,
            [
                ("this", this.into()),
                ("count", count.into()),
                ("approximate", approximate.into()),
                ("similarity", similarity.into()),
            ],
        )?;
        p.ast.set(join, "nearest", nearest);
    }
    Ok(Some(join))
}

// py: parsers/duckdb.py::DuckDBParser._parse_table_sample
fn parse_table_sample(p: &mut Parser, as_modifier: bool) -> Res {
    // https://duckdb.org/docs/sql/samples.html
    let sample = p.parse_table_sample_base(as_modifier)?;
    if let Some(sample) = sample
        && !p.ast.get(sample, "method").truthy()
    {
        let name = match p.ast.get(sample, "size").truthy() {
            true => "RESERVOIR",
            false => "SYSTEM",
        };
        let method = p.ast.var(crate::expressions::Name::Str(name))?;
        p.ast.set(sample, "method", method);
    }
    Ok(sample)
}

// py: parsers/duckdb.py::DuckDBParser._parse_bracket_key_value
fn parse_bracket_key_value(p: &mut Parser, is_map: bool, is_subscript: bool) -> Res {
    if is_subscript && p.peek(TokenType::COLON) {
        return p.parse_slice(None);
    }
    p.parse_bracket_key_value_base(is_map, is_subscript)
}

// py: parsers/duckdb.py::DuckDBParser._parse_bracket
fn parse_bracket(p: &mut Parser, this: Option<NodeId>) -> Res {
    if p.dialect.version < (1, 2, 0)
        && let Some(bracket) = this
        && p.ast.is(bracket, Kind::Bracket)
    {
        // https://duckdb.org/2025/02/05/announcing-duckdb-120.html#breaking-changes
        p.ast.set(bracket, "returns_list_for_maps", true);
    }
    p.parse_bracket_base(this)
}

// py: parsers/duckdb.py::DuckDBParser._parse_map
fn parse_map(p: &mut Parser) -> Res {
    if p.peek(TokenType::L_BRACE) {
        let this = p.parse_bracket(None)?;
        return p.expression(Kind::ToMap, [("this", this.into())]).map(Some);
    }
    let args = p.parse_wrapped_csv(false, |p| p.parse_assignment())?;
    let parts = [("keys", arg(&args, 0)), ("values", arg(&args, 1))];
    p.expression(Kind::Map, parts).map(Some)
}

// py: parsers/duckdb.py::DuckDBParser._pivot_column_names
fn pivot_column_names(p: &mut Parser, aggregations: &[NodeId]) -> Res<Vec<String>> {
    if aggregations.len() == 1 {
        return p.pivot_column_names_base(aggregations);
    }
    // py: dialects/dialect.py::pivot_column_names
    let dialect = Dialect::get_or_raise("duckdb")?;
    let options = GeneratorOptions {
        normalize_functions: Some("lower".to_owned()),
        ..GeneratorOptions::default()
    };
    let mut names = Vec::with_capacity(aggregations.len());
    for &agg in aggregations {
        if p.ast.is(agg, Kind::Alias) {
            names.push(p.ast.alias(agg).to_owned());
            continue;
        }
        let mut ast = Ast::new();
        let root = ast.copy_from(&p.ast, agg);
        let identifiers: Vec<NodeId> = ast
            .walk(root, true)
            .filter(|&node| ast.is(node, Kind::Identifier))
            .collect();
        for identifier in identifiers {
            ast.set(identifier, "quoted", false);
        }
        names.push(Generator::new(dialect.clone(), options.clone(), ast)?.generate(root)?);
    }
    Ok(names)
}

// py: parsers/duckdb.py::DuckDBParser._parse_attach_detach
fn parse_attach_detach(p: &mut Parser, is_attach: bool) -> Res {
    p.match_(TokenType::DATABASE);
    let exists = p.parse_exists(is_attach);
    let primary = p.parse_primary_or_var()?;
    let this = p.parse_alias(primary, true)?;

    let expressions = match p.peek(TokenType::L_PAREN) {
        true => Value::from(p.parse_wrapped_csv(false, |p| {
            let this = p.parse_var(true, None, false)?;
            let expression = p.parse_field(true, None, false)?;
            let parts = [("this", this.into()), ("expression", expression.into())];
            p.expression(Kind::AttachOption, parts).map(Some)
        })?),
        false => Value::None,
    };

    let node = match is_attach {
        true => p.expression(
            Kind::Attach,
            [
                ("this", this.into()),
                ("exists", exists.into()),
                ("expressions", expressions),
            ],
        )?,
        false => p.expression(
            Kind::Detach,
            [("this", this.into()), ("exists", exists.into())],
        )?,
    };
    Ok(Some(node))
}

// py: parser.py::Parser._parse_show
// py: parsers/duckdb.py::DuckDBParser._parse_show_duckdb
fn parse_show(p: &mut Parser) -> Res {
    let start = p.prev().clone();
    let this = if p.match_text_seq(&["ALL", "TABLES"]) {
        "ALL TABLES"
    } else if p.match_text_seq(&["TABLES"]) {
        "TABLES"
    } else {
        return p.parse_as_command(&start).map(Some);
    };
    let from = match p.match_(TokenType::FROM) {
        true => p.parse_table(TableArgs {
            schema: true,
            ..TableArgs::default()
        })?,
        false => None,
    };
    let parts = [("this", this.into()), ("from_", from.into())];
    p.expression(Kind::Show, parts).map(Some)
}

// py: parsers/duckdb.py::DuckDBParser._parse_force
fn parse_force(p: &mut Parser) -> Res {
    // FORCE can only be followed by INSTALL or CHECKPOINT; CHECKPOINT is a command
    if !p.match_(TokenType::INSTALL) {
        let start = p.prev().clone();
        return p.parse_as_command(&start).map(Some);
    }
    parse_install(p, true)
}

// py: parsers/duckdb.py::DuckDBParser._parse_install
fn parse_install(p: &mut Parser, force: bool) -> Res {
    let this = p.parse_id_var_default()?;
    let from = match p.match_(TokenType::FROM) {
        true => p.parse_var_or_string(false)?,
        false => None,
    };
    let parts = [
        ("this", this.into()),
        ("from_", from.into()),
        ("force", force.into()),
    ];
    p.expression(Kind::Install, parts).map(Some)
}

// py: parsers/duckdb.py::DuckDBParser._parse_primary
fn parse_primary(p: &mut Parser) -> Res {
    if p.match_pair(TokenType::HASH, TokenType::NUMBER) {
        let text = p.prev_text();
        let number = p.ast.number(&text);
        let parts = [("this", number.into())];
        return Ok(Some(p.ast.create(Kind::PositionalColumn, parts)));
    }
    p.parse_primary_base()
}

// py: dialects/duckdb.py::DuckDB.to_json_path
/// The paths DuckDB reads itself; `None` leaves the literal to `Dialect.to_json_path`.
pub(crate) fn to_json_path(
    ast: &mut Ast,
    version: (i64, i64, i64),
    path: NodeId,
) -> Result<Option<NodeId>, crate::errors::SqlglotError> {
    let text = ast.name(path).to_owned();
    // Unprefixed strings name a single key, so dots and brackets are literal
    if ast.is_string(path) && !text.is_empty() && !text.starts_with(['$', '/']) {
        if is_int(&text) {
            return Ok(Some(path));
        }
        let key: Value = match text == "*" && version < (2, 0, 1) {
            true => ast.create(Kind::JSONPathWildcard, []).into(),
            false => text.into(),
        };
        let root = ast.create(Kind::JSONPathRoot, []);
        let key = ast.create(Kind::JSONPathKey, [("this", key)]);
        let parts = [("expressions", vec![root, key].into())];
        return Ok(Some(ast.create(Kind::JSONPath, parts)));
    }
    // JSON pointers and `[#-i]` are not JSON paths
    Ok((text.starts_with('/') || text.contains("[#")).then_some(path))
}

// py: parser.py::Parser._parse_bitwise, DuckDB's JSON_OPERATORS are column operators
fn parse_operator_entry(p: &mut Parser, this: Option<NodeId>) -> Res {
    let token = p.prev_type();
    let Some(op) = p.class.entry(|flags| flags.json_operators, &token) else {
        return p.parse_operator_entry_base(this);
    };
    let path = p.parse_term(true)?;
    p.parse_column_operator(op, token, this, path)
}
