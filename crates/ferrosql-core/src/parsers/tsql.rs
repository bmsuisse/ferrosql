//! Port of `sqlglot/parsers/tsql.py`.

use std::collections::HashMap;

use super::{ColumnOperatorFn, FunctionFn, Key, ModifierFn, ParseFn, ParserPort, RangeFn, Table};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::{Dialect, TokenSet, helpers};
use crate::errors::SqlglotError;
use crate::expressions::{Name, PyScalar};
use crate::parser::query::TableArgs;
use crate::parser::{Parser, ParserHooks, Res};
use crate::time::format_time;
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &[
        "_parse_alter_table_alter",
        "_parse_alter_table_set",
        "_parse_column_def",
        "_parse_commit_or_rollback",
        "_parse_convert",
        "_parse_create",
        "_parse_dcolon",
        "_parse_id_var",
        "_parse_if",
        "_parse_into",
        "_parse_partition",
        "_parse_primary_key_part",
        "_parse_projections",
        "_parse_returns",
        "_parse_table",
        "_parse_table_part",
        "_parse_table_parts",
        "_parse_transaction",
        "_parse_unique",
        "_parse_update",
        "_parse_user_defined_function",
        "_parse_wrapped_select",
    ],
    hooks,
    parser,
    function,
    range,
    modifier,
    column_operator,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.ddl.parse_alter_table_alter = parse_alter_table_alter;
    hooks.ddl.parse_alter_table_set = parse_alter_table_set;
    hooks.ddl.parse_commit_or_rollback = parse_commit_or_rollback;
    hooks.ddl.parse_create = parse_create;
    hooks.ddl.parse_primary_key_part = |p| p.parse_ordered();
    hooks.ddl.parse_returns = parse_returns;
    hooks.ddl.parse_transaction = parse_transaction;
    hooks.ddl.parse_unique = parse_unique;
    hooks.ddl.parse_user_defined_function = parse_user_defined_function;
    hooks.dml.parse_update = parse_update;
    hooks.functions.parse_convert = parse_convert;
    hooks.functions.parse_if = parse_if;
    hooks.primary.parse_column_def = parse_column_def;
    hooks.primary.parse_dcolon = parse_dcolon;
    hooks.primary.parse_id_var = parse_id_var;
    hooks.query.parse_into_clause = parse_into;
    hooks.query.parse_partition = parse_partition;
    hooks.query.parse_table = parse_table;
    hooks.query.parse_table_part = parse_table_part;
    hooks.query.parse_table_parts = parse_table_parts;
    hooks.query.parse_table_parts_fast = |p, allow_keywords| {
        let table = p.parse_table_parts_fast_base(allow_keywords)?;
        strip_temporary_prefix(p, table);
        Ok(table)
    };
    hooks.statement.parse_projections = parse_projections;
    hooks.statement.parse_wrapped_select = parse_wrapped_select;
}

/// `args`, which `_build_hashbytes` pops its first argument from before the caller counts them.
pub(crate) fn builder_arg_count(p: &Parser, name: &str, args: &[NodeId]) -> usize {
    let pops = name == "HASHBYTES"
        && p.class.lineage().contains(&crate::dialects::ParserClass::TSQL)
        && args.first().is_some_and(|&kind| {
            p.ast.is_string(kind)
                && matches!(
                    p.ast.name(kind).to_uppercase().as_str(),
                    "MD5" | "SHA" | "SHA1"
                )
        });
    // `build_json_extract_path` deletes the path arguments it has turned into one
    if name.starts_with("BSON_EXTRACT_")
        && args.iter().skip(1).all(|&arg| p.ast.is(arg, Kind::Literal))
    {
        return args.len().min(2);
    }
    // `_build_levenshtein_less_equal` pops its last argument
    let popped = name == "LEVENSHTEIN_LESS_EQUAL"
        && p.class.lineage().contains(&crate::dialects::ParserClass::Postgres);
    args.len().saturating_sub(usize::from(pops || popped))
}

// ---- tables ----

const FULL_FORMAT_TIME_MAPPING: [(&str, &str); 6] = [
    ("weekday", "%A"),
    ("dw", "%A"),
    ("w", "%A"),
    ("month", "%B"),
    ("mm", "%B"),
    ("m", "%B"),
];

const DATE_DELTA_INTERVAL: [(&str, &str); 15] = [
    ("year", "year"),
    ("yyyy", "year"),
    ("yy", "year"),
    ("quarter", "quarter"),
    ("qq", "quarter"),
    ("q", "quarter"),
    ("month", "month"),
    ("mm", "month"),
    ("m", "month"),
    ("week", "week"),
    ("ww", "week"),
    ("wk", "week"),
    ("day", "day"),
    ("dd", "day"),
    ("d", "day"),
];

