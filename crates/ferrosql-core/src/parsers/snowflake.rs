//! Port of `sqlglot/parsers/snowflake.py`.

use super::{FunctionFn, Key, ParseFn, ParserPort, RangeFn, Table};
use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::helpers::{self, Trunc};
use crate::dialects::{Dialect, TokenSet};
use crate::expressions::Name;
use crate::parser::query::TableArgs;
use crate::parser::statement::SelectArgs;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::{Token, TokenType};

pub const PORT: ParserPort = ParserPort {
    ported: &[
        "_negate_range",
        "_parse_bracket_key_value",
        "_parse_copy_property",
        "_parse_create",
        "_parse_describe",
        "_parse_file_location",
        "_parse_foreign_key",
        "_parse_position",
        "_parse_property_before",
        "_parse_set",
        "_parse_use",
        "_parse_with_property",
        "_parse_function_call",
        "_parse_id_var",
        "_parse_lambda_arg",
        "_parse_lateral",
        "_parse_limit",
        "_parse_substring",
        "_parse_table_parts",
        "_parse_window",
        "build_cast",
    ],
    hooks,
    parser,
    function,
    range,
    lambda,
    column_operator,
    token,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.expr.negate_range = negate_range;
    hooks.ddl.parse_create = parse_create;
    hooks.ddl.parse_describe = parse_describe;
    hooks.ddl.parse_use = parse_use;
    hooks.ddl.parse_set = parse_set;
    hooks.ddl.parse_file_location = parse_file_location;
    hooks.ddl.parse_copy_property = parse_copy_property;
    hooks.ddl.parse_with_property = parse_with_property;
    hooks.ddl.parse_property_before = parse_property_before;
    hooks.ddl.parse_foreign_key = parse_foreign_key;
    hooks.functions.parse_position = parse_position;
    hooks.functions.parse_function_call = parse_function_call;
    hooks.functions.parse_lambda_arg = parse_lambda_arg;
    hooks.functions.parse_window = parse_window;
    hooks.functions.build_cast = build_cast;
    hooks.functions.parse_substring = parse_substring;
    hooks.primary.parse_id_var = parse_id_var;
    hooks.primary.parse_bracket_key_value = parse_bracket_key_value;
    hooks.query.parse_lateral = parse_lateral;
    hooks.query.parse_limit = parse_limit;
    hooks.query.parse_table_parts = parse_table_parts;
}

// py: parsers/snowflake.py::SnowflakeParser.FUNCTION_PARSERS
// py: parsers/snowflake.py::SnowflakeParser.STATEMENT_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::FunctionParser, Key::Str("DATE_PART")) => parse_date_part,
        (Table::FunctionParser, Key::Str("DIRECTORY")) => parse_directory,
        (Table::FunctionParser, Key::Str("OBJECT_CONSTRUCT_KEEP_NULL")) => {
            parse_object_construct_keep_null
        }
        (Table::FunctionParser, Key::Str("SEMANTIC_VIEW")) => parse_semantic_view,
        (Table::FunctionParser, Key::Str("SUBSTR")) => |p| p.parse_substring(),
        (Table::Statement, Key::Token(TokenType::LIST)) => parse_list_stage,
        (Table::Statement, Key::Token(TokenType::UNDROP)) => parse_undrop,
        (Table::Statement, Key::Token(TokenType::SHOW)) => parse_show,
        (Table::Statement, Key::Token(TokenType::PUT)) => parse_put,
        (Table::Statement, Key::Token(TokenType::GET)) => parse_get,
        (Table::FunctionParser, Key::Str("LISTAGG")) => parse_listagg,
        (Table::Property, Key::Str("CREDENTIALS")) => parse_credentials_property,
        (Table::Property, Key::Str("FILE_FORMAT")) => parse_file_format_property,
        (Table::Property, Key::Str("HYBRID")) => {
            |p| p.expression(Kind::HybridProperty, []).map(Some)
        }
        (Table::Property, Key::Str("IGNORE")) => parse_ignore_property,
        (Table::Property, Key::Str("INTERACTIVE")) => {
            |p| p.expression(Kind::InteractiveProperty, []).map(Some)
        }
        (Table::Property, Key::Str("LOCATION")) => parse_location_property,
        (Table::Property, Key::Str("ROW")) => parse_row_property,
        (Table::Property, Key::Str("SCOPED")) => parse_scoped_property,
        (Table::Property, Key::Str("TAG")) => |p| parse_tag(p).map(Some),
        (Table::Property, Key::Str("USING")) => parse_using_template,
        (Table::Constraint, Key::Str("WITH" | "MASKING" | "PROJECTION" | "TAG")) => {
            parse_with_constraint
        }
        (Table::Alter, Key::Str("SESSION")) => parse_alter_session,
        (Table::Alter, Key::Str("UNSET")) => parse_alter_unset,
        _ => return None,
    })
}

// py: parsers/snowflake.py::SnowflakeParser.PRIMARY_PARSERS
fn token(_table: Table, token_type: TokenType) -> Option<super::TokenFn> {
    match token_type {
        TokenType::STAGE_PATH => Some(|p, token| stage_var(p, token).map(Some)),
        _ => None,
    }
}

// py: parsers/snowflake.py::SnowflakeParser.RANGE_PARSERS
fn range(token: TokenType) -> Option<RangeFn> {
    match token {
        TokenType::RLIKE => Some(|p, this| {
            let expression = p.parse_bitwise()?;
            let args = [
                ("this", this.into()),
                ("expression", expression.into()),
                ("full_match", true.into()),
            ];
            p.expression(Kind::RegexpLike, args).map(Some)
        }),
        _ => None,
    }
}

// py: parsers/snowflake.py::SnowflakeParser.LAMBDAS
fn lambda(token: TokenType) -> Option<super::LambdaFn> {
    match token {
        TokenType::ARROW => Some(|p, expressions| {
            let body = p.parse_assignment()?;
            let body = p.replace_lambda(body, &expressions)?;
            let params: Vec<NodeId> = expressions
                .iter()
                .map(|&e| match p.ast.is(e, Kind::Cast) {
                    true => p.ast.child(e, "this").unwrap_or(e),
                    false => e,
                })
                .collect();
            let args = [("this", body.into()), ("expressions", params.into())];
            p.expression(Kind::Lambda, args).map(Some)
        }),
        _ => None,
    }
}

// py: parsers/snowflake.py::SnowflakeParser.COLUMN_OPERATORS
fn column_operator(token: TokenType) -> Option<super::ColumnOperatorFn> {
    match token {
        TokenType::EXCLAMATION => Some(|p, this, attr| {
            let args = [("this", this.into()), ("expression", attr.into())];
            p.expression(Kind::ModelAttribute, args).map(Some)
        }),
        _ => None,
    }
}

fn stage_var(p: &mut Parser, token: &Token) -> Res<NodeId> {
    let var = p.ast.var(Name::Str(&token.text))?;
    p.finish_at(var, token, Vec::new())
}