type Options = &'static [(&'static str, &'static [&'static [&'static str]])];

const OPTIONS: Options = &[
    ("DISABLE_OPTIMIZED_PLAN_FORCING", &[]),
    ("FAST", &[]),
    ("IGNORE_NONCLUSTERED_COLUMNSTORE_INDEX", &[]),
    ("LABEL", &[]),
    ("MAXDOP", &[]),
    ("MAXRECURSION", &[]),
    ("MAX_GRANT_PERCENT", &[]),
    ("MIN_GRANT_PERCENT", &[]),
    ("NO_PERFORMANCE_SPOOL", &[]),
    ("QUERYTRACEON", &[]),
    ("RECOMPILE", &[]),
    ("CONCAT", &[&["UNION"]]),
    ("DISABLE", &[&["EXTERNALPUSHDOWN"], &["SCALEOUTEXECUTION"]]),
    ("EXPAND", &[&["VIEWS"]]),
    (
        "FORCE",
        &[&["EXTERNALPUSHDOWN"], &["ORDER"], &["SCALEOUTEXECUTION"]],
    ),
    ("HASH", &[&["GROUP"], &["JOIN"], &["UNION"]]),
    ("KEEP", &[&["PLAN"]]),
    ("KEEPFIXED", &[&["PLAN"]]),
    ("LOOP", &[&["JOIN"]]),
    ("MERGE", &[&["JOIN"], &["UNION"]]),
    ("OPTIMIZE", &[&["FOR", "UNKNOWN"]]),
    ("ORDER", &[&["GROUP"]]),
    ("PARAMETERIZATION", &[&["FORCED"], &["SIMPLE"]]),
    ("ROBUST", &[&["PLAN"]]),
    ("USE", &[&["PLAN"]]),
];

const FOR_XML_OPTIONS: Options = &[
    ("AUTO", &[]),
    ("EXPLICIT", &[]),
    ("TYPE", &[]),
    ("ELEMENTS", &[&["XSINIL"], &["ABSENT"]]),
    ("BINARY", &[&["BASE64"]]),
];

const FOR_JSON_OPTIONS: Options = &[
    ("AUTO", &[]),
    ("PATH", &[]),
    ("INCLUDE_NULL_VALUES", &[]),
    ("WITHOUT_ARRAY_WRAPPER", &[]),
];

// py: parsers/tsql.py::TSQLParser.STATEMENT_PARSERS
// py: parsers/tsql.py::TSQLParser.NO_PAREN_FUNCTION_PARSERS
// py: parsers/tsql.py::TSQLParser.FUNCTION_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::Statement, Key::Token(TokenType::EXECUTE)) => parse_execute,
        (Table::NoParenFunction, Key::Str("NEXT")) => parse_next_value_for,
        (Table::FunctionParser, Key::Str("DATEPART")) => parse_datepart,
        (Table::FunctionParser, Key::Str("JSON_ARRAYAGG")) => parse_json_arrayagg,
        _ => return None,
    })
}

// py: parsers/tsql.py::TSQLParser.QUERY_MODIFIER_PARSERS
fn modifier(token: TokenType) -> Option<ModifierFn> {
    match token {
        TokenType::OPTION => Some(|p| Ok(("options", parse_options(p)?))),
        TokenType::FOR => Some(|p| Ok(("for_", parse_for(p)?.into()))),
        _ => None,
    }
}

// py: parsers/tsql.py::TSQLParser.RANGE_PARSERS
fn range(token: TokenType) -> Option<RangeFn> {
    match token {
        TokenType::DCOLON => Some(|p, this| {
            let expression = match p.parse_function(false, false, false)? {
                Some(function) => Some(function),
                None => p.parse_var(true, None, false)?,
            };
            let args = [("this", this.into()), ("expression", expression.into())];
            p.expression(Kind::ScopeResolution, args).map(Some)
        }),
        _ => None,
    }
}

// py: parsers/tsql.py::TSQLParser.COLUMN_OPERATORS
fn column_operator(token: TokenType) -> Option<ColumnOperatorFn> {
    match token {
        TokenType::DCOLON => Some(|p, this, to| {
            let is_type = to.is_some_and(|to| {
                p.ast.is(to, Kind::DataType)
                    && p.ast.this(to).as_dtype() != Some(DType::USERDEFINED)
            });
            let (kind, key) = match is_type {
                true => (Kind::Cast, "to"),
                false => (Kind::ScopeResolution, "expression"),
            };
            let args = [("this", this.into()), (key, to.into())];
            p.expression(kind, args).map(Some)
        }),
        _ => None,
    }
}

// ---- statements and clauses ----

// py: parsers/tsql.py::TSQLParser._parse_execute
fn parse_execute(p: &mut Parser) -> Res {
    let mut return_status = None;
    let index = p.index;
    if p.match_(TokenType::PARAMETER) {
        let param = p.parse_parameter()?;
        if p.match_(TokenType::EQ) {
            return_status = param;
        } else {
            p.retreat(index);
        }
    }
    let this = p.parse_table(TableArgs {
        schema: true,
        ..Default::default()
    })?;
    let expressions = p.parse_csv(|p| p.parse_expression())?;
    let args = [
        ("this", this.into()),
        ("expressions", expressions.into()),
        ("return_status", return_status.into()),
    ];
    let execute = p.expression(Kind::Execute, args)?;
    if !p.ast.name(execute).eq_ignore_ascii_case("sp_executesql") {
        return Ok(Some(execute));
    }
    let args = ["this", "expressions", "return_status"]
        .map(|key| (key, p.ast.get(execute, key).clone()));
    p.expression(Kind::ExecuteSql, args).map(Some)
}

// py: parsers/tsql.py::TSQLParser._parse_datepart
fn parse_datepart(p: &mut Parser) -> Res {
    let tokens = TokenSet::new(&[TokenType::IDENTIFIER]);
    let this = p.parse_var(false, Some(tokens), false)?;
    let expression = match p.match_(TokenType::COMMA) {
        true => Value::from(p.parse_bitwise()?),
        false => Value::Bool(false),
    };
    let name = this.map(|this| helpers::map_date_part(&mut p.ast, this, &p.dialect));
    let args = [("this", name.into()), ("expression", expression)];
    p.expression(Kind::Extract, args).map(Some)
}

// py: parsers/tsql.py::TSQLParser.FUNCTION_PARSERS
fn parse_json_arrayagg(p: &mut Parser) -> Res {
    let this = p.parse_bitwise()?;
    let order = p.parse_order(None, false, false)?;
    let null_handling = p.parse_on_handling("NULL", &["NULL", "ABSENT"])?;
    let args = [
        ("this", this.into()),
        ("order", order.into()),
        ("null_handling", null_handling),
    ];
    p.expression(Kind::JSONArrayAgg, args).map(Some)
}

// py: parser.py::Parser._parse_next_value_for
pub(crate) fn parse_next_value_for(p: &mut Parser) -> Res {
    if !p.match_text_seq(&["VALUE", "FOR"]) {
        p.retreat(p.index - 1);
        return Ok(None);
    }
    let this = p.parse_column()?;
    let order = match p.match_(TokenType::OVER) {
        true => Value::from(p.parse_wrapped(false, |p| p.parse_order(None, false, false))?),
        false => Value::Bool(false),
    };
    let args = [("this", this.into()), ("order", order)];
    p.expression(Kind::NextValueFor, args).map(Some)
}

// py: parsers/tsql.py::TSQLParser._parse_alter_table_set
fn parse_alter_table_set(p: &mut Parser) -> Res<NodeId> {
    p.parse_wrapped(false, |p| p.parse_alter_table_set_base())
}

// py: parsers/tsql.py::TSQLParser._parse_wrapped_select
fn parse_wrapped_select(p: &mut Parser, table: bool) -> Res {
    if p.match_(TokenType::MERGE) {
        let comments = p.prev_comments.clone();
        let merge = p.parse_merge()?;
        if let Some(merge) = merge {
            p.ast.add_comments(merge, &comments, true);
        }
        return Ok(merge);
    }
    p.parse_wrapped_select_base(table)
}

// py: parsers/tsql.py::TSQLParser._parse_dcolon
fn parse_dcolon(p: &mut Parser) -> Res {
    if p.has_curr() && p.flags.type_tokens.contains(p.curr_type()) {
        return p.parse_types(false, false, true, false);
    }
    match p.parse_function(false, false, false)? {
        Some(function) => Ok(Some(function)),
        None => p.parse_types(false, false, true, false),
    }
}

// py: parsers/tsql.py::TSQLParser._parse_options
fn parse_options(p: &mut Parser) -> Res<Value> {
    if !p.match_(TokenType::OPTION) {
        return Ok(Value::None);
    }
    let options = p.parse_wrapped_csv(false, |p| {
        let Some(option) = p.parse_var_from_options(OPTIONS, true)? else {
            return Ok(None);
        };
        p.match_(TokenType::EQ);
        let expression = p.parse_primary_or_var()?;
        let args = [("this", option.into()), ("expression", expression.into())];
        p.expression(Kind::QueryOption, args).map(Some)
    })?;
    Ok(options.into())
}

// py: parsers/tsql.py::TSQLParser._parse_key_value_option
fn parse_key_value_option(p: &mut Parser) -> Res<NodeId> {
    let this = p.parse_primary_or_var()?;
    let expression = match p.peek(TokenType::L_PAREN) {
        true => p.parse_wrapped(false, |p| p.parse_string())?,
        false => None,
    };
    let args = [("this", this.into()), ("expression", expression.into())];
    Ok(p.ast.create(Kind::XMLKeyValueOption, args))
}

// py: parsers/tsql.py::TSQLParser._parse_for_clause_option
fn parse_for_clause_option(p: &mut Parser, options: Options) -> Res {
    let this = match p.parse_var_from_options(options, false)? {
        Some(this) => this,
        None => parse_key_value_option(p)?,
    };
    p.expression(Kind::QueryOption, [("this", this.into())])
        .map(Some)
}

// py: parsers/tsql.py::TSQLParser._parse_for
fn parse_for(p: &mut Parser) -> Res {
    for (token, kind, options) in [
        (TokenType::XML, "XML", FOR_XML_OPTIONS),
        (TokenType::JSON, "JSON", FOR_JSON_OPTIONS),
    ] {
        if p.match_pair(TokenType::FOR, token) {
            let expressions = p.parse_csv(|p| parse_for_clause_option(p, options))?;
            let args = [("kind", kind.into()), ("expressions", expressions.into())];
            return p.expression(Kind::ForClause, args).map(Some);
        }
    }
    // FOR BROWSE is a bare keyword. BROWSE has no dedicated TokenType.
    if p.match_text_seq(&["FOR", "BROWSE"]) {
        let args = [("kind", "BROWSE".into())];
        return p.expression(Kind::ForClause, args).map(Some);
    }
    Ok(None)
}

// py: parsers/tsql.py::TSQLParser._parse_projections
fn parse_projections(p: &mut Parser) -> Res<(Vec<NodeId>, Option<Vec<NodeId>>)> {
    let (projections, _) = p.parse_projections_base()?;
    let mut converted = Vec::with_capacity(projections.len());
    for projection in projections {
        let target = match p.ast.is(projection, Kind::EQ) {
            true => p
                .ast
                .child(projection, "this")
                .filter(|&column| p.ast.is(column, Kind::Column)),
            false => None,
        };
        let converted_one = match (target, p.ast.child(projection, "expression")) {
            (Some(column), Some(expression)) => {
                let name = p.ast.child(column, "this").map(Name::Node);
                p.ast.alias_(expression, name, None, None, false)?
            }
            _ => projection,
        };
        converted.push(converted_one);
    }
    Ok((converted, None))
}