// py: parsers/snowflake.py::SnowflakeParser._parse_function_call
fn parse_function_call(
    p: &mut Parser,
    anonymous: bool,
    optional_parens: bool,
    any_token: bool,
) -> Res {
    let this = p.parse_function_call_base(anonymous, optional_parens, any_token)?;
    if let Some(node) = this
        && p.ast.is(node, Kind::DynamicIdentifier)
        && p.peek(TokenType::L_PAREN)
    {
        let args = p.parse_wrapped_csv(false, |p| p.parse_lambda(false))?;
        p.ast.set(node, "expressions", args);
    }
    Ok(this)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_limit
fn parse_limit(p: &mut Parser, this: Option<NodeId>, top: bool, skip_limit_token: bool) -> Res {
    // Only a bare number starts a TOP limit. TOP(x) is a function call.
    if top && p.curr_type() == TokenType::TOP && p.next_type() != TokenType::NUMBER {
        return Ok(this);
    }
    p.parse_limit_base(this, top, skip_limit_token)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_id_var
fn parse_id_var(p: &mut Parser, any_token: bool, tokens: Option<TokenSet>) -> Res {
    if p.match_text_seq(&["IDENTIFIER", "("]) {
        let identifier = match p.parse_id_var_base(any_token, tokens)? {
            Some(identifier) => Some(identifier),
            None => p.parse_string()?,
        };
        p.match_r_paren(None)?;
        let args = [("this", identifier.into())];
        return p.expression(Kind::DynamicIdentifier, args).map(Some);
    }
    p.parse_id_var_base(any_token, tokens)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_lambda_arg
fn parse_lambda_arg(p: &mut Parser) -> Res {
    let Some(this) = p.parse_lambda_arg_base()? else {
        return Ok(None);
    };
    match p.parse_types(false, false, true, false)? {
        Some(to) => {
            let args = [("this", this.into()), ("to", to.into())];
            p.expression(Kind::Cast, args).map(Some)
        }
        None => Ok(Some(this)),
    }
}

// py: parsers/snowflake.py::SnowflakeParser._negate_range
fn negate_range(p: &mut Parser, this: Option<NodeId>) -> Res {
    let Some(node) = this else {
        return Ok(None);
    };
    if p.ast.is(node, Kind::In)
        && let Some(query) = p.ast.child(node, "query")
        && p.ast.is(query, Kind::Query)
    {
        // Snowflake treats `value NOT IN (subquery)` as `VALUE <> ALL (subquery)`
        let left = p.ast.this(node).clone();
        let query = p.ast.unnest(query);
        let all = p.ast.create(Kind::All, [("this", query.into())]);
        let args = [("this", left), ("expression", all.into())];
        return p.expression(Kind::NEQ, args).map(Some);
    }
    p.expression(Kind::Not, [("this", node.into())]).map(Some)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_date_part
fn parse_date_part(p: &mut Parser) -> Res {
    let this = match p.parse_var(false, None, false)? {
        Some(this) => Some(this),
        None => p.parse_type(true, false)?,
    };
    let Some(this) = this else {
        return Ok(None);
    };
    // Handle both syntaxes: DATE_PART(part, expr) and DATE_PART(part FROM expr)
    let expression = match p.match_any(&[TokenType::FROM, TokenType::COMMA]) {
        true => p.parse_bitwise()?,
        false => None,
    };
    let part = helpers::map_date_part(&mut p.ast, this, p.dialect.date_part_mapping);
    let args = [("this", part.into()), ("expression", expression.into())];
    p.expression(Kind::Extract, args).map(Some)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_directory
fn parse_directory(p: &mut Parser) -> Res {
    let table = p.parse_table_parts_default()?;
    let this = match table {
        Some(table) if p.ast.is(table, Kind::Table) => p.ast.this(table).clone(),
        table => table.into(),
    };
    p.expression(Kind::DirectoryStage, [("this", this)])
        .map(Some)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_object_construct_keep_null
fn parse_object_construct_keep_null(p: &mut Parser) -> Res {
    let args = p.parse_function_args(false)?;
    let pairs = var_map(p, &args)?;
    let expressions: Vec<NodeId> = match pairs {
        VarMap::Star(star) => star.into_iter().collect(),
        VarMap::Pairs(pairs) => pairs
            .into_iter()
            .map(|(key, value)| {
                let args = [("this", key.into()), ("expression", value.into())];
                p.ast.create(Kind::JSONKeyValue, args)
            })
            .collect(),
    };
    let args = [("expressions", expressions.into())];
    p.expression(Kind::JSONObject, args).map(Some)
}

/// What `parser.build_var_map` returns: a star map or the keys with their values.
enum VarMap {
    Star(Option<NodeId>),
    Pairs(Vec<(NodeId, NodeId)>),
}

// py: parser.py::build_var_map
fn var_map(p: &mut Parser, args: &[NodeId]) -> Res<VarMap> {
    if let [star] = *args
        && p.ast.is_star(star)
    {
        return Ok(VarMap::Star(Some(star)));
    }
    if !args.len().is_multiple_of(2) {
        return Err(crate::errors::SqlglotError::parse(
            "Map constructors require an even number of arguments".to_owned(),
        ));
    }
    Ok(VarMap::Pairs(
        args.as_chunks::<2>().0.iter().map(|&[k, v]| (k, v)).collect(),
    ))
}

// py: parsers/snowflake.py::build_object_construct
fn object_construct(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    Ok(match var_map(p, &args)? {
        VarMap::Star(star) => {
            p.ast
                .create(Kind::StarMap, [("this", star.into())])
        }
        VarMap::Pairs(pairs) => {
            let expressions: Vec<NodeId> = pairs
                .into_iter()
                .map(|(key, value)| {
                    let args = [("this", key.into()), ("expression", value.into())];
                    p.ast.create(Kind::PropertyEQ, args)
                })
                .collect();
            p.ast
                .create(Kind::Struct, [("expressions", expressions.into())])
        }
    })
}

// py: parsers/snowflake.py::SnowflakeParser._parse_bracket_key_value
fn parse_bracket_key_value(p: &mut Parser, is_map: bool, _is_subscript: bool) -> Res {
    if is_map {
        // Keys are strings in Snowflake's objects
        let string = p.parse_string()?;
        return match p.parse_slice(string)? {
            Some(key) => Ok(Some(key)),
            None => p.parse_assignment(),
        };
    }
    let this = p.parse_assignment()?;
    let this = p.parse_alias(this, true)?;
    p.parse_slice(this)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_lateral
fn parse_lateral(p: &mut Parser) -> Res {
    let Some(lateral) = p.parse_lateral_base()? else {
        return Ok(None);
    };
    if let Some(this) = p.ast.child(lateral, "this")
        && p.ast.is(this, Kind::Explode)
    {
        const FLATTEN_COLUMNS: [&str; 6] = ["SEQ", "KEY", "PATH", "INDEX", "VALUE", "THIS"];
        match p.ast.child(lateral, "alias") {
            Some(alias) if p.ast.get(alias, "columns").truthy() => {}
            Some(alias) => {
                let columns: Vec<NodeId> = FLATTEN_COLUMNS
                    .iter()
                    .map(|column| p.ast.identifier(column, None))
                    .collect();
                p.ast.set(alias, "columns", columns);
            }
            None => {
                let columns = FLATTEN_COLUMNS.map(Name::Str);
                let name = Some(Name::Str("_flattened"));
                p.ast
                    .alias_(lateral, name, Some(&columns), None, false)?;
            }
        }
    }
    Ok(Some(lateral))
}

// py: parsers/snowflake.py::SnowflakeParser._parse_table_parts
fn parse_table_parts(p: &mut Parser, schema: bool, is_db_reference: bool, _: bool) -> Res {
    // https://docs.snowflake.com/en/user-guide/querying-stage
    let table = if p.peek(TokenType::STRING) {
        p.parse_string()?
    } else if p.peek(TokenType::STAGE_PATH) {
        Some(parse_location_path(p)?)
    } else {
        None
    };
    let Some(table) = table else {
        return p.parse_table_parts_base(schema, is_db_reference, false);
    };

    let mut file_format = None;
    let mut pattern = None;
    let wrapped = p.match_(TokenType::L_PAREN);
    while p.has_curr() && wrapped && !p.match_(TokenType::R_PAREN) {
        if p.match_text_seq(&["FILE_FORMAT", "=>"]) {
            file_format = match p.parse_string()? {
                Some(format) => Some(format),
                None => p.parse_table_parts_base(false, is_db_reference, false)?,
            };
        } else if p.match_text_seq(&["PATTERN", "=>"]) {
            pattern = p.parse_string()?;
        } else {
            break;
        }
        p.match_(TokenType::COMMA);
    }
    let args = [
        ("this", table.into()),
        ("format", file_format.into()),
        ("pattern", pattern.into()),
    ];
    p.expression(Kind::Table, args).map(Some)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_location_path
fn parse_location_path(p: &mut Parser) -> Res<NodeId> {
    if p.match_any(&[TokenType::STAGE_PATH, TokenType::URI_START]) {
        let token = p.prev().clone();
        return stage_var(p, &token);
    }
    let start = p.curr().clone();
    p.advance_any(true);
    // A comma or a paren ends the path: stages can be joined and subqueries closed
    let ends = [TokenType::COMMA, TokenType::L_PAREN, TokenType::R_PAREN];
    while p.is_connected() && !ends.contains(&p.curr_type()) {
        p.advance_any(true);
    }
    let end = p.prev().clone();
    let path = p.find_sql(&start, &end);
    Ok(p.ast.var(Name::Str(&path))?)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_list_stage
fn parse_list_stage(p: &mut Parser) -> Res {
    let this = match p.has_curr() {
        true => Some(parse_location_path(p)?),
        false => None,
    };
    let mut pattern = None;
    if p.match_text_seq(&["PATTERN", "="]) {
        pattern = p.parse_string()?;
        if pattern.is_none() {
            p.raise_error("Expected string after PATTERN =")?;
        }
    }
    let args = [("this", this.into()), ("pattern", pattern.into())];
    p.expression(Kind::ListStage, args).map(Some)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_undrop
fn parse_undrop(p: &mut Parser) -> Res {
    const PLAIN: &[&str] = &[];
    const TABLE: &[&str] = &["TABLE"];
    const UNDROP_OBJECTS: &[(&str, &[&str])] = &[
        ("ACCOUNT", PLAIN),
        ("DATABASE", PLAIN),
        ("NOTEBOOK", PLAIN),
        ("SCHEMA", PLAIN),
        ("SNAPSHOT", PLAIN),
        ("STREAMLIT", PLAIN),
        ("TABLE", PLAIN),
        ("TAG", PLAIN),
        ("TYPE", PLAIN),
        ("DYNAMIC", TABLE),
        ("EXTERNAL", &["VOLUME"]),
        ("ICEBERG", TABLE),
    ];
    let Some(kind) = p.parse_var_from_options(UNDROP_OBJECTS, false)? else {
        return Err(crate::not_ported("parser.py::Parser._parse_as_command"));
    };
    let kind = p.ast.name(kind).to_owned();
    let is_db_reference = matches!(kind.as_str(), "ACCOUNT" | "DATABASE" | "SCHEMA");
    let this = p.parse_table_parts(false, is_db_reference, false)?;
    let rename = match p.match_text_seq(&["RENAME", "TO"]) {
        true => p.parse_table_parts_default()?,
        false => None,
    };
    let args = [
        ("this", this.into()),
        ("kind", kind.into()),
        ("rename", rename.into()),
    ];
    p.expression(Kind::Undrop, args).map(Some)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_semantic_view
fn parse_semantic_view(p: &mut Parser) -> Res {
    let this = p.parse_table_parts_default()?;
    let dimensions_first = p.peek_text_seq(&["DIMENSIONS"]);
    let mut args: Vec<(&'static str, Value)> = vec![
        ("this", this.into()),
        ("dimensions_first", dimensions_first.into()),
    ];
    while p.has_curr() && !p.peek(TokenType::R_PAREN) {
        let keyword = if p.match_texts(&["DIMENSIONS"]) {
            Some("dimensions")
        } else if p.match_texts(&["METRICS"]) {
            Some("metrics")
        } else if p.match_texts(&["FACTS"]) {
            Some("facts")
        } else {
            None
        };
        let (key, value): (_, Value) = if let Some(keyword) = keyword {
            let values = p.parse_csv(|p| {
                let this = p.parse_disjunction()?;
                p.parse_alias(this, true)
            })?;
            (keyword, values.into())
        } else if p.match_text_seq(&["WHERE"]) {
            ("where", p.parse_expression()?.into())
        } else {
            p.raise_error("Expecting ) or encountered unexpected keyword")?;
            break;
        };
        match args.iter_mut().find(|(name, _)| *name == key) {
            Some(slot) => slot.1 = value,
            None => args.push((key, value)),
        }
    }
    let node = p.ast.create(Kind::SemanticView, args);
    p.finish(node, Vec::new()).map(Some)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_substring
fn parse_substring(p: &mut Parser) -> Res {
    let result = p.parse_substring_base()?;
    if let Some(node) = result {
        p.ast.set(node, "zero_start", true);
    }
    Ok(result)
}

// py: parsers/snowflake.py::SnowflakeParser.build_cast
fn build_cast(p: &mut Parser, strict: bool, args: Vec<(&'static str, Value)>) -> Res<NodeId> {
    let find = |key| {
        args.iter()
            .find(|(name, _)| *name == key)
            .and_then(|(_, value)| value.as_node())
    };
    let (this, to) = (find("this"), find("to"));
    let target = to.and_then(|to| p.ast.this(to).as_dtype());
    if !strict && target == Some(DType::BOOLEAN) {
        let args = [("this", this.into()), ("safe", true.into())];
        return p.expression(Kind::ToBoolean, args);
    }
    let cast = p.build_cast_base(strict, args)?;
    if p.ast.is(cast, Kind::TryCast)
        && let Some(to) = to
    {
        if target.is_some_and(|t| helpers::TEXT_TYPES.contains(&t))
            && !p.ast.expressions(to).is_empty()
        {
            p.ast.set(cast, "null_on_text_overflow", true);
        } else if target == Some(DType::DATE) && this.is_some_and(|this| p.ast.is_string(this)) {
            p.ast.set(cast, "probe_date_format", true);
        }
    }
    Ok(cast)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_window
fn parse_window(p: &mut Parser, this: Option<NodeId>, alias: bool) -> Res {
    let result = p.parse_window_base(this, alias)?;
    // Set default window frame for ranking functions if not present
    let ranking = [Kind::FirstValue, Kind::LastValue, Kind::NthValue];
    if let Some(window) = result
        && p.ast.is(window, Kind::Window)
        && this.is_some_and(|this| p.ast.is_any(this, &ranking))
        && !p.ast.get(window, "spec").truthy()
    {
        let frame = [
            ("kind", "ROWS".into()),
            ("start", "UNBOUNDED".into()),
            ("start_side", "PRECEDING".into()),
            ("end", "UNBOUNDED".into()),
            ("end_side", "FOLLOWING".into()),
        ];
        let frame = p.ast.create(Kind::WindowSpec, frame);
        p.ast.set(window, "spec", frame);
    }
    Ok(result)
}

// ---- FUNCTIONS ----

/// `exp.kind(key=seq_get(args, i), ..., flag=True)`; keys follow the argument positions.
fn positional(
    p: &mut Parser,
    args: &[NodeId],
    kind: Kind,
    keys: &[(&'static str, usize)],
    flags: &[&'static str],
) -> NodeId {
    let mut parts: Vec<(&'static str, Value)> = keys
        .iter()
        .map(|&(key, at)| (key, args.get(at).copied().into()))
        .collect();
    parts.extend(flags.iter().map(|&flag| (flag, true.into())));
    p.ast.create(kind, parts)
}

macro_rules! positional {
    ($kind:ident, [$($key:literal: $at:literal),*], [$($flag:literal),*]) => {
        |p, args| Ok(positional(p, &args, Kind::$kind, &[$(($key, $at)),*], &[$($flag),*]))
    };
}

const THIS_EXPR: [(&str, usize); 2] = [("this", 0), ("expression", 1)];

// py: parsers/snowflake.py::SnowflakeParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "DATE_FROM_PARTS" | "DATEFROMPARTS" => positional!(DateFromParts, ["year": 0, "month": 1, "day": 2], ["allow_overflow"]),
        "CHARINDEX" => positional!(StrPosition, ["this": 1, "substr": 0, "position": 2], ["clamp_position"]),
        "ADD_MONTHS" => positional!(AddMonths, ["this": 0, "expression": 1], ["preserve_end_of_month"]),
        "CURRENT_TIME" => positional!(Localtime, ["this": 0], []),
        "APPROX_TOP_K" => approx_top_k,
        "ARRAY_CONSTRUCT" => |p, args| {
            Ok(p.ast.create(Kind::Array, [("expressions", args.into())]))
        },
        "ARRAY_CONTAINS" => |p, args| {
            let node = positional(p, &args, Kind::ArrayContains, &[("this", 1), ("expression", 0)], &[]);
            p.ast.set(node, "ensure_variant", false);
            p.ast.set(node, "check_null", true);
            Ok(node)
        },
        "ARRAY_DISTINCT" => positional!(ArrayDistinct, ["this": 0], ["check_null"]),
        "ARRAY_GENERATE_RANGE" => array_generate_range,
        "ARRAY_EXCEPT" => positional!(ArrayExcept, ["this": 0, "expression": 1], ["is_multiset"]),
        "ARRAY_INTERSECTION" => |p, args| {
            let parts = [("expressions", args.into()), ("is_multiset", true.into())];
            Ok(p.ast.create(Kind::ArrayIntersect, parts))
        },
        "ARRAY_POSITION" => positional!(ArrayPosition, ["this": 1, "expression": 0], ["zero_based"]),
        "ARRAY_SLICE" => positional!(ArraySlice, ["this": 0, "start": 1, "end": 2], ["zero_based"]),
        "ARRAY_SORT" => array_sort,
        "ARRAY_TO_STRING" => positional!(ArrayToString, ["this": 0, "expression": 1], ["null_is_empty", "null_delim_is_null"]),
        "ARRAYS_OVERLAP" => positional!(ArrayOverlaps, ["this": 0, "expression": 1], ["null_safe"]),
        "BITAND" | "BIT_AND" => |p, args| bitwise(p, args, Kind::BitwiseAnd, "BITAND"),
        "BITXOR" | "BIT_XOR" => |p, args| bitwise(p, args, Kind::BitwiseXor, "BITXOR"),
        "BITOR" | "BIT_OR" => |p, args| bitwise(p, args, Kind::BitwiseOr, "BITOR"),
        "BITSHIFTLEFT" => |p, args| bitwise(p, args, Kind::BitwiseLeftShift, "BITSHIFTLEFT"),
        "BIT_SHIFTLEFT" => |p, args| bitwise(p, args, Kind::BitwiseLeftShift, "BIT_SHIFTLEFT"),
        "BITSHIFTRIGHT" => |p, args| bitwise(p, args, Kind::BitwiseRightShift, "BITSHIFTRIGHT"),
        "BIT_SHIFTRIGHT" => |p, args| bitwise(p, args, Kind::BitwiseRightShift, "BIT_SHIFTRIGHT"),
        "BITNOT" | "BIT_NOT" => positional!(BitwiseNot, ["this": 0], []),
        "BOOLAND" => positional!(Booland, ["this": 0, "expression": 1], ["round_input"]),
        "BOOLOR" => positional!(Boolor, ["this": 0, "expression": 1], ["round_input"]),
        "BOOLNOT" => positional!(Boolnot, ["this": 0], ["round_input"]),
        "BOOLXOR" => positional!(Xor, ["this": 0, "expression": 1], ["round_input"]),
        "CORR" => positional!(Corr, ["this": 0, "expression": 1], ["null_on_zero_variance"]),
        "COUNT_IF" => positional!(CountIf, ["this": 0], ["zero_on_all_null"]),
        "DATE" => |p, args| datetime(p, args, "DATE", DType::DATE, false),
        "DATE_TRUNC" => date_trunc,
        "DATEADD" | "TIMESTAMPADD" => |p, args| Ok(date_part_call(p, &args, Kind::DateAdd)),
        "DATEDIFF" | "TIMEDIFF" | "TIMESTAMPDIFF" => |p, args| {
            let node = date_part_call(p, &args, Kind::DateDiff);
            p.ast.set(node, "date_part_boundary", true);
            Ok(node)
        },
        "TIMEADD" => |p, args| Ok(date_part_call(p, &args, Kind::TimeAdd)),
        "DAYNAME" => positional!(Dayname, ["this": 0], ["abbreviated"]),
        "DAYOFWEEK" => |p, args| Ok(helpers::build_dayofweek_zero_based(&mut p.ast, &args)),
        "DIV0" => div0,
        "DIV0NULL" => div0null,
        "EDITDISTANCE" => positional!(Levenshtein, ["this": 0, "expression": 1, "max_dist": 2], []),
        "GENERATOR" => generator,
        "GET_PATH" => get_path,
        "GREATEST_IGNORE_NULLS" => |p, args| Ok(ignore_nulls(p, &args, Kind::Greatest)),
        "LEAST_IGNORE_NULLS" => |p, args| Ok(ignore_nulls(p, &args, Kind::Least)),
        "LEFT" => positional!(Left, ["this": 0, "expression": 1], ["negative_length_returns_empty"]),
        "RIGHT" => positional!(Right, ["this": 0, "expression": 1], ["negative_length_returns_empty"]),
        "JAROWINKLER_SIMILARITY" => positional!(JarowinklerSimilarity, ["this": 0, "expression": 1], ["case_insensitive", "integer_scale"]),
        "MAX_BY" => |p, args| arg_max_or_min(p, &args, Kind::ArgMax),
        "MIN_BY" => |p, args| arg_max_or_min(p, &args, Kind::ArgMin),
        "MONTHNAME" => positional!(Monthname, ["this": 0], ["abbreviated"]),
        "LAST_DAY" => |p, args| {
            let unit = args.get(1).map(|&unit| {
                helpers::map_date_part(&mut p.ast, unit, p.dialect.date_part_mapping)
            });
            let parts = [("this", args.first().copied().into()), ("unit", unit.into())];
            Ok(p.ast.create(Kind::LastDay, parts))
        },
        "LEN" | "LENGTH" => positional!(Length, ["this": 0], ["binary"]),
        "NULLIFZERO" => null_if_zero,
        "ZEROIFNULL" => zero_if_null,
        "OBJECT_CONSTRUCT" => object_construct,
        "PARSE_URL" => positional!(ParseUrl, ["this": 0, "permissive": 1], []),
        "REGEXP_EXTRACT_ALL" | "REGEXP_SUBSTR_ALL" => {
            |p, args| Ok(regexp_extract(p, &args, Kind::RegexpExtractAll))
        }
        "REGEXP_SUBSTR" => |p, args| Ok(regexp_extract(p, &args, Kind::RegexpExtract)),
        "REGEXP_LIKE" | "RLIKE" => positional!(RegexpLike, ["this": 0, "expression": 1, "flag": 2], ["full_match"]),
        "REGEXP_REPLACE" => regexp_replace,
        "RANDOM" => |p, args| {
            let lower = p.ast.number("-9223372036854775808");
            let upper = p.ast.number("9223372036854775807");
            let parts = [
                ("this", args.first().copied().into()),
                ("lower", lower.into()),
                ("upper", upper.into()),
            ];
            Ok(p.ast.create(Kind::Rand, parts))
        },
        "REPLACE" => |p, args| {
            Ok(helpers::build_replace_with_optional_replacement(&mut p.ast, &args))
        },
        "ROUND" => round,
        "SPLIT" => positional!(Split, ["this": 0, "expression": 1], ["null_returns_null", "empty_delimiter_returns_whole"]),
        "SQUARE" => |p, args| {
            let two = p.ast.number("2");
            let parts = [("this", args.first().copied().into()), ("expression", two.into())];
            Ok(p.ast.create(Kind::Pow, parts))
        },
        "SYSDATE" => positional!(CurrentTimestamp, ["this": 0], ["sysdate"]),
        "TABLE" => positional!(TableFromRows, ["this": 0], []),
        "TIME_FROM_PARTS" => positional!(TimeFromParts, ["hour": 0, "min": 1, "sec": 2, "nano": 3], ["overflow"]),
        "TIMESTAMPFROMPARTS" | "TIMESTAMP_FROM_PARTS" | "TIMESTAMPNTZFROMPARTS"
        | "TIMESTAMP_NTZ_FROM_PARTS" => timestamp_from_parts,
        "TRUNC" | "TRUNCATE" => trunc,
        "TRY_DECRYPT" => positional!(Decrypt, ["this": 0, "passphrase": 1, "aad": 2, "encryption_method": 3], ["safe"]),
        "TRY_DECRYPT_RAW" => positional!(DecryptRaw, ["this": 0, "key": 1, "iv": 2, "aad": 3, "encryption_method": 4, "aead": 5], ["safe"]),
        "TRY_PARSE_JSON" => positional!(ParseJSON, ["this": 0], ["safe"]),
        "TRY_TO_BINARY" => positional!(ToBinary, ["this": 0, "format": 1], ["safe"]),
        "TRY_TO_BOOLEAN" => positional!(ToBoolean, ["this": 0], ["safe"]),
        "TRY_TO_DOUBLE" => positional!(ToDouble, ["this": 0, "format": 1], ["safe"]),
        "TRY_TO_FILE" => positional!(ToFile, ["this": 0, "path": 1], ["safe"]),
        "TRY_TO_DECIMAL" | "TRY_TO_NUMBER" | "TRY_TO_NUMERIC" => {
            |p, args| Ok(to_number(p, &args, true))
        }
        "TO_DECIMAL" | "TO_NUMBER" | "TO_NUMERIC" => |p, args| Ok(to_number(p, &args, false)),
        "TRY_TO_DATE" => |p, args| datetime(p, args, "TRY_TO_DATE", DType::DATE, true),
        "TRY_TO_TIME" => |p, args| datetime(p, args, "TRY_TO_TIME", DType::TIME, true),
        "TRY_TO_TIMESTAMP" => {
            |p, args| datetime(p, args, "TRY_TO_TIMESTAMP", DType::TIMESTAMP, true)
        }
        "TRY_TO_TIMESTAMP_LTZ" => {
            |p, args| datetime(p, args, "TRY_TO_TIMESTAMP_LTZ", DType::TIMESTAMPLTZ, true)
        }
        "TRY_TO_TIMESTAMP_NTZ" => {
            |p, args| datetime(p, args, "TRY_TO_TIMESTAMP_NTZ", DType::TIMESTAMPNTZ, true)
        }
        "TRY_TO_TIMESTAMP_TZ" => {
            |p, args| datetime(p, args, "TRY_TO_TIMESTAMP_TZ", DType::TIMESTAMPTZ, true)
        }
        "TO_DATE" => |p, args| datetime(p, args, "TO_DATE", DType::DATE, false),
        "TO_TIME" => |p, args| datetime(p, args, "TO_TIME", DType::TIME, false),
        "TO_TIMESTAMP" => |p, args| datetime(p, args, "TO_TIMESTAMP", DType::TIMESTAMP, false),
        "TO_TIMESTAMP_LTZ" => {
            |p, args| datetime(p, args, "TO_TIMESTAMP_LTZ", DType::TIMESTAMPLTZ, false)
        }
        "TO_TIMESTAMP_NTZ" => {
            |p, args| datetime(p, args, "TO_TIMESTAMP_NTZ", DType::TIMESTAMPNTZ, false)
        }
        "TO_TIMESTAMP_TZ" => {
            |p, args| datetime(p, args, "TO_TIMESTAMP_TZ", DType::TIMESTAMPTZ, false)
        }
        "TO_CHAR" | "TO_VARCHAR" => |p, args| {
            helpers::build_timetostr_or_tochar(&mut p.ast, &args, &p.dialect)
        },
        "TO_GEOGRAPHY" => |p, args| geo(p, args, "TO_GEOGRAPHY", DType::GEOGRAPHY),
        "TO_GEOMETRY" => |p, args| geo(p, args, "TO_GEOMETRY", DType::GEOMETRY),
        "LIKE" => |p, args| Ok(helpers::build_like(&mut p.ast, &args, Kind::Like, false)),
        "ILIKE" => |p, args| Ok(helpers::build_like(&mut p.ast, &args, Kind::ILike, false)),
        "SEARCH" => search,
        "SPLIT_PART" => positional!(SplitPart, ["this": 0, "delimiter": 1, "part_index": 2], ["part_index_zero_as_one", "empty_delimiter_returns_whole"]),
        "STRTOK" => strtok,
        "STRTOK_TO_ARRAY" => |p, args| {
            let delimiter = args.get(1).copied().unwrap_or_else(|| p.ast.string(" "));
            let parts = [("this", args.first().copied().into()), ("expression", delimiter.into())];
            Ok(p.ast.create(Kind::StrtokToArray, parts))
        },
        "UNICODE" => positional!(Unicode, ["this": 0], ["empty_is_zero"]),
        _ => return None,
    })
}

fn anonymous(p: &mut Parser, name: &str, args: Vec<NodeId>) -> NodeId {
    let parts = [("this", name.into()), ("expressions", args.into())];
    p.ast.create(Kind::Anonymous, parts)
}

// py: parsers/snowflake.py::_build_approx_top_k
fn approx_top_k(p: &mut Parser, mut args: Vec<NodeId>) -> Res<NodeId> {
    if args.len() == 1 {
        args.push(p.ast.number("1"));
    }
    let args = args.into_iter().map(Value::Node).collect();
    Ok(p.ast.from_arg_list(Kind::ApproxTopK, args))
}

// py: parsers/snowflake.py::SnowflakeParser.FUNCTIONS
fn array_generate_range(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let keys = [("start", 0), ("end", 1), ("step", 2)];
    Ok(positional(
        p,
        &args,
        Kind::GenerateSeries,
        &keys,
        &["is_end_exclusive"],
    ))
}

// py: parsers/snowflake.py::_build_to_number
fn to_number(p: &mut Parser, args: &[NodeId], safe: bool) -> NodeId {
    let second = args.get(1).copied();
    let is_number = second.is_some_and(|s| p.ast.is_number(s));
    let (format, precision, scale) = if is_number {
        (None, second, args.get(2).copied())
    } else {
        let precision = args
            .get(2)
            .copied()
            .unwrap_or_else(|| p.ast.number("38"));
        (second, Some(precision), args.get(3).copied())
    };
    let scale = scale.unwrap_or_else(|| p.ast.number("0"));
    let parts = [
        ("this", args.first().copied().into()),
        ("format", format.into()),
        ("precision", precision.into()),
        ("scale", scale.into()),
        ("safe", safe.into()),
    ];
    p.ast.create(Kind::ToNumber, parts)
}

// py: parsers/snowflake.py::_build_datetime
fn datetime(
    p: &mut Parser,
    args: Vec<NodeId>,
    name: &str,
    kind: DType,
    safe: bool,
) -> Res<NodeId> {
    let value = args.first().copied();
    let scale_or_fmt = args.get(1).copied();
    let int_value = value.is_some_and(|v| crate::helper::is_int(p.ast.name(v)));
    let int_scale_or_fmt = scale_or_fmt.is_some_and(|s| p.ast.is_int(s));
    let is_timestamp = matches!(
        kind,
        DType::TIMESTAMP | DType::TIMESTAMPLTZ | DType::TIMESTAMPNTZ | DType::TIMESTAMPTZ
    );

    if let Some(value) = value
        && (p.ast.is_any(value, &[Kind::Literal, Kind::Neg]) || scale_or_fmt.is_some())
    {
        // Converts calls like `TO_TIME('01:02:03')` into casts
        if args.len() == 1 && p.ast.is_string(value) && !int_value {
            if !safe {
                return Ok(p.ast.cast(value, &Value::DType(kind), &[], true)?);
            }
            let to = p.ast.data_type(kind);
            let parts = [
                ("this", value.into()),
                ("to", to.into()),
                ("requires_string", true.into()),
            ];
            let cast = p.ast.create(Kind::TryCast, parts);
            if kind == DType::DATE {
                p.ast.set(cast, "probe_date_format", true);
            }
            return Ok(cast);
        }
        // `TO_TIMESTAMP(str, fmt)` and `TO_TIMESTAMP(num, scale)` are relatively common
        if is_timestamp {
            if !safe && (int_scale_or_fmt || (int_value && scale_or_fmt.is_none())) {
                let parts = [("this", value.into()), ("scale", scale_or_fmt.into())];
                let unix = p.ast.create(Kind::UnixToTime, parts);
                let target = p.ast.data_type(kind);
                p.ast.set(unix, "target_type", target);
                return Ok(unix);
            }
            if scale_or_fmt.is_some() && !int_scale_or_fmt {
                let node = formatted_time(p, &args, Kind::StrToTime);
                p.ast.set(node, "safe", safe);
                let target = p.ast.data_type(kind);
                p.ast.set(node, "target_type", target);
                return Ok(node);
            }
        }
    }

    // DATE and TIME with a format string; an int value is allowed when there is one
    let has_format_string = scale_or_fmt.is_some() && !int_scale_or_fmt;
    if matches!(kind, DType::DATE | DType::TIME) && (!int_value || has_format_string) {
        let klass = match kind {
            DType::DATE => Kind::TsOrDsToDate,
            _ => Kind::TsOrDsToTime,
        };
        let node = formatted_time(p, &args, klass);
        p.ast.set(node, "safe", safe);
        return Ok(node);
    }

    Ok(anonymous(p, name, args))
}

/// `build_formatted_time(kind)(args, dialect)`.
fn formatted_time(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    let dialect: &Dialect = &p.dialect;
    helpers::build_formatted_time(&mut p.ast, args, kind, dialect, None)
}

// py: parsers/snowflake.py::_build_bitwise
fn bitwise(p: &mut Parser, args: Vec<NodeId>, kind: Kind, name: &str) -> Res<NodeId> {
    if args.len() == 3 {
        if matches!(kind, Kind::BitwiseAnd | Kind::BitwiseOr | Kind::BitwiseXor) {
            let keys = [("this", 0), ("expression", 1), ("padside", 2)];
            return Ok(positional(p, &args, kind, &keys, &[]));
        }
        return Ok(anonymous(p, name, args));
    }
    let args = args.into_iter().map(Value::Node).collect();
    let result = p.ast.from_arg_list(kind, args);
    // Snowflake specifies INT128 for bitwise shifts
    if matches!(kind, Kind::BitwiseLeftShift | Kind::BitwiseRightShift) {
        p.ast.set(result, "requires_int128", true);
    }
    Ok(result)
}

/// `exp._wrap(arg, exp.Binary)`.
fn wrap_binary(p: &mut Parser, id: Option<NodeId>) -> Option<NodeId> {
    let id = id?;
    Some(match p.ast.is(id, Kind::Binary) {
        true => p.ast.create(Kind::Paren, [("this", id.into())]),
        false => id,
    })
}

/// `exp.Is(this=this, expression=exp.null())`.
fn is_null(p: &mut Parser, this: Option<NodeId>) -> NodeId {
    let null = p.ast.create(Kind::Null, []);
    p.ast
        .create(Kind::Is, [("this", this.into()), ("expression", null.into())])
}

fn if_node(p: &mut Parser, cond: NodeId, truthy: NodeId, falsy: Option<NodeId>) -> NodeId {
    let parts = [
        ("this", cond.into()),
        ("true", truthy.into()),
        ("false", falsy.into()),
    ];
    p.ast.create(Kind::If, parts)
}

fn equals_zero(p: &mut Parser, this: Option<NodeId>) -> NodeId {
    let zero = p.ast.number("0");
    p.ast
        .create(Kind::EQ, [("this", this.into()), ("expression", zero.into())])
}

/// `lhs / rhs` as `_build_if_from_div0` and its variant build it.
fn divide(p: &mut Parser, lhs: Option<NodeId>, rhs: Option<NodeId>) -> NodeId {
    p.ast
        .create(Kind::Div, [("this", lhs.into()), ("expression", rhs.into())])
}

// py: parsers/snowflake.py::_build_if_from_div0
fn div0(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let lhs = wrap_binary(p, args.first().copied());
    let rhs = wrap_binary(p, args.get(1).copied());
    let eq = equals_zero(p, rhs);
    let test = is_null(p, lhs);
    let not = p.ast.not_(test, true);
    let cond = p.ast.and_(&[eq, not], true, true)?;
    let zero = p.ast.number("0");
    let div = divide(p, lhs, rhs);
    Ok(if_node(p, cond, zero, Some(div)))
}

// py: parsers/snowflake.py::_build_if_from_div0null
fn div0null(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let lhs = wrap_binary(p, args.first().copied());
    let rhs = wrap_binary(p, args.get(1).copied());
    // Returns 0 when divisor is 0 OR NULL
    let eq = equals_zero(p, rhs);
    let missing = is_null(p, rhs);
    let cond = p.ast.or_(&[eq, missing], true, true)?;
    let copy = lhs.map(|lhs| p.ast.copy(lhs));
    let lhs_missing = is_null(p, copy);
    let null = p.ast.create(Kind::Null, []);
    let zero = p.ast.number("0");
    let truthy = if_node(p, lhs_missing, null, Some(zero));
    let div = divide(p, lhs, rhs);
    Ok(if_node(p, cond, truthy, Some(div)))
}

// py: parsers/snowflake.py::_build_if_from_zeroifnull
fn zero_if_null(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let first = args.first().copied();
    let cond = is_null(p, first);
    let zero = p.ast.number("0");
    let other = first.map(|first| p.ast.copy(first));
    Ok(if_node(p, cond, zero, other))
}

// py: parsers/snowflake.py::_build_if_from_nullifzero
fn null_if_zero(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let first = args.first().copied();
    let cond = equals_zero(p, first);
    let null = p.ast.create(Kind::Null, []);
    let other = first.map(|first| p.ast.copy(first));
    Ok(if_node(p, cond, null, other))
}

/// The `key => value` arguments: the upper cased or lower cased name with its value.
fn kwarg(p: &Parser, arg: NodeId) -> Option<(String, Value)> {
    if !p.ast.is(arg, Kind::Kwarg) {
        return None;
    }
    let name = p.ast.child(arg, "this").map(|this| p.ast.name(this))?;
    Some((name.to_uppercase(), p.ast.expression(arg).clone()))
}

fn set_part(parts: &mut Vec<(&'static str, Value)>, key: &'static str, value: Value) {
    match parts.iter_mut().find(|(name, _)| *name == key) {
        Some(part) => part.1 = value,
        None => parts.push((key, value)),
    }
}

// py: parsers/snowflake.py::_build_search
fn search(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let mut parts = vec![
        ("this", args.first().copied().into()),
        ("expression", args.get(1).copied().into()),
    ];
    for &arg in args.iter().skip(2) {
        let Some((name, _)) = kwarg(p, arg) else {
            continue;
        };
        // A name `Search` does not take is an error in Python too
        let name = name.to_lowercase();
        let found = Kind::Search
            .info()
            .arg_types
            .iter()
            .find(|(key, _)| *key == name);
        let Some(&(key, _)) = found else {
            return Err(crate::not_ported("an unexpected SEARCH keyword"));
        };
        set_part(&mut parts, key, arg.into());
    }
    Ok(p.ast.create(Kind::Search, parts))
}

// py: parsers/snowflake.py::_build_round
fn round(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    const KEYS: [(&str, &str); 3] = [
        ("EXPR", "this"),
        ("SCALE", "decimals"),
        ("ROUNDING_MODE", "truncate"),
    ];
    let mut parts = Vec::new();
    let mut positional = KEYS.iter();
    for &arg in &args {
        if p.ast.is(arg, Kind::Kwarg) {
            if let Some((name, value)) = kwarg(p, arg)
                && let Some(&(_, key)) = KEYS.iter().find(|(from, _)| *from == name)
            {
                set_part(&mut parts, key, value);
            }
        } else if let Some(&(_, key)) = positional.next() {
            set_part(&mut parts, key, arg.into());
        }
    }
    let node = p.ast.create(Kind::Round, parts);
    p.ast.set(node, "casts_non_integer_decimals", true);
    Ok(node)
}

// py: parsers/snowflake.py::_build_generator
fn generator(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    const KEYS: [(&str, &str); 2] = [("ROWCOUNT", "rowcount"), ("TIMELIMIT", "timelimit")];
    let mut parts = Vec::new();
    for (index, &arg) in args.iter().enumerate() {
        if p.ast.is(arg, Kind::Kwarg) {
            if let Some((name, value)) = kwarg(p, arg)
                && let Some(&(_, key)) = KEYS.iter().find(|(from, _)| *from == name)
            {
                set_part(&mut parts, key, value);
            }
        } else if let Some(&(_, key)) = KEYS.get(index) {
            set_part(&mut parts, key, arg.into());
        }
    }
    Ok(p.ast.create(Kind::Generator, parts))
}

// py: parsers/snowflake.py::_build_array_sort
fn array_sort(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let asc = args.get(1).copied();
    let mut nulls_first = args.get(2).copied();
    if nulls_first.is_none() && asc.is_none_or(|asc| p.ast.is(asc, Kind::Boolean)) {
        let this = asc.is_some_and(|asc| !p.ast.this(asc).truthy());
        nulls_first = Some(p.ast.create(Kind::Boolean, [("this", this.into())]));
    }
    let parts = [
        ("this", args.first().copied().into()),
        ("asc", asc.into()),
        ("nulls_first", nulls_first.into()),
    ];
    Ok(p.ast.create(Kind::ArraySort, parts))
}

// py: parsers/snowflake.py::_date_trunc_to_time
fn date_trunc(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let trunc = helpers::date_trunc_to_time(&mut p.ast, &args);
    let Some(unit) = p.ast.child(trunc, "unit") else {
        return Err(crate::errors::SqlglotError::Value("'unit'".to_owned()));
    };
    let unit = helpers::map_date_part(&mut p.ast, unit, p.dialect.date_part_mapping);
    p.ast.set(trunc, "unit", unit);
    p.ast.set(trunc, "input_type_preserved", true);
    Ok(trunc)
}

// py: parsers/snowflake.py::_build_trunc
fn trunc(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let options = Trunc {
        date_trunc_requires_part: false,
        fractions_supported: true,
        ..Trunc::default()
    };
    let trunc = helpers::build_trunc(&mut p.ast, &args, options)?;
    if p.ast.is(trunc, Kind::DateTrunc) {
        p.ast.set(trunc, "input_type_preserved", true);
    }
    Ok(trunc)
}

/// The `DATEADD(part, amount, value)` shape.
fn date_part_call(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    let unit = args
        .first()
        .map(|&unit| helpers::map_date_part(&mut p.ast, unit, p.dialect.date_part_mapping));
    let parts = [
        ("this", args.get(2).copied().into()),
        ("expression", args.get(1).copied().into()),
        ("unit", unit.into()),
    ];
    p.ast.create(kind, parts)
}

fn ignore_nulls(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    let rest = args.get(1..).unwrap_or(&[]).to_vec();
    let parts = [
        ("this", args.first().copied().into()),
        ("expressions", rest.into()),
        ("ignore_nulls", true.into()),
    ];
    p.ast.create(kind, parts)
}

// py: parser.py::build_arg_max_or_min_with_nulls
fn arg_max_or_min(p: &mut Parser, args: &[NodeId], kind: Kind) -> Res<NodeId> {
    let keys = [("this", 0), ("expression", 1), ("count", 2)];
    let node = positional(p, args, kind, &keys, &[]);
    p.ast.set(node, "null_if_all_null", true);
    Ok(node)
}

// py: parsers/snowflake.py::_build_regexp_replace
fn regexp_replace(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let args = args.into_iter().map(Value::Node).collect();
    let node = p.ast.from_arg_list(Kind::RegexpReplace, args);
    if !p.ast.get(node, "replacement").truthy() {
        let empty = p.ast.string("");
        p.ast.set(node, "replacement", empty);
    }
    Ok(node)
}

// py: parsers/snowflake.py::_build_regexp_extract
fn regexp_extract(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    let parameters = args.get(4).copied();
    let mut group = args.get(5).copied();
    let inferred_group = group.is_none();
    if inferred_group {
        let extracts =
            parameters.is_some_and(|x| p.ast.is_string(x) && p.ast.name(x).contains('e'));
        // A pattern Python cannot count (no literal, or an invalid one) counts as capturing
        let captures = extracts
            && args.get(1).is_none_or(|&pattern| {
                let literal = p.ast.is_string(pattern) || p.ast.is(pattern, Kind::RawString);
                !literal || capture_groups(p.ast.name(pattern)) != Some(0)
            });
        group = Some(p.ast.number(if captures { "1" } else { "0" }));
    }
    let mut parts = vec![
        ("this", args.first().copied().into()),
        ("expression", args.get(1).copied().into()),
        ("position", args.get(2).copied().into()),
        ("occurrence", args.get(3).copied().into()),
        ("parameters", parameters.into()),
        ("group", group.into()),
        ("inferred_group", inferred_group.into()),
    ];
    if kind == Kind::RegexpExtract {
        let dialect = &p.dialect;
        parts.extend([
            (
                "null_if_pos_overflow",
                dialect.regexp_extract_position_overflow_returns_null.into(),
            ),
            (
                "null_if_no_match",
                dialect.regexp_extract_no_match_returns_null.into(),
            ),
            (
                "empty_if_group_missing",
                dialect.regexp_extract_missing_group_returns_empty.into(),
            ),
        ]);
    }
    p.ast.create(kind, parts)
}

/// The capture groups of `pattern`; `None` for unbalanced parentheses or an open class.
// py: dialects/dialect.py::regexp_capture_group_count
pub(super) fn capture_groups(pattern: &str) -> Option<i32> {
    let mut chars = pattern.chars().peekable();
    let (mut in_class, mut depth, mut groups) = (false, 0_i32, 0);
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            ']' if in_class => in_class = false,
            _ if in_class => {}
            '[' => in_class = true,
            '(' => {
                depth += 1;
                let mut rest = chars.clone();
                let plain = rest.next() != Some('?');
                let named = !plain && rest.next() == Some('P') && rest.next() == Some('<');
                groups += i32::from(plain || named);
            }
            ')' => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            return None;
        }
    }
    (depth == 0 && !in_class).then_some(groups)
}

// py: parsers/snowflake.py::_build_timestamp_from_parts
fn timestamp_from_parts(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    if args.len() == 2 {
        return Ok(positional(
            p,
            &args,
            Kind::TimestampFromParts,
            &THIS_EXPR,
            &[],
        ));
    }
    let args = args.into_iter().map(Value::Node).collect();
    Ok(p.ast.from_arg_list(Kind::TimestampFromParts, args))
}

// py: parsers/snowflake.py::SnowflakeParser.FUNCTIONS
fn geo(p: &mut Parser, args: Vec<NodeId>, name: &str, kind: DType) -> Res<NodeId> {
    Ok(match args[..] {
        [value] => p.ast.cast(value, &Value::DType(kind), &[], true)?,
        _ => anonymous(p, name, args),
    })
}

// py: parsers/snowflake.py::SnowflakeParser.FUNCTIONS
fn strtok(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let delimiter = args.get(1).copied().unwrap_or_else(|| p.ast.string(" "));
    let part = args.get(2).copied().unwrap_or_else(|| p.ast.number("1"));
    let parts = [
        ("this", args.first().copied().into()),
        ("delimiter", delimiter.into()),
        ("part_index", part.into()),
    ];
    Ok(p.ast.create(Kind::Strtok, parts))
}

// py: parsers/snowflake.py::SnowflakeParser.FUNCTIONS
// py: dialects/dialect.py::Dialect.to_json_path
fn get_path(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let mut path = args.get(1).copied();
    if let Some(literal) = path
        && p.ast.is(literal, Kind::Literal)
    {
        let mut text = p.ast.name(literal).to_owned();
        if p.ast.is_number(literal) {
            text = format!("[{text}]");
        }
        // An invalid path stays the literal it was
        if let Ok((other, root)) = crate::jsonpath::parse(&text, p.dialect.data.name) {
            path = Some(p.ast.copy_from(&other, root));
        }
    }
    let parts = [
        ("this", args.first().copied().into()),
        ("expression", path.into()),
        ("requires_json", true.into()),
    ];
    Ok(p.ast.create(Kind::JSONExtract, parts))
}

// py: parsers/snowflake.py::SnowflakeParser.TYPE_CONVERTERS
pub(crate) fn convert_type(ast: &mut Ast, dtype: DType, node: NodeId) -> NodeId {
    match dtype {
        // https://docs.snowflake.com/en/sql-reference/data-types-numeric#number
        DType::DECIMAL => helpers::build_default_decimal_type(ast, node, Some(38), Some(0)),
        _ => node,
    }
}

/// `True` or `None`, which is what `_match` answers.
fn flag(matched: bool) -> Value {
    match matched {
        true => true.into(),
        false => Value::None,
    }
}

// py: parsers/snowflake.py::SnowflakeParser._parse_create
fn parse_create(p: &mut Parser) -> Res {
    const NON_TABLE_CREATABLES: [&str; 4] =
        ["STORAGE INTEGRATION", "TAG", "WAREHOUSE", "STREAMLIT"];
    let expression = p.parse_create_base()?;
    if let Some(node) = expression
        && p.ast.is(node, Kind::Create)
        && p.ast
            .get(node, "kind")
            .as_str()
            .is_some_and(|kind| NON_TABLE_CREATABLES.contains(&kind))
        && let Some(table) = p.ast.child(node, "this")
    {
        // Replace the Table node with the enclosed Identifier
        let identifier = p.ast.this(table).clone();
        p.ast.set(node, "this", identifier);
    }
    Ok(expression)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_listagg
fn parse_listagg(p: &mut Parser) -> Res {
    let expression = p.parse_string_agg()?;
    if let Some(node) = expression {
        p.ast.set(node, "empty_string_on_empty", true);
    }
    Ok(expression)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_show
fn parse_show(p: &mut Parser) -> Res {
    let start = p.prev().clone();
    let show = p.try_parse(false, |show: &Option<NodeId>| show.is_some(), |p| {
        // py: parser.py::Parser._parse_show
        match p.find_parser(|flags| flags.show_parsers) {
            Some((name, _)) => parse_show_snowflake(p, name).map(Some),
            None => {
                let start = p.prev().clone();
                p.parse_as_command(&start).map(Some)
            }
        }
    })?;
    match show {
        Some(show) if !p.has_curr() => Ok(Some(show)),
        _ => p.parse_as_command(&start).map(Some),
    }
}

// py: parsers/snowflake.py::SnowflakeParser._parse_show_snowflake
// py: parsers/snowflake.py::SnowflakeParser.SHOW_PARSERS
fn parse_show_snowflake(p: &mut Parser, name: &str) -> Res<NodeId> {
    const SCHEMA_KINDS: [&str; 8] = [
        "OBJECTS",
        "TABLES",
        "VIEWS",
        "SEMANTIC VIEWS",
        "INDEXES",
        "SEQUENCES",
        "UNIQUE KEYS",
        "IMPORTED KEYS",
    ];
    // TERSE has no semantic effect for KEYS, so it does not set the terse arg
    let terse = name.starts_with("TERSE ") && !name.ends_with("KEYS");
    let iceberg = name.contains("ICEBERG ");
    let this = name.trim_start_matches("TERSE ").trim_start_matches("ICEBERG ");

    let mut scope = None;
    let mut scope_kind = None;
    let history = p.match_text_seq(&["HISTORY"]);
    let like = match p.match_(TokenType::LIKE) {
        true => p.parse_string()?,
        false => None,
    };
    if p.match_(TokenType::IN) {
        if p.match_text_seq(&["ACCOUNT"]) {
            scope_kind = Some("ACCOUNT".to_owned());
        } else if p.match_text_seq(&["CLASS"]) {
            scope_kind = Some("CLASS".to_owned());
            scope = p.parse_table_parts_default()?;
        } else if p.match_text_seq(&["APPLICATION"]) {
            scope_kind = Some(match p.match_text_seq(&["PACKAGE"]) {
                true => "APPLICATION PACKAGE".to_owned(),
                false => "APPLICATION".to_owned(),
            });
            scope = p.parse_table_parts_default()?;
        } else if this.starts_with("SEMANTIC ")
            && !matches!(p.curr_type(), TokenType::DATABASE | TokenType::SCHEMA)
        {
            if SCHEMA_KINDS.contains(&this) {
                scope_kind = Some("SCHEMA".to_owned());
            }
            scope = p.parse_table_parts_default()?;
        } else if p.match_set(&p.flags.db_creatables) {
            scope_kind = Some(p.prev_upper());
            if p.has_curr()
                && !p.peek_text_seq(&["STARTS", "WITH"])
                && !p.peek_pair(TokenType::LIMIT, TokenType::NUMBER)
            {
                scope = p.parse_table_parts_default()?;
            }
        } else if p.has_curr() {
            let kind = match SCHEMA_KINDS.contains(&this) {
                true => "SCHEMA",
                false => "TABLE",
            };
            scope_kind = Some(kind.to_owned());
            scope = p.parse_table_parts_default()?;
        }
    }

    let for_metric = match p.match_text_seq(&["FOR", "METRIC"]) {
        true => p.parse_column()?,
        false => None,
    };
    let starts_with = match p.match_text_seq(&["STARTS", "WITH"]) {
        true => p.parse_string()?,
        false => None,
    };
    let limit = p.parse_limit(None, false, false)?;
    let from = match p.match_(TokenType::FROM) {
        true => p.parse_string()?,
        false => None,
    };
    let privileges = match p.match_text_seq(&["WITH", "PRIVILEGES"]) {
        true => Value::from(p.parse_csv(|p| p.parse_var(true, None, true))?),
        false => Value::None,
    };
    p.expression(
        Kind::Show,
        [
            ("terse", terse.into()),
            ("iceberg", iceberg.into()),
            ("this", this.to_owned().into()),
            ("history", flag(history)),
            ("like", like.into()),
            ("scope", scope.into()),
            ("scope_kind", scope_kind.into()),
            ("for_metric", for_metric.into()),
            ("starts_with", starts_with.into()),
            ("limit", limit.into()),
            ("from_", from.into()),
            ("privileges", privileges),
        ],
    )
}

// py: parsers/snowflake.py::SnowflakeParser.DESCRIBE_QUALIFIER_PARSERS
fn describe_qualifier(p: &mut Parser) -> Res {
    let name = p.curr_upper();
    let known = p
        .class
        .entry(|flags| flags.describe_qualifier_parsers, name.as_str())
        .is_some();
    if !known || !p.match_texts(&[name.as_str()]) {
        return Ok(None);
    }
    let curr_is = |p: &Parser, text: &str| p.has_curr() && p.curr_upper() == text;
    let kind = match name.as_str() {
        "API" => Kind::ApiProperty,
        "APPLICATION" => Kind::ApplicationProperty,
        "CATALOG" => Kind::CatalogProperty,
        "COMPUTE" => Kind::ComputeProperty,
        "DATABASE" if curr_is(p, "ROLE") => Kind::DatabaseProperty,
        "DYNAMIC" => Kind::DynamicProperty,
        "EXTERNAL" => Kind::ExternalProperty,
        "HYBRID" => Kind::HybridProperty,
        "ICEBERG" => Kind::IcebergProperty,
        "MASKING" => Kind::MaskingProperty,
        "MATERIALIZED" => Kind::MaterializedProperty,
        "NETWORK" => Kind::NetworkProperty,
        "ROW" if p.match_text_seq(&["ACCESS"]) => Kind::RowAccessProperty,
        "SECURITY" if curr_is(p, "INTEGRATION") => Kind::SecurityIntegrationProperty,
        _ => return Ok(None),
    };
    p.expression(kind, []).map(Some)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_describe
fn parse_describe(p: &mut Parser) -> Res<NodeId> {
    let index = p.index;
    if let Some(qualifier) = describe_qualifier(p)?
        && p.match_set(&p.flags.creatables)
    {
        let kind = p.prev_upper();
        let this = p.parse_table(TableArgs {
            schema: true,
            ..Default::default()
        })?;
        let args = [("expressions", vec![qualifier].into())];
        let properties = p.expression(Kind::Properties, args)?;
        let post = p.parse_properties(false)?;
        let expressions = post.map(|id| p.ast.expressions(id).to_vec());
        return p.expression(
            Kind::Describe,
            [
                ("this", this.into()),
                ("kind", kind.into()),
                ("properties", properties.into()),
                ("expressions", expressions.map(Value::List).into()),
            ],
        );
    }
    p.retreat(index);
    p.parse_describe_base()
}

// py: parsers/snowflake.py::SnowflakeParser._parse_use
fn parse_use(p: &mut Parser) -> Res<NodeId> {
    if !p.match_text_seq(&["SECONDARY", "ROLES"]) {
        return p.parse_use_base();
    }
    let this = match p.match_texts(&["ALL", "NONE"]) {
        true => {
            let text = p.prev_upper();
            Some(p.ast.var(Name::Str(&text))?)
        }
        false => None,
    };
    let roles = match this {
        Some(_) => Value::None,
        None => p
            .parse_csv(|p| p.parse_table(TableArgs::default()))?
            .into(),
    };
    let args = [
        ("kind", "SECONDARY ROLES".into()),
        ("this", this.into()),
        ("expressions", roles),
    ];
    p.expression(Kind::Use, args)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_set
fn parse_set(p: &mut Parser, unset: bool, tag: bool) -> Res {
    let set = p.parse_set_base(unset, tag)?;
    if let Some(node) = set
        && p.ast.is(node, Kind::Set)
    {
        let items: Vec<NodeId> = p
            .ast
            .expressions(node)
            .iter()
            .filter_map(Value::as_node)
            .collect();
        for item in items {
            if p.ast.is(item, Kind::SetItem) {
                p.ast.set(item, "kind", "VARIABLE");
            }
        }
    }
    Ok(set)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_position
fn parse_position(p: &mut Parser, haystack_first: bool) -> Res {
    let result = p.parse_position_base(haystack_first)?;
    if let Some(node) = result {
        p.ast.set(node, "clamp_position", true);
    }
    Ok(result)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_foreign_key
fn parse_foreign_key(p: &mut Parser) -> Res<NodeId> {
    // An inline FK implies the REFERENCES columns
    if p.peek(TokenType::REFERENCES) {
        return p.expression(Kind::ForeignKey, []);
    }
    p.parse_foreign_key_base()
}

// py: parsers/snowflake.py::SnowflakeParser._parse_copy_property
fn parse_copy_property(p: &mut Parser) -> Res {
    if p.match_text_seq(&["TAGS"]) {
        return p.expression(Kind::CopyTagsProperty, []).map(Some);
    }
    p.parse_copy_property_base()
}

// py: parsers/snowflake.py::SnowflakeParser._parse_ignore_property
fn parse_ignore_property(p: &mut Parser) -> Res {
    if !p.match_text_seq(&["GRANTS"]) {
        p.retreat(p.index - 1);
        return Ok(None);
    }
    p.expression(Kind::IgnoreGrantsProperty, []).map(Some)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_tag
fn parse_tag(p: &mut Parser) -> Res<NodeId> {
    let expressions = p.parse_wrapped_csv(false, |p| {
        let properties = p.parse_property()?;
        Ok(properties.first().copied())
    })?;
    p.expression(Kind::Tags, [("expressions", expressions.into())])
}

// py: parsers/snowflake.py::SnowflakeParser.PROPERTY_PARSERS
fn parse_scoped_property(p: &mut Parser) -> Res {
    if !p.match_texts(&["TEMP", "TEMPORARY"]) {
        return Ok(None);
    }
    let args = [("scoped", true.into())];
    p.expression(Kind::TemporaryProperty, args).map(Some)
}

// py: parsers/snowflake.py::SnowflakeParser.PROPERTY_PARSERS
fn parse_using_template(p: &mut Parser) -> Res {
    if !p.match_text_seq(&["TEMPLATE"]) {
        return Ok(None);
    }
    let this = p.parse_statement()?;
    p.expression(Kind::UsingTemplateProperty, [("this", this.into())])
        .map(Some)
}

// py: parsers/snowflake.py::SnowflakeParser.PROPERTY_PARSERS
fn parse_row_property(p: &mut Parser) -> Res {
    match p.match_text_seq(&["ACCESS", "POLICY"]) {
        true => parse_row_access_policy(p).map(Some),
        false => match p.match_(TokenType::FORMAT) {
            // py: parser.py::Parser._parse_row
            true => p.parse_row_format(false),
            false => Ok(None),
        },
    }
}

// py: parsers/snowflake.py::SnowflakeParser._parse_property_before
fn parse_property_before(p: &mut Parser) -> Res<Vec<NodeId>> {
    let prop = p.parse_property_before_base()?;
    if !prop.is_empty() || p.next_type() != TokenType::EQ {
        return Ok(prop);
    }
    let found = match p.parse_sequence_properties()? {
        Some(sequence) => Some(sequence),
        None => p.parse_key_value_property_with(Parser::parse_primary_or_var)?,
    };
    Ok(found.into_iter().collect())
}

/// `this.to_dot() if isinstance(this, exp.Column) else this` of a parsed policy name.
fn parse_policy(p: &mut Parser) -> Res {
    let policy = p.parse_column()?;
    match policy {
        Some(column) if p.ast.is(column, Kind::Column) => Ok(Some(p.ast.to_dot(column, true)?)),
        policy => Ok(policy),
    }
}

// py: parsers/snowflake.py::SnowflakeParser._parse_with_constraint
fn parse_with_constraint(p: &mut Parser) -> Res {
    if p.prev().token_type != TokenType::WITH {
        p.retreat(p.index - 1);
    }
    if p.match_text_seq(&["MASKING", "POLICY"]) {
        let this = parse_policy(p)?;
        let expressions = match p.match_(TokenType::USING) {
            true => p
                .parse_wrapped_csv(false, |p| p.parse_id_var_default())?
                .into(),
            false => Value::None,
        };
        let args = [("this", this.into()), ("expressions", expressions)];
        return p
            .expression(Kind::MaskingPolicyColumnConstraint, args)
            .map(Some);
    }
    if p.match_text_seq(&["PROJECTION", "POLICY"]) {
        let this = parse_policy(p)?;
        let args = [("this", this.into())];
        return p
            .expression(Kind::ProjectionPolicyColumnConstraint, args)
            .map(Some);
    }
    if p.match_(TokenType::TAG) {
        return parse_tag(p).map(Some);
    }
    Ok(None)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_with_property
fn parse_with_property(p: &mut Parser) -> Res<Vec<NodeId>> {
    if p.match_(TokenType::TAG) {
        return Ok(vec![parse_tag(p)?]);
    }
    if p.match_text_seq(&["ROW", "ACCESS", "POLICY"]) {
        return Ok(vec![parse_row_access_policy(p)?]);
    }
    p.parse_with_property_base()
}

// py: parsers/snowflake.py::SnowflakeParser._parse_row_access_policy
fn parse_row_access_policy(p: &mut Parser) -> Res<NodeId> {
    let mut expressions = Value::None;
    // GET_DDL outputs #unknown_policy when the user lacks privileges to see the policy name
    let policy = if p.match_(TokenType::HASH) {
        match p.parse_var(true, None, false)? {
            Some(var) => {
                let name = format!("#{}", p.ast.name(var));
                Some(p.ast.create(Kind::Var, [("this", name.into())]))
            }
            None => None,
        }
    } else {
        let policy = parse_policy(p)?;
        if !p.match_(TokenType::ON) {
            p.raise_error("Expected ON after ROW ACCESS POLICY name")?;
        }
        expressions = p
            .parse_wrapped_csv(false, |p| p.parse_id_var_default())?
            .into();
        policy
    };
    let args = [("this", policy.into()), ("expressions", expressions)];
    p.expression(Kind::RowAccessProperty, args)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_location_property
fn parse_location_property(p: &mut Parser) -> Res {
    p.match_(TokenType::EQ);
    let this = parse_location_path(p)?;
    p.expression(Kind::LocationProperty, [("this", this.into())])
        .map(Some)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_file_location
fn parse_file_location(p: &mut Parser) -> Res {
    // Either a subquery or a staged file
    match p.peek(TokenType::L_PAREN) {
        true => p.parse_select(SelectArgs {
            table: true,
            parse_subquery_alias: false,
            ..Default::default()
        }),
        false => p.parse_table_parts_default(),
    }
}

// py: parsers/snowflake.py::SnowflakeParser._parse_file_format_property
fn parse_file_format_property(p: &mut Parser) -> Res {
    p.match_(TokenType::EQ);
    let expressions = match p.peek(TokenType::L_PAREN) {
        true => p.parse_wrapped_options()?,
        false => vec![p.parse_format_name()?],
    };
    let args = [("expressions", expressions.into())];
    p.expression(Kind::FileFormatProperty, args).map(Some)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_credentials_property
fn parse_credentials_property(p: &mut Parser) -> Res {
    let expressions = p.parse_wrapped_options()?;
    let args = [("expressions", expressions.into())];
    p.expression(Kind::CredentialsProperty, args).map(Some)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_put
fn parse_put(p: &mut Parser) -> Res {
    if !matches!(p.curr_type(), TokenType::STRING | TokenType::URI_START) {
        let start = p.prev().clone();
        return p.parse_as_command(&start).map(Some);
    }
    let this = match p.parse_string()? {
        Some(this) => this,
        None => {
            let path = parse_location_path(p)?;
            let name = p.ast.name(path).to_owned();
            p.ast.string(&name)
        }
    };
    let target = parse_location_path(p)?;
    let properties = p.parse_properties(false)?;
    let args = [
        ("this", this.into()),
        ("target", target.into()),
        ("properties", properties.into()),
    ];
    p.expression(Kind::Put, args).map(Some)
}

// py: parsers/snowflake.py::SnowflakeParser._parse_get
fn parse_get(p: &mut Parser) -> Res {
    let start = p.prev().clone();
    // GET( is a function call, not a statement
    if p.match_(TokenType::L_PAREN) {
        p.retreat(p.index - 2);
        return p.parse_expression();
    }
    let target = parse_location_path(p)?;
    // An unquoted file path makes it a command
    if p.curr_type() == TokenType::URI_START {
        return p.parse_as_command(&start).map(Some);
    }
    let this = p.parse_string()?;
    let properties = p.parse_properties(false)?;
    let args = [
        ("this", this.into()),
        ("target", target.into()),
        ("properties", properties.into()),
    ];
    p.expression(Kind::Get, args).map(Some)
}

// py: parser.py::Parser._parse_alter_session
fn parse_alter_session(p: &mut Parser) -> Res {
    fn parameter(p: &mut Parser) -> Res {
        match p.parse_identifier()? {
            Some(identifier) => Ok(Some(identifier)),
            None => p.parse_var(false, Some(p.flags.id_var_tokens), false),
        }
    }
    let unset = !p.match_(TokenType::SET);
    let expressions = match unset {
        false => p.parse_csv(|p| p.parse_set_item_assignment_with(None, parameter))?,
        true => {
            p.match_text_seq(&["UNSET"]);
            p.parse_csv(|p| {
                let this = parameter(p)?;
                p.expression(Kind::SetItem, [("this", this.into())])
                    .map(Some)
            })?
        }
    };
    let args = [("expressions", expressions.into()), ("unset", unset.into())];
    p.expression(Kind::AlterSession, args).map(Some)
}

// py: parsers/snowflake.py::SnowflakeParser.ALTER_PARSERS
fn parse_alter_unset(p: &mut Parser) -> Res {
    let tag = flag(p.match_text_seq(&["TAG"]));
    let expressions = p.parse_csv(Parser::parse_id_var_default)?;
    let args = [
        ("tag", tag),
        ("expressions", expressions.into()),
        ("unset", true.into()),
    ];
    p.expression(Kind::Set, args).map(Some)
}