// py: parsers/tsql.py::TSQLParser._parse_commit_or_rollback
fn parse_commit_or_rollback(p: &mut Parser) -> Res {
    let rollback = p.prev_type() == TokenType::ROLLBACK;
    p.match_texts(&["TRAN", "TRANSACTION"]);
    let this = p.parse_id_var_default()?;
    if rollback {
        return p
            .expression(Kind::Rollback, [("this", this.into())])
            .map(Some);
    }
    let mut durability = Value::None;
    if p.match_pair(TokenType::WITH, TokenType::L_PAREN) {
        p.match_text_seq(&["DELAYED_DURABILITY"]);
        p.match_(TokenType::EQ);
        if p.match_text_seq(&["OFF"]) {
            durability = false.into();
        } else {
            p.match_(TokenType::ON);
            durability = true.into();
        }
        p.match_r_paren(None)?;
    }
    let args = [("this", this.into()), ("durability", durability)];
    p.expression(Kind::Commit, args).map(Some)
}

// py: parsers/tsql.py::TSQLParser._parse_transaction
fn parse_transaction(p: &mut Parser) -> Res {
    if !p.match_texts(&["TRAN", "TRANSACTION"]) {
        let start = p.prev().clone();
        return p.parse_as_command(&start).map(Some);
    }
    let this = p.parse_id_var_default()?;
    let transaction = p.expression(Kind::Transaction, [("this", this.into())])?;
    if p.match_text_seq(&["WITH", "MARK"]) {
        let mark = p.parse_string()?;
        p.ast.set(transaction, "mark", mark);
    }
    Ok(Some(transaction))
}

// py: parsers/tsql.py::TSQLParser._parse_returns
fn parse_returns(p: &mut Parser) -> Res<NodeId> {
    let tokens = p.flags.returns_table_tokens;
    let table = p.parse_id_var(false, tokens)?;
    let returns = p.parse_returns_base()?;
    p.ast.set(returns, "table", table);
    Ok(returns)
}

// py: parsers/tsql.py::TSQLParser._parse_convert
fn parse_convert(p: &mut Parser, _strict: bool, safe: Option<bool>) -> Res {
    let this = p.parse_types(false, false, true, false)?;
    p.match_(TokenType::COMMA);
    let mut args: Vec<Value> = vec![this.into()];
    let rest = p.parse_csv(|p| p.parse_assignment())?;
    args.extend(rest.into_iter().map(Value::Node));
    let convert = p.ast.from_arg_list(Kind::Convert, args);
    p.ast.set(convert, "safe", safe);
    Ok(Some(convert))
}

// py: parsers/tsql.py::TSQLParser._parse_column_def
fn parse_column_def(p: &mut Parser, this: Option<NodeId>, computed_column: bool) -> Res {
    let Some(this) = p.parse_column_def_base(this, computed_column)? else {
        return Ok(None);
    };
    if p.match_(TokenType::EQ) {
        let default = p.parse_disjunction()?;
        p.ast.set(this, "default", default);
    }
    let modes = p.flags.column_definition_modes.unwrap_or(&[]);
    if p.match_texts(modes) {
        let output = p.prev_text();
        p.ast.set(this, "output", output);
    }
    Ok(Some(this))
}

// py: parsers/tsql.py::TSQLParser._parse_user_defined_function
fn parse_user_defined_function(p: &mut Parser, kind: Option<TokenType>) -> Res {
    let this = p.parse_user_defined_function_base(kind)?;
    let is_udf = this.is_some_and(|this| p.ast.is(this, Kind::UserDefinedFunction));
    if kind == Some(TokenType::FUNCTION) || is_udf {
        return Ok(this);
    }
    if kind == Some(TokenType::PROCEDURE)
        && let Some(node) = this
    {
        let mut expressions = p.ast.expressions(node).to_vec();
        if expressions.is_empty() && !matches!(p.curr_type(), TokenType::ALIAS | TokenType::WITH) {
            let parsed = p.parse_csv(|p| p.parse_function_parameter())?;
            expressions = parsed.into_iter().map(Value::Node).collect();
        }
        let name = match p.ast.is(node, Kind::Table) {
            true => Value::Node(node),
            false => p.ast.this(node).clone(),
        };
        let wrapped = p.ast.get(node, "wrapped").clone();
        let args = [
            ("this", name),
            ("expressions", Value::List(expressions)),
            ("wrapped", wrapped),
        ];
        return p.expression(Kind::StoredProcedure, args).map(Some);
    }
    p.expression(Kind::UserDefinedFunction, [("this", this.into())])
        .map(Some)
}

// py: parsers/tsql.py::TSQLParser._parse_into
fn parse_into(p: &mut Parser) -> Res {
    let into = p.parse_into_clause_base()?;
    if let Some(into) = into
        && p.ast.is(into, Kind::Into)
        && let Some(table) = p.ast.find(into, &[Kind::Table], true)
        && let Some(identifier) = p.ast.child(table, "this")
        && p.ast.get(identifier, "temporary").truthy()
    {
        // Promote the temporary property from the Identifier to the Into expression
        p.ast.set(into, "temporary", true);
    }
    Ok(into)
}

// py: parsers/tsql.py::TSQLParser._parse_id_var
fn parse_id_var(p: &mut Parser, any_token: bool, tokens: Option<TokenSet>) -> Res {
    let is_temporary = p.match_(TokenType::HASH);
    let is_global = is_temporary && p.match_(TokenType::HASH);
    let this = p.parse_id_var_base(any_token, tokens)?;
    if let Some(this) = this {
        if is_global {
            p.ast.set(this, "global_", true);
        } else if is_temporary {
            p.ast.set(this, "temporary", true);
        }
    }
    Ok(this)
}

// py: parsers/tsql.py::TSQLParser._parse_table_part
fn parse_table_part(p: &mut Parser, schema: bool) -> Res {
    // Schema mode already skips function parsing; otherwise, '(' may start a bare table hint.
    if !schema && p.next_type() == TokenType::L_PAREN {
        let index = p.index;
        p.advance_by(2);
        let hints = p.flags.bare_table_hints.unwrap_or(&[]);
        let is_hint = p.match_texts(hints) && p.match_(TokenType::R_PAREN);
        p.retreat(index);
        if is_hint && let Some(this) = p.parse_id_var(false, None)? {
            return Ok(Some(this));
        }
    }
    p.parse_table_part_base(schema)
}

// py: parsers/tsql.py::TSQLParser._parse_table
fn parse_table(p: &mut Parser, args: TableArgs) -> Res {
    let alias_tokens = args.alias_tokens;
    let table = p.parse_table_base(args)?;
    if let Some(node) = table
        && p.ast.is(node, Kind::Table)
        && !p.ast.get(node, "hints").truthy()
        && let Some(alias) = p.ast.child(node, "alias")
        && let [Value::Node(hint)] = *p.ast.get(alias, "columns").items()
        && p.ast.is(hint, Kind::Identifier)
        && !p.ast.get(hint, "quoted").truthy()
        && p.flags
            .bare_table_hints
            .unwrap_or(&[])
            .contains(&p.ast.name(hint).to_uppercase().as_str())
        && p.ast
            .parts(node)?
            .iter()
            .all(|&part| p.ast.is(part, Kind::Identifier))
    {
        let name = p.ast.name(hint).to_owned();
        let var = p.ast.var(Name::Str(&name))?;
        let comments = p.ast.pop_comments(hint);
        p.ast.add_comments(var, &comments, false);
        p.ast.set(alias, "columns", Value::None);
        if !p.ast.get(alias, "this").truthy() {
            let comments = p.ast.pop_comments(alias);
            p.ast.add_comments(node, &comments, false);
            let table_alias = p.parse_table_alias(alias_tokens)?;
            p.ast.set(node, "alias", table_alias);
        }
        let expressions = vec![Value::Node(var)];
        let hint = p
            .ast
            .create(Kind::WithTableHint, [("expressions", expressions.into())]);
        p.ast.set(node, "hints", vec![hint]);
    }
    Ok(table)
}

// py: parsers/tsql.py::TSQLParser._parse_table_parts
fn parse_table_parts(p: &mut Parser, schema: bool, is_db_reference: bool, wildcard: bool) -> Res {
    let table = p.parse_table_parts_base(schema, is_db_reference, wildcard)?;
    strip_temporary_prefix(p, table);
    Ok(table)
}

/// The end of `_parse_table_parts`, which the fast path runs through too.
fn strip_temporary_prefix(p: &mut Parser, table: Option<NodeId>) {
    if let Some(node) = table
        && p.ast.is(node, Kind::Table)
        && let Some(identifier) = p.ast.child(node, "this")
        && p.ast.is(identifier, Kind::Identifier)
        && p.ast.name(node).starts_with('#')
    {
        let name = p.ast.name(node);
        let (name, flag) = match name.strip_prefix("##") {
            Some(rest) => (rest.to_owned(), "global_"),
            None => (name[1..].to_owned(), "temporary"),
        };
        p.ast.set(identifier, "this", name);
        p.ast.set(identifier, flag, true);
    }
}

// py: parsers/tsql.py::TSQLParser._parse_create
pub(super) fn parse_create(p: &mut Parser) -> Res {
    let create = p.parse_create_base()?;
    let Some(node) = create.filter(|&node| p.ast.is(node, Kind::Create)) else {
        return Ok(create);
    };
    let table = match p.ast.child(node, "this") {
        Some(schema) if p.ast.is(schema, Kind::Schema) => p.ast.child(schema, "this"),
        this => this,
    };
    let temporary = table
        .filter(|&table| p.ast.is(table, Kind::Table))
        .and_then(|table| p.ast.child(table, "this"))
        .is_some_and(|this| p.ast.get(this, "temporary").truthy());
    if temporary {
        if p.ast.child(node, "properties").is_none() {
            let empty = [("expressions", Value::List(Vec::new()))];
            let properties = p.ast.create(Kind::Properties, empty);
            p.ast.set(node, "properties", properties);
        }
        if let Some(properties) = p.ast.child(node, "properties") {
            let temporary = p.ast.create(Kind::TemporaryProperty, []);
            p.ast.append(properties, "expressions", temporary);
        }
    }
    Ok(create)
}

// py: parsers/tsql.py::TSQLParser._parse_if
fn parse_if(p: &mut Parser) -> Res {
    let this = p.parse_wrapped(true, |p| p.parse_expression())?;
    let on_true = p.parse_block()?;
    let on_false = match p.match_(TokenType::ELSE) {
        true => Value::from(p.parse_block()?),
        false => Value::Bool(false),
    };
    let args = [
        ("this", this.into()),
        ("true", on_true.into()),
        ("false", on_false),
    ];
    p.expression(Kind::IfBlock, args).map(Some)
}

// py: parsers/tsql.py::TSQLParser._parse_unique
fn parse_unique(p: &mut Parser) -> Res<NodeId> {
    let this = if p.match_texts(&["CLUSTERED", "NONCLUSTERED"]) {
        let name = p.prev_upper();
        p.run_constraint(&name)?
    } else {
        let id = p.parse_id_var(false, None)?;
        p.parse_schema(id)?
    };
    p.expression(Kind::UniqueColumnConstraint, [("this", this.into())])
}

// py: parsers/tsql.py::TSQLParser._parse_update
fn parse_update(p: &mut Parser) -> Res {
    let expression = p.parse_update_base()?;
    let options = parse_options(p)?;
    if let Some(expression) = expression {
        p.ast.set(expression, "options", options);
    }
    Ok(expression)
}

// py: parsers/tsql.py::TSQLParser._parse_partition
fn parse_partition(p: &mut Parser) -> Res {
    if !p.match_text_seq(&["WITH", "(", "PARTITIONS"]) {
        return Ok(None);
    }
    let expressions = p.parse_wrapped_csv(false, |p| {
        let low = p.parse_bitwise()?;
        let high = match p.match_text_seq(&["TO"]) {
            true => p.parse_bitwise()?,
            false => None,
        };
        match high {
            Some(high) => {
                let args = [("this", low.into()), ("expression", high.into())];
                p.expression(Kind::PartitionRange, args).map(Some)
            }
            None => Ok(low),
        }
    })?;
    let partition = p.expression(Kind::Partition, [("expressions", expressions.into())])?;
    p.match_r_paren(None)?;
    Ok(Some(partition))
}

// py: parsers/tsql.py::TSQLParser._parse_alter_table_alter
fn parse_alter_table_alter(p: &mut Parser) -> Res {
    let expression = p.parse_alter_table_alter_base()?;
    if let Some(node) = expression {
        if let Some(collation) = p.ast.child(node, "collate")
            && p.ast.is(collation, Kind::Column)
            && let Some(identifier) = p.ast.child(collation, "this")
            && p.ast.is(identifier, Kind::Identifier)
        {
            let name = p.ast.name(identifier).to_owned();
            let var = p.ast.var(Name::Str(&name))?;
            p.ast.set(collation, "this", var);
        }
        if p.ast.get(node, "dtype").truthy() {
            if p.match_pair(TokenType::NOT, TokenType::NULL) {
                p.ast.set(node, "allow_null", false);
            } else if p.match_(TokenType::NULL) {
                p.ast.set(node, "allow_null", true);
            }
        }
    }
    Ok(expression)
}

// ---- FUNCTIONS ----

// py: parsers/tsql.py::TSQLParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "CHARINDEX" => |p, args| {
            let pair = [
                ("this", seq(&args, 1)),
                ("substr", seq(&args, 0)),
                ("position", seq(&args, 2)),
            ];
            Ok(p.ast.create(Kind::StrPosition, pair))
        },
        "COUNT" => |p, args| Ok(count(p, &args, false)),
        "COUNT_BIG" => |p, args| Ok(count(p, &args, true)),
        "DATEADD" => |p, args| {
            Ok(helpers::build_date_delta(
                &mut p.ast,
                &args,
                Kind::DateAdd,
                &DATE_DELTA_INTERVAL,
                Some("DAY"),
                false,
            ))
        },
        "DATEDIFF" => |p, args| build_date_delta(p, &args, false),
        "DATEDIFF_BIG" => |p, args| build_date_delta(p, &args, true),
        "DATENAME" => build_datename,
        "DATETIMEFROMPARTS" => |p, args| {
            let keys = ["year", "month", "day", "hour", "min", "sec", "milli"];
            Ok(positional(p, Kind::TimestampFromParts, keys, &args))
        },
        "DATETRUNC" => build_datetrunc,
        "DAY" => |p, args| Ok(date_part_of(p, Kind::Day, &args)),
        "EOMONTH" => build_eomonth,
        "FORMAT" => build_format,
        "HASHBYTES" => build_hashbytes,
        "ISNULL" => |p, args| {
            let pair = [
                ("this", seq(&args, 0)),
                ("expressions", rest(&args, 1)),
                ("is_null", true.into()),
            ];
            Ok(p.ast.create(Kind::Coalesce, pair))
        },
        "JSON_QUERY" => build_json_query,
        "JSON_VALUE" => |p, args| {
            crate::parser::port::json_with_path(p, Kind::JSONExtractScalar, args)
        },
        "LEN" => |p, args| build_with_arg_as_text(p, Kind::Length, &args),
        "LEFT" => |p, args| build_with_arg_as_text(p, Kind::Left, &args),
        "MONTH" => |p, args| Ok(date_part_of(p, Kind::Month, &args)),
        "RIGHT" => |p, args| build_with_arg_as_text(p, Kind::Right, &args),
        "PARSENAME" => build_parsename,
        "SQUARE" => |p, args| {
            let two = p.ast.number("2");
            let pair = [("this", seq(&args, 0)), ("expression", two.into())];
            Ok(p.ast.create(Kind::Pow, pair))
        },
        "TIMEFROMPARTS" => |p, args| {
            let keys = ["hour", "min", "sec", "fractions", "precision"];
            Ok(positional(p, Kind::TimeFromParts, keys, &args))
        },
        "YEAR" => |p, args| Ok(date_part_of(p, Kind::Year, &args)),
        _ => return None,
    })
}

/// `seq_get(args, index)`.
fn seq(args: &[NodeId], index: usize) -> Value {
    args.get(index).copied().into()
}

/// `args[from:]`.
fn rest(args: &[NodeId], from: usize) -> Value {
    args.get(from..).unwrap_or(&[]).to_vec().into()
}

/// A node whose `keys` are the arguments in order.
fn positional<const N: usize>(
    p: &mut Parser,
    kind: Kind,
    keys: [&'static str; N],
    args: &[NodeId],
) -> NodeId {
    let mut index = 0;
    let pairs = keys.map(|key| {
        let pair = (key, seq(args, index));
        index += 1;
        pair
    });
    p.ast.create(kind, pairs)
}

fn count(p: &mut Parser, args: &[NodeId], big_int: bool) -> NodeId {
    let pair = [
        ("this", seq(args, 0)),
        ("expressions", rest(args, 1)),
        ("big_int", big_int.into()),
    ];
    p.ast.create(Kind::Count, pair)
}

/// `kind(this=exp.TsOrDsToDate(this=..., default_date='1900-01-01'))`.
fn date_part_of(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    let default = p.ast.string("1900-01-01");
    let pair = [("this", seq(args, 0)), ("default_date", default.into())];
    let date = p.ast.create(Kind::TsOrDsToDate, pair);
    p.ast.create(kind, [("this", date.into())])
}

/// `Dialect.TIME_MAPPING` of `TSQL` and its siblings, with `extra` on top.
fn mapping(pairs: &[(&str, &str)], extra: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .chain(extra)
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

/// `exp.Literal.string(format_time(text, mapping))`, `None` printing as `'None'`.
fn formatted(p: &mut Parser, text: &str, mapping: &HashMap<String, String>) -> NodeId {
    let converted = format_time(text, mapping, None);
    p.ast.string(converted.as_deref().unwrap_or("None"))
}

fn cast_to(p: &mut Parser, node: NodeId, to: DType) -> Res<NodeId> {
    Ok(p.ast.cast(node, &Value::DType(to), &[], true)?)
}

// py: parsers/tsql.py::_build_formatted_time
fn build_datename(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let format = match args.first() {
        Some(&fmt) => {
            let text = p.ast.name(fmt).to_lowercase();
            let tsql = Dialect::get_or_raise("tsql")?;
            let mapping = mapping(tsql.time_mapping, &FULL_FORMAT_TIME_MAPPING);
            Some(formatted(p, &text, &mapping))
        }
        None => None,
    };
    let this = match args.get(1) {
        Some(&this) => Some(cast_to(p, this, DType::DATETIME2)?),
        None => None,
    };
    let pair = [("this", this.into()), ("format", format.into())];
    Ok(p.ast.create(Kind::TimeToStr, pair))
}

/// `DATE_FMT_RE.search(text)`.
fn has_date_format(text: &str) -> bool {
    let fraction = |c: char| matches!(c, 'f' | 'F');
    text.contains(|c| "dDmMyYhHsS".contains(c))
        || text
            .chars()
            .zip(text.chars().skip(1))
            .any(|(a, b)| fraction(a) && fraction(b))
}

// py: parsers/tsql.py::_build_format
fn build_format(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let fmt = args.get(1).copied();
    let number_format = fmt.is_some_and(|fmt| {
        let name = p.ast.name(fmt);
        matches!(name, "N" | "C") || !has_date_format(name)
    });
    let (kind, format) = match (number_format, fmt) {
        (true, _) => (Kind::NumberToStr, fmt),
        (false, Some(fmt)) => {
            let text = p.ast.name(fmt).to_owned();
            let tsql = Dialect::get_or_raise("tsql")?;
            let table = match text.chars().count() {
                1 => tsql.format_time_mapping.unwrap_or(&[]),
                _ => tsql.time_mapping,
            };
            let format = formatted(p, &text, &mapping(table, &[]));
            (Kind::TimeToStr, Some(format))
        }
        (false, None) => (Kind::TimeToStr, None),
    };
    let pair = [
        ("this", seq(&args, 0)),
        ("format", format.into()),
        ("culture", seq(&args, 2)),
    ];
    Ok(p.ast.create(kind, pair))
}

// py: parsers/tsql.py::_build_eomonth
fn build_eomonth(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let date = p.ast.create(Kind::TsOrDsToDate, [("this", seq(&args, 0))]);
    let this = match args.get(1) {
        None => date,
        Some(&month_lag) => {
            let unit = p.ast.var(Name::Str("month"))?;
            let pair = [
                ("this", date.into()),
                ("expression", month_lag.into()),
                ("unit", unit.into()),
            ];
            p.ast.create(Kind::DateAdd, pair)
        }
    };
    Ok(p.ast.create(Kind::LastDay, [("this", this.into())]))
}

// py: parsers/tsql.py::_build_hashbytes
fn build_hashbytes(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let &[kind, data] = args.as_slice() else {
        let message = match args.len() {
            0 | 1 => format!(
                "not enough values to unpack (expected 2, got {})",
                args.len()
            ),
            _ => "too many values to unpack (expected 2)".to_owned(),
        };
        return Err(SqlglotError::Value(message));
    };
    let name = match p.ast.is_string(kind) {
        true => p.ast.name(kind).to_uppercase(),
        false => String::new(),
    };
    let (target, length) = match name.as_str() {
        "MD5" => (Kind::MD5, None),
        "SHA" | "SHA1" => (Kind::SHA1Digest, None),
        "SHA2_256" => (Kind::SHA2Digest, Some("256")),
        "SHA2_512" => (Kind::SHA2Digest, Some("512")),
        _ => {
            let copies = [kind, data].map(|arg| Value::Node(p.ast.copy(arg)));
            let pair = [
                ("this", "HASHBYTES".into()),
                ("expressions", copies.to_vec().into()),
            ];
            return Ok(p.ast.create(Kind::Anonymous, pair));
        }
    };
    let length = length.map(|length| p.ast.number(length));
    let node = p.ast.create(target, [("this", data.into())]);
    if let Some(length) = length {
        p.ast.set(node, "length", length);
    }
    Ok(node)
}

/// `datetime.date(1900, 1, 1) + timedelta(days)` as `%F`.
fn days_from_1900(days: &str) -> Res<String> {
    // Days from 0000-03-01 to 1900-01-01, and the range `datetime.date` holds.
    const EPOCH_1900: i64 = 693_901;
    const FIRST: i64 = -693_595;
    const LAST: i64 = 2_958_463;
    let days: i64 = days
        .parse()
        .ok()
        .filter(|days| (FIRST..=LAST).contains(days))
        .ok_or_else(|| SqlglotError::Value("date value out of range".to_owned()))?;
    let z = days + EPOCH_1900;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    Ok(format!("{year:04}-{month:02}-{day:02}"))
}

// py: parsers/tsql.py::_build_date_delta
fn build_date_delta(p: &mut Parser, args: &[NodeId], big_int: bool) -> Res<NodeId> {
    let unit = args.first().copied();
    let unit = match unit {
        Some(unit) => {
            let name = p.ast.name(unit).to_owned();
            let lower = name.to_lowercase();
            let mapped = DATE_DELTA_INTERVAL.iter().find(|(key, _)| *key == lower);
            let name = mapped.map_or(name.as_str(), |(_, value)| value);
            Some(p.ast.var(Name::Str(name))?)
        }
        None => None,
    };
    let mut start = args.get(1).copied();
    let this = seq(args, 2);
    if let Some(number) = start
        && p.ast.is_number(number)
    {
        // Numeric types are valid DATETIME values
        match p.ast.is_int(number) {
            true => {
                let PyScalar::Int(days) = p.ast.to_py(number)? else {
                    return Err(crate::not_ported("parsers/tsql.py::_build_date_delta"));
                };
                let adds = days_from_1900(&days)?;
                start = Some(p.ast.string(&adds));
            }
            false => {
                let pair = [
                    ("this", this),
                    ("expression", number.into()),
                    ("unit", unit.into()),
                    ("big_int", big_int.into()),
                ];
                return Ok(p.ast.create(Kind::DateDiff, pair));
            }
        }
    }
    let this = p.ast.create(Kind::TimeStrToTime, [("this", this)]);
    let expression = p
        .ast
        .create(Kind::TimeStrToTime, [("this", start.into())]);
    let pair = [
        ("this", this.into()),
        ("expression", expression.into()),
        ("unit", unit.into()),
        ("big_int", big_int.into()),
    ];
    Ok(p.ast.create(Kind::DateDiff, pair))
}

// py: parsers/tsql.py::_build_with_arg_as_text
fn build_with_arg_as_text(p: &mut Parser, kind: Kind, args: &[NodeId]) -> Res<NodeId> {
    let this = match args.first() {
        Some(&this) if !p.ast.is_string(this) => Some(cast_to(p, this, DType::TEXT)?),
        this => this.copied(),
    };
    let node = p.ast.create(kind, [("this", this.into())]);
    if let Some(&expression) = args.get(1) {
        p.ast.set(node, "expression", expression);
    }
    Ok(node)
}

/// `str(total - part_index.to_py())`, where the literal is an `int` or a `Decimal`.
fn part_number(p: &mut Parser, total: i128, part_index: NodeId) -> Res<NodeId> {
    if p.ast.is_string(part_index) {
        let message = "unsupported operand type(s) for -: 'int' and 'str'";
        return Err(SqlglotError::Value(message.to_owned()));
    }
    let text = p.ast.name(part_index);
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let difference = u32::try_from(fraction.len())
        .ok()
        .and_then(|places| 10_i128.checked_pow(places))
        .and_then(|scale| {
            let value: i128 = format!("{whole}{fraction}").parse().ok()?;
            Some((total.checked_mul(scale)?.checked_sub(value)?, scale))
        });
    // exponents and more than 128 bits
    let Some((difference, scale)) = difference else {
        return Err(crate::not_ported("parsers/tsql.py::_build_parsename"));
    };
    let sign = if difference < 0 { "-" } else { "" };
    let (units, rest) = (
        difference.unsigned_abs() / scale.unsigned_abs(),
        difference.unsigned_abs() % scale.unsigned_abs(),
    );
    let text = match fraction.len() {
        0 => format!("{sign}{units}"),
        places => format!("{sign}{units}.{rest:0places$}"),
    };
    Ok(p.ast.number(&text))
}

// py: parsers/tsql.py::_build_parsename
fn build_parsename(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    if let &[this, part_index] = args.as_slice()
        && p.ast.is(this, Kind::Literal)
        && p.ast.is(part_index, Kind::Literal)
    {
        let split_count = p.ast.name(this).split('.').count();
        if split_count <= 4 {
            let part = part_number(p, split_count as i128 + 1, part_index)?;
            let delimiter = p.ast.string(".");
            let pair = [
                ("this", this.into()),
                ("delimiter", delimiter.into()),
                ("part_index", part.into()),
            ];
            return Ok(p.ast.create(Kind::SplitPart, pair));
        }
    }
    let pair = [("this", "PARSENAME".into()), ("expressions", args.into())];
    Ok(p.ast.create(Kind::Anonymous, pair))
}

// py: parsers/tsql.py::_build_json_query
fn build_json_query(p: &mut Parser, mut args: Vec<NodeId>) -> Res<NodeId> {
    if args.len() == 1 {
        // The default value for path is '$', so JSON_QUERY returns the input expression
        args.push(p.ast.string("$"));
    }
    let node = crate::parser::port::json_with_path(p, Kind::JSONExtract, args)?;
    p.ast.set(node, "json_query", true);
    Ok(node)
}

// py: parsers/tsql.py::_build_datetrunc
fn build_datetrunc(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let mut unit = args.first().copied();
    let this = match args.get(1) {
        Some(&this) if p.ast.is_string(this) => Some(cast_to(p, this, DType::DATETIME2)?),
        this => this.copied(),
    };
    // Assume the default DATEFIRST = 7, so that weeks start on Sunday
    if unit.is_some_and(|unit| {
        matches!(
            p.ast.name(unit).to_uppercase().as_str(),
            "WEEK" | "WK" | "WW"
        )
    }) {
        let day = p.ast.var(Name::Str("SUNDAY"))?;
        unit = Some(p.ast.create(Kind::WeekStart, [("this", day.into())]));
    }
    let pair = [("this", this.into()), ("unit", unit.into())];
    Ok(p.ast.create(Kind::TimestampTrunc, pair))
}
