use std::collections::HashMap;
use std::ops::Range;

use super::{ColumnOperatorFn, FunctionFn, Key, ModifierFn, ParseFn, ParserPort, RangeFn, Table};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::{Dialect, TokenSet, helpers, statement_word};
use crate::errors::SqlglotError;
use crate::expressions::{Name, PyScalar};
use crate::parser::query::TableArgs;
use crate::parser::query::count_sum;
use crate::parser::{Parser, ParserHooks, Res};
use crate::time::format_time;
use crate::tokens::{Token, TokenType};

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

/// The argument count, after the args a builder pops first.
pub(crate) fn builder_arg_count(p: &Parser, name: &str, args: &[NodeId]) -> usize {
    let pops = name == "HASHBYTES"
        && p.class
            .lineage()
            .contains(&crate::dialects::ParserClass::TSQL)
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
    // LEVENSHTEIN_LESS_EQUAL pops its last argument.
    let popped = name == "LEVENSHTEIN_LESS_EQUAL"
        && p.class
            .lineage()
            .contains(&crate::dialects::ParserClass::Postgres);
    args.len().saturating_sub(usize::from(pops || popped))
}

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
            node!(p, Kind::ScopeResolution, this, expression).map(Some)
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
    // `EXEC ('..')` is SQL, not the name of a procedure
    let this = match p.is_tsql() && p.peek(TokenType::L_PAREN) {
        true => p.parse_primary()?,
        false => p.parse_table(TableArgs {
            schema: true,
            ..Default::default()
        })?,
    };
    // The next statement is no argument
    let expressions = p.parse_csv(|p| match p.reserved() {
        true => Ok(None),
        false => p.parse_expression(),
    })?;
    let execute = node!(p, Kind::Execute, this, expressions, return_status)?;
    if !p.ast.name(execute).eq_ignore_ascii_case("sp_executesql") {
        return Ok(Some(execute));
    }
    let args =
        ["this", "expressions", "return_status"].map(|key| (key, p.ast.get(execute, key).clone()));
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
    node!(p, Kind::Extract, this = name, expression).map(Some)
}

// py: parsers/tsql.py::TSQLParser.FUNCTION_PARSERS
fn parse_json_arrayagg(p: &mut Parser) -> Res {
    let this = p.parse_bitwise()?;
    let order = p.parse_order(None, false, true)?;
    let null_handling = p.parse_on_handling("NULL", &["NULL", "ABSENT"])?;
    node!(p, Kind::JSONArrayAgg, this, order, null_handling).map(Some)
}

// py: parser.py::Parser._parse_next_value_for
pub(crate) fn parse_next_value_for(p: &mut Parser) -> Res {
    if !p.match_text_seq(&["VALUE", "FOR"]) {
        p.retreat(p.index - 1);
        return Ok(None);
    }
    let this = p.parse_column()?;
    let order = match p.match_(TokenType::OVER) {
        true => Value::from(p.parse_wrapped(false, |p| p.parse_order(None, false, true))?),
        false => Value::Bool(false),
    };
    node!(p, Kind::NextValueFor, this, order).map(Some)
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
        node!(p, Kind::QueryOption, this = option, expression).map(Some)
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
    Ok(make!(p.ast, Kind::XMLKeyValueOption, this, expression))
}

// py: parsers/tsql.py::TSQLParser._parse_for_clause_option
fn parse_for_clause_option(p: &mut Parser, options: Options) -> Res {
    let this = match p.parse_var_from_options(options, false)? {
        Some(this) => this,
        None => parse_key_value_option(p)?,
    };
    node!(p, Kind::QueryOption, this).map(Some)
}

// py: parsers/tsql.py::TSQLParser._parse_for
fn parse_for(p: &mut Parser) -> Res {
    for (token, kind, options) in [
        (TokenType::XML, "XML", FOR_XML_OPTIONS),
        (TokenType::JSON, "JSON", FOR_JSON_OPTIONS),
    ] {
        if p.match_pair(TokenType::FOR, token) {
            let expressions = p.parse_csv(|p| parse_for_clause_option(p, options))?;
            return node!(p, Kind::ForClause, kind, expressions).map(Some);
        }
    }
    // FOR BROWSE is a bare keyword. BROWSE has no dedicated TokenType.
    if p.match_text_seq(&["FOR", "BROWSE"]) {
        return node!(p, Kind::ForClause, kind = "BROWSE").map(Some);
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
        return node!(p, Kind::Rollback, this).map(Some);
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
    node!(p, Kind::Commit, this, durability).map(Some)
}

// py: parsers/tsql.py::TSQLParser._parse_transaction
fn parse_transaction(p: &mut Parser) -> Res {
    if !p.match_texts(&["TRAN", "TRANSACTION"]) {
        if !p.is_tsql() {
            let start = p.prev().clone();
            return p.parse_as_command(&start).map(Some);
        }
        return parse_begin(p).map(Some);
    }
    let this = p.parse_id_var_default()?;
    let transaction = node!(p, Kind::Transaction, this)?;
    if p.match_text_seq(&["WITH", "MARK"]) {
        let mark = p.parse_string()?;
        p.ast.set(transaction, "mark", mark);
    }
    Ok(Some(transaction))
}

/// The keyword of a statement which drops or deletes, if `tokens[i]` starts one: not a variable,
/// a permission, a trigger event or a foreign key action.
pub(crate) fn destructive(tokens: &[Token], i: usize) -> Option<&'static str> {
    let word = |at: usize| match tokens.get(at) {
        Some(token) if !matches!(token.token_type, TokenType::STRING | TokenType::IDENTIFIER) => {
            token.text.to_ascii_uppercase()
        }
        // A quoted name is no keyword, nor the end of the statement
        Some(_) => "\"".to_owned(),
        None => String::new(),
    };
    let next = word(i + 1);
    // `ALTER ROLE r DROP MEMBER u` drops no object
    let kept = |object: &str, part: &str| next == part && i > 1 && word(i - 2) == object;
    let keyword = match word(i).as_str() {
        "DELETE" if !matches!(next.as_str(), "CASCADE" | "NO" | "SET" | "RESTRICT") => "DELETE",
        "DROP"
            if !kept("ROLE", "MEMBER")
                && !kept("LOGIN", "CREDENTIAL")
                && !drops_property(tokens, i) =>
        {
            "DROP"
        }
        // Not the function
        "TRUNCATE" if next != "(" => "TRUNCATE",
        "ALTER" if next == "TABLE" => "ALTER",
        "MERGE" if !matches!(next.as_str(), "JOIN" | "UNION" | "RANGE" | "," | ")") => "MERGE",
        _ => return None,
    };
    let previous = i.checked_sub(1).map(word).unwrap_or_default();
    // Not `FULL` and the like for `DELETE`: `SET RECOVERY FULL` ends before one.
    // `REVOKE GRANT OPTION FOR DELETE`
    let option = previous == "FOR" && i > 1 && word(i - 2) == "OPTION";
    let part = match keyword {
        // The last four name a trigger's event only before these: `after` may be an alias
        "DELETE" => match previous.as_str() {
            "THEN" => true,
            "AFTER" | "BEFORE" | "FOR" | "OF" => {
                matches!(next.as_str(), "" | ";" | "," | "AS" | "NOT")
                    || (next == "WITH" && (word(i + 2) == "APPEND" || word(i + 3) == "STATE"))
            }
            _ => false,
        },
        "MERGE" => ["INNER", "LEFT", "RIGHT", "FULL", "OUTER"].contains(&previous.as_str()),
        "ALTER" => previous == "OR",
        _ => false,
    };
    (!part
        && !option
        && !matches!(
            previous.as_str(),
            "," | "." | "@" | "GRANT" | "DENY" | "REVOKE" | "|>"
        ))
    .then_some(keyword)
}

/// The words which make no `BEGIN` before them a block.
pub const NOT_BLOCKS: &[&str] = &[
    "TRAN",
    "TRANSACTION",
    "DISTRIBUTED",
    "DIALOG",
    "CONVERSATION",
];

/// The text of `token` as a keyword: a quoted token is none.
pub fn keyword(token: &Token) -> &[u8] {
    match token.token_type {
        TokenType::STRING
        | TokenType::IDENTIFIER
        | TokenType::NATIONAL_STRING
        | TokenType::RAW_STRING
        | TokenType::HEREDOC_STRING
        | TokenType::UNICODE_STRING
        | TokenType::UNICODE_IDENTIFIER => b"",
        _ => token.text.as_bytes(),
    }
}

/// Whether the token at `at` is the keyword `word`.
fn is(tokens: &[Token], at: usize, word: &str) -> bool {
    tokens
        .get(at)
        .is_some_and(|token| keyword(token).eq_ignore_ascii_case(word.as_bytes()))
}

/// The word at `i`, if a statement can start with it there.
pub(crate) fn starter(tokens: &[Token], i: usize) -> Option<&'static str> {
    let token = tokens.get(i)?;
    if i > 0 && tokens[i - 1].token_type == TokenType::DOT {
        return None;
    }
    let text = keyword(token);
    let Some(word) = statement_word(text) else {
        // One token to the tokenizer
        return text
            .eq_ignore_ascii_case(b"UPDATE STATISTICS")
            .then_some("UPDATE");
    };
    // Where an operand or a name stands, no statement starts: `SELECT a, copy INTO #t`
    if let Some(last) = i.checked_sub(1)
        && word != "GO"
        // a reserved word on its own line is a statement after a stray comma, not a name
        && (expects_operand(tokens, last) && (!reserved(word) || tokens[last].line == token.line)
            || tokens[last].token_type == TokenType::ALIAS && !reserved(word))
    {
        return None;
    }
    let next = tokens.get(i + 1);
    let starts = match word {
        // Not reserved, or `ADD` of an `ALTER`: what follows says whether a statement starts
        "ADD" => ["SIGNATURE", "SENSITIVITY", "COUNTER"]
            .iter()
            .any(|word| is(tokens, i + 1, word)),
        "BULK" => is(tokens, i + 1, "INSERT"),
        "COPY" => is(tokens, i + 1, "INTO"),
        "DISABLE" | "ENABLE" => is(tokens, i + 1, "TRIGGER"),
        // Not reserved: only on a line of its own, `SELECT 1 explain` names a column
        "EXPLAIN" => {
            i > 0
                && tokens[i - 1].line < token.line
                && tokens[i - 1].token_type != TokenType::ALIAS
                && ["SELECT", "WITH", "WITH_RECOMMENDATIONS"]
                    .iter()
                    .any(|word| is(tokens, i + 1, word))
        }
        "GET" | "MOVE" => is(tokens, i + 1, "CONVERSATION"),
        "RECEIVE" => next.is_some_and(|next| {
            let text = next.text.as_bytes();
            is(tokens, i + 1, "TOP")
                || matches!(text.first(), Some(b'*' | b'@'))
                || ["conversation_", "message_", "service_"]
                    .iter()
                    .any(|prefix| {
                        text.get(..prefix.len())
                            .is_some_and(|start| start.eq_ignore_ascii_case(prefix.as_bytes()))
                    })
        }),
        "RENAME" => is(tokens, i + 1, "OBJECT") || is(tokens, i + 1, "DATABASE"),
        "SEND" => is(tokens, i + 1, "ON") && is(tokens, i + 2, "CONVERSATION"),
        "GO" => i == 0 || tokens[i - 1].line < token.line,
        "DROP" => !drops_property(tokens, i),
        // `DROP TABLE IF EXISTS t` is no `IF`: its `EXISTS` takes a query in parentheses
        "IF" => !is(tokens, i + 1, "EXISTS") || is(tokens, i + 2, "("),
        // A cursor's, not `OFFSET`'s `FETCH FIRST 1 ROWS ONLY`
        "FETCH" => {
            is(tokens, i + 2, "FROM") || !(is(tokens, i + 3, "ROWS") || is(tokens, i + 3, "ROW"))
        }
        // Not reserved: with its number, or alone where it names nothing, unlike in `SELECT throw`
        // and `FROM t throw` on one line
        "THROW" => {
            use TokenType::{ALIAS, BEGIN, COMMA, END, FROM, JOIN, SELECT, SEMICOLON};
            let names =
                |at: usize| matches!(tokens[at].token_type, ALIAS | COMMA | FROM | JOIN | SELECT);
            let joined = i > 0 && tokens[i - 1].line == token.line;
            let alias = joined && !matches!(tokens[i - 1].token_type, BEGIN | END | SEMICOLON) && {
                // The head of `FROM s.t throw`, as `TRUNCATE TABLE s.t THROW` names nothing
                let mut head = i - 1;
                while head >= 2 && tokens[head - 1].token_type == TokenType::DOT {
                    head -= 2;
                }
                names(i - 1) || head > 0 && names(head - 1)
            };
            next.map_or(!alias, |next| match next.token_type {
                SEMICOLON | END => !alias,
                TokenType::NUMBER => true,
                _ => next.text.as_bytes().first() == Some(&b'@'),
            })
        }
        // A common table, not `WITH (NOLOCK)`
        "WITH" => {
            is(tokens, i + 1, "XMLNAMESPACES")
                || is(tokens, i + 2, "AS") && is(tokens, i + 3, "(")
                || is(tokens, i + 2, "(") && !is(tokens, i + 1, "(")
        }
        _ => true,
    };
    starts.then_some(word)
}

/// Whether an operand or a name follows `tokens[at]`.
fn expects_operand(tokens: &[Token], at: usize) -> bool {
    use TokenType::*;
    match tokens[at].token_type {
        COMMA | L_PAREN | SELECT | DISTINCT | WHERE | HAVING | ORDER_BY | GROUP_BY | FROM
        | JOIN | INTO | SET | WHEN | THEN | CASE | AND | OR | NOT | EQ | NEQ | LT | LTE | GT
        | GTE | PLUS | DASH | SLASH | MOD | AMP | PIPE | CARET | DPIPE | LIKE | IN | BETWEEN => {
            true
        }
        // a product's, not `SELECT *`
        STAR => at > 0 && matches!(tokens[at - 1].token_type, VAR | IDENTIFIER | STRING),
        NUMBER => at > 0 && is(tokens, at - 1, "TOP"),
        _ => false,
    }
}

/// Whether T-SQL reserves this word of `statement_word`, so it names nothing unquoted.
fn reserved(word: &str) -> bool {
    !matches!(
        word,
        "COPY"
            | "DISABLE"
            | "ENABLE"
            | "EXPLAIN"
            | "GET"
            | "MOVE"
            | "RECEIVE"
            | "RENAME"
            | "SEND"
            | "THROW"
    )
}

/// `DROP` before these drops a property or a part, no object: `ALTER COLUMN c DROP PERSISTED`.
fn drops_property(tokens: &[Token], i: usize) -> bool {
    [
        "(",
        "PERSISTED",
        "MASKED",
        "NOT",
        "ROWGUIDCOL",
        "SPARSE",
        "HIDDEN",
        "STATISTICAL_SEMANTICS",
    ]
    .iter()
    .any(|word| is(tokens, i + 1, word))
}

/// Whether what starts at `i` is a part of `CREATE SCHEMA`, not a statement after it.
pub(crate) fn schema_element(tokens: &[Token], i: usize) -> bool {
    ["GRANT", "DENY", "REVOKE"]
        .iter()
        .any(|word| is(tokens, i, word))
        || is(tokens, i, "CREATE") && (is(tokens, i + 1, "TABLE") || is(tokens, i + 1, "VIEW"))
}

/// The end of the procedure's name where a batch starts with a call without `EXEC`, as
/// `sp_who` or `db.dbo.p 'x', 1`. `first`: `tokens` starts the script.
pub(crate) fn batch_call(tokens: &[Token], i: usize, first: bool) -> Option<usize> {
    use TokenType::{IDENTIFIER, NATIONAL_STRING, NUMBER, PARAMETER, SEMICOLON, STRING, VAR};
    let is_type = |at: usize, types: &[TokenType]| {
        tokens
            .get(at)
            .is_some_and(|token| types.contains(&token.token_type))
    };
    if !(first && i == 0 || after_go(tokens, i))
        || !is_type(i, &[VAR, IDENTIFIER])
        || starter(tokens, i).is_some()
        || labels(tokens, i)
    {
        return None;
    }
    let mut end = i + 1;
    while is_type(end, &[TokenType::DOT]) {
        while is_type(end, &[TokenType::DOT]) {
            end += 1;
        }
        end += 1;
    }
    let argument = [
        VAR,
        IDENTIFIER,
        STRING,
        NATIONAL_STRING,
        NUMBER,
        PARAMETER,
        SEMICOLON,
    ];
    (end <= tokens.len()
        && (end == tokens.len() || is_type(end, &argument) || follows(tokens, end)))
    .then_some(end)
}

/// Whether `label:` is at `i`. The `:` of `JSON_OBJECT(a:b)` follows a `(` or `,`, or precedes a
/// value.
pub(crate) fn labels(tokens: &[Token], i: usize) -> bool {
    let is_type = |at: usize, types: &[TokenType]| {
        tokens
            .get(at)
            .is_some_and(|token| types.contains(&token.token_type))
    };
    is_type(i + 1, &[TokenType::COLON])
        && !(i > 0
            && is_type(
                i - 1,
                &[TokenType::L_PAREN, TokenType::COMMA, TokenType::DOT],
            ))
        && tokens.get(i).is_some_and(|token| {
            keyword(token)
                .first()
                .is_some_and(|&first| first.is_ascii_alphabetic() || first == b'_')
        })
        && (tokens.get(i + 2).is_none()
            || is_type(i + 2, &[TokenType::SEMICOLON])
            || starter(tokens, i + 2).is_some()
            || is_type(i + 3, &[TokenType::COLON]))
}

/// Whether the token at `i` is on a line after a `GO [count]`, where a batch starts.
fn after_go(tokens: &[Token], i: usize) -> bool {
    let Some(last) = i.checked_sub(1) else {
        return false;
    };
    let count = tokens[last].token_type == TokenType::NUMBER;
    tokens
        .get(i)
        .is_some_and(|token| token.line > tokens[last].line)
        && last
            .checked_sub(usize::from(count))
            .is_some_and(|go| starter(tokens, go) == Some("GO"))
}

/// Whether a statement may follow another at `i` with no `;` between them.
pub(crate) fn follows(tokens: &[Token], i: usize) -> bool {
    starter(tokens, i).is_some()
        || labels(tokens, i)
        || after_go(tokens, i)
        || tokens.get(i).is_some_and(|token| {
            matches!(
                token.token_type,
                TokenType::COMMAND | TokenType::RENAME | TokenType::SHOW // a word of T-SQL's is `starter`'s to say
            ) && statement_word(keyword(token)).is_none()
                && !(i > 0 && expects_operand(tokens, i - 1))
        })
}

/// Whether `tokens[from]` defines a procedure, function or trigger, whose body runs to a `GO`.
pub fn defines_module(tokens: &[Token], from: usize) -> bool {
    let at = from + 1 + 2 * usize::from(is(tokens, from + 1, "OR"));
    // `GRANT CREATE PROCEDURE TO u` is a permission
    let permission = from > 0
        && (["GRANT", "DENY", "REVOKE", ","]
            .iter()
            .any(|word| is(tokens, from - 1, word))
            || from > 1 && is(tokens, from - 2, "OPTION") && is(tokens, from - 1, "FOR"));
    !permission
        && (is(tokens, from, "CREATE") || is(tokens, from, "ALTER"))
        && ["PROC", "PROCEDURE", "FUNCTION", "TRIGGER"]
            .iter()
            .any(|word| is(tokens, at, word))
}

/// Whether the batch ends at `i`.
pub fn is_go(tokens: &[Token], i: usize) -> bool {
    starter(tokens, i) == Some("GO")
}

/// Where the statement which starts at `from` and is kept as written ends.
pub(crate) fn command_end(tokens: &[Token], from: usize) -> usize {
    // To its batch's end: `modules` has cut the chunk where a body is read
    if defines_module(tokens, from) {
        return batch_end(tokens, from);
    }
    let mut permission = ["GRANT", "DENY", "REVOKE"]
        .iter()
        .any(|word| is(tokens, from, word));
    let schema = is(tokens, from, "CREATE") && is(tokens, from + 1, "SCHEMA");
    let alter = is(tokens, from, "ALTER");
    let definition = alter || is(tokens, from, "CREATE");
    let (mut depth, mut cases, mut listed, mut acted) = (0_usize, 0_usize, permission, false);
    // a common table's query is still to come
    let mut cte = false;
    for i in from + 1..tokens.len() {
        match tokens[i].token_type {
            TokenType::L_PAREN => depth += 1,
            TokenType::R_PAREN => depth = depth.saturating_sub(1),
            TokenType::CASE => cases += 1,
            TokenType::END if cases > 0 => cases -= 1,
            TokenType::SEMICOLON => return i,
            _ if depth > 0 || cases > 0 => {}
            _ => {
                listed &= !(is(tokens, i, "TO") || is(tokens, i, "FROM"));
                if !follows(tokens, i) {
                    continue;
                }
                let word = starter(tokens, i);
                // `GENERATED ALWAYS AS ROW END`
                let generated = i >= 3 && is(tokens, i - 3, "ALWAYS");
                if matches!(word, Some("END" | "ELSE")) && !generated {
                    return i;
                }
                let after = |words: &[&str]| words.iter().any(|word| is(tokens, i - 1, word));
                let next = |words: &[&str]| words.iter().any(|word| is(tokens, i + 1, word));
                // `ALTER .. SET`, `.. DROP` and `.. ALTER COLUMN`
                let action = alter
                    && !acted
                    && match word {
                        Some("SET" | "DISABLE" | "ENABLE") => true,
                        // No `ALTER` drops a table, a view, a module and the like
                        Some("DROP") => !next(&[
                            "TABLE",
                            "VIEW",
                            "PROC",
                            "PROCEDURE",
                            "FUNCTION",
                            "TRIGGER",
                            "DATABASE",
                            "SCHEMA",
                        ]),
                        // the first clause of `ALTER TABLE t ALTER x`, or one which names its
                        // part; `ALTER INDEX i ON t` is a statement
                        Some("ALTER") => {
                            let mut name = from + 2;
                            while is(tokens, name + 1, ".") {
                                name += 2;
                            }
                            is(tokens, from + 1, "TABLE") && i == name + 1
                                || next(&["COLUMN", "INDEX", "FILTER", "BLOCK"])
                                    && !(next(&["INDEX"]) && is(tokens, i + 3, "ON"))
                        }
                        _ => false,
                    };
                acted |= action;
                // not the `GRANT` of `WITH GRANT OPTION`
                let element = schema && !is(tokens, i - 1, "WITH") && schema_element(tokens, i);
                if element {
                    permission = !is(tokens, i, "CREATE");
                    listed = permission;
                }
                let part = listed
                    || element
                    || generated
                    // `SET x = ROLLBACK`: a value
                    || tokens[i - 1].token_type == TokenType::EQ
                    || action
                    // `DECLARE c CURSOR FOR SELECT .. FOR UPDATE`, `.. UNION SELECT`
                    || after(&["FOR", "UNION", "EXCEPT", "INTERSECT"])
                    || after(&["ALL"]) && is(tokens, i - 2, "UNION")
                    || alter && word == Some("ROLLBACK") && after(&["WITH"])
                    // `OFFSET 0 ROWS FETCH NEXT ..`
                    || word == Some("FETCH") && after(&["ROW", "ROWS"])
                    // `BULK INSERT`, `EXPLAIN SELECT`, `ALTER RESOURCE GOVERNOR RECONFIGURE`, `WITH NO REVERT`
                    || after(&["WITH_RECOMMENDATIONS", "GOVERNOR", "NO"])
                    // not a table of these names
                    || after(&["BULK", "EXPLAIN"]) && (i - 1 == from || starter(tokens, i - 1).is_some())
                    // `TO u WITH GRANT OPTION`
                    || permission && after(&["WITH"])
                    // `ALTER PARTITION FUNCTION f() MERGE RANGE (1)`
                    || alter && is(tokens, i + 1, "RANGE")
                    // `CREATE VIEW v AS SELECT`, `ON DELETE CASCADE`, a policy's `BEFORE DELETE`
                    || definition && after(&["AS", "BEFORE", "AFTER"])
                    || definition && after(&["ON"]) && matches!(word, Some("DELETE" | "UPDATE"));
                // `DECLARE c CURSOR FOR WITH x AS (..) SELECT ..`
                let query = cte
                    && tokens[i - 1].token_type == TokenType::R_PAREN
                    && matches!(
                        word,
                        Some("SELECT" | "INSERT" | "UPDATE" | "DELETE" | "MERGE")
                    );
                if !part && !query {
                    return i;
                }
                cte = word == Some("WITH") || cte && !query;
            }
        }
    }
    tokens.len()
}

fn batch_end(tokens: &[Token], from: usize) -> usize {
    (from + 1..tokens.len())
        .find(|&i| starter(tokens, i) == Some("GO"))
        .unwrap_or(tokens.len())
}

/// The chunks of a script's triggers and altered modules, which are kept as written: the ranges
/// which no `;` splits, and where the head ends of each whose body is read, as it holds a condition
/// or a statement which drops or deletes.
pub(crate) fn modules(tokens: &[Token]) -> (Vec<Range<usize>>, Vec<usize>) {
    let (mut kept, mut heads) = (Vec::new(), Vec::new());
    let mut done = 0;
    for from in 0..tokens.len() {
        if from < done || !defines_module(tokens, from) {
            continue;
        }
        // A procedure or function which is created is read
        let or = 2 * usize::from(is(tokens, from + 1, "OR"));
        let altered = is(tokens, from, "ALTER") && !(from > 0 && is(tokens, from - 1, "OR"));
        if !altered && !is(tokens, from + 1 + or, "TRIGGER") {
            continue;
        }
        done = batch_end(tokens, from);
        let head = (from + 1..done).find(|&i| {
            // looked at first, as what follows may be many `;`
            if !is(tokens, i, "AS") {
                return false;
            }
            let mut body = i + 1;
            while tokens
                .get(body)
                .is_some_and(|token| token.token_type == TokenType::SEMICOLON)
            {
                body += 1;
            }
            // `AS THROW` is no alias here
            let starts = follows(tokens, body) || is(tokens, body, "BEGIN");
            starts || is(tokens, body, "THROW")
        });
        let read = head.filter(|&head| {
            (head..done).any(|i| {
                destructive(tokens, i).is_some()
                    || matches!(starter(tokens, i), Some("IF" | "WHILE"))
            })
        });
        match read {
            Some(head) => heads.push(head + 1),
            None => kept.push(from..done),
        }
    }
    (kept, heads)
}

/// `UPDATE(a)` of a trigger's condition is a function, the statement follows no `NOT`, `AND`, `OR`,
/// `IF` or `(` and is followed by no `(`.
pub(crate) fn mark_update_functions(tokens: &mut [Token]) {
    for at in 1..tokens.len().saturating_sub(1) {
        if tokens[at].token_type == TokenType::UPDATE
            && tokens[at + 1].token_type == TokenType::L_PAREN
            && (is(tokens, at - 1, "IF")
                || matches!(
                    tokens[at - 1].token_type,
                    TokenType::NOT | TokenType::AND | TokenType::OR | TokenType::L_PAREN
                ))
        {
            tokens[at].token_type = TokenType::VAR;
        }
    }
}

/// `BEGIN .. END` and `BEGIN TRY .. END TRY BEGIN CATCH .. END CATCH`, after the `BEGIN`.
fn parse_begin(p: &mut Parser) -> Res<NodeId> {
    let start = p.prev().clone();
    if p.match_texts(&["DISTRIBUTED", "DIALOG", "CONVERSATION"])
        || (!p.has_curr() && !p.has_next_chunk())
    {
        return p.parse_as_command(&start);
    }
    if !p.match_text_seq(&["TRY"]) {
        if p.match_text_seq(&["CATCH"]) {
            p.raise_error("BEGIN CATCH without BEGIN TRY")?;
        }
        let mut statements = parse_block_statements(p, None)?;
        statements.push(make!(p.ast, Kind::EndStatement));
        return node!(p, Kind::Block, expressions = statements, begin = true);
    }
    let tried = parse_block_statements(p, Some("TRY"))?;
    let tried = node!(p, Kind::Block, expressions = tried, begin = "TRY")?;
    next_statement(p);
    if !(p.match_(TokenType::BEGIN) && p.match_text_seq(&["CATCH"])) {
        p.raise_error("Expected BEGIN CATCH")?;
    }
    let caught = parse_block_statements(p, Some("CATCH"))?;
    let caught = node!(p, Kind::Block, expressions = caught, begin = "CATCH")?;
    node!(p, Kind::Block, expressions = vec![tried, caught])
}

/// Moves on to the next chunk which holds anything.
fn next_statement(p: &mut Parser) {
    while !p.has_curr() && p.has_next_chunk() {
        p.advance_chunk();
    }
}

impl Parser {
    /// `END CONVERSATION` ends no block.
    pub(crate) fn peek_end_conversation(&self) -> bool {
        self.peek(TokenType::END) && self.next_token().text.eq_ignore_ascii_case("CONVERSATION")
    }
}

/// The statements of a block up to and including its `END [suffix]`.
fn parse_block_statements(p: &mut Parser, suffix: Option<&str>) -> Res<Vec<NodeId>> {
    let mut statements = Vec::new();
    loop {
        next_statement(p);
        if !p.peek_end_conversation() && p.match_(TokenType::END) {
            if suffix.is_some_and(|suffix| !p.match_text_seq(&[suffix])) {
                p.raise_error("Mismatched END")?;
            }
            // A block may be empty, the tree may not
            if statements.is_empty() {
                statements.push(make!(p.ast, Kind::Semicolon));
            }
            break;
        }
        if !statements.is_empty() && !p.may_follow() {
            p.raise_error("Expected END")?;
        }
        let from = (p.chunk_index, p.index);
        let statement = match p.has_curr() {
            true => p.parse_statement()?,
            false => None,
        };
        // A comment's `;` leaves a chunk of its own.
        match statement {
            Some(statement) if from != (p.chunk_index, p.index) || !p.has_curr() => {
                statements.push(statement);
            }
            _ => {
                p.raise_error("Expected END")?;
                break;
            }
        }
    }
    Ok(statements)
}

/// The body of an `IF` or `WHILE`: in T-SQL one statement, or up to its own `END`.
pub(crate) fn parse_body(p: &mut Parser) -> Res<NodeId> {
    if !p.is_tsql() {
        return p.parse_block();
    }
    // `IF @a = 1; DELETE FROM t` is no T-SQL: the body follows without a `;`
    if !p.has_curr() {
        p.raise_error("Expected a statement")?;
    }
    if p.match_block_begin() {
        return parse_to_end(p);
    }
    let mut statements: Vec<NodeId> = p.parse_statement()?.into_iter().collect();
    statements.push(make!(p.ast, Kind::EndStatement));
    node!(p, Kind::Block, expressions = statements)
}

/// The statements of a block whose `BEGIN` is read.
pub(crate) fn parse_to_end(p: &mut Parser) -> Res<NodeId> {
    let mut statements = parse_block_statements(p, None)?;
    statements.push(make!(p.ast, Kind::EndStatement));
    node!(p, Kind::Block, expressions = statements)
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
        return node!(
            p,
            Kind::StoredProcedure,
            this = name,
            expressions = Value::List(expressions),
            wrapped
        )
        .map(Some);
    }
    node!(p, Kind::UserDefinedFunction, this).map(Some)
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
        let hint = make!(p.ast, Kind::WithTableHint, expressions);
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

/// Also run by the fast table path.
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
        let properties = p.ast.child(node, "properties").unwrap_or_else(|| {
            let properties = make!(
                p.ast,
                Kind::Properties,
                expressions = Value::List(Vec::new())
            );
            p.ast.set(node, "properties", properties);
            properties
        });
        let temporary = make!(p.ast, Kind::TemporaryProperty);
        p.ast.append(properties, "expressions", temporary);
    }
    Ok(create)
}

// py: parsers/tsql.py::TSQLParser._parse_if
fn parse_if(p: &mut Parser) -> Res {
    let this = match p.is_tsql() {
        true => p.parse_tsql_condition()?,
        false => p.parse_wrapped(true, |p| p.parse_expression())?,
    };
    let on_true = parse_body(p)?;
    // An `ELSE` after a `;` starts its own chunk, after that of the `;`'s comments
    if p.is_tsql() && !p.has_curr() {
        let ahead = p.chunks[p.chunk_index..].iter();
        let empty = |chunk: &&Vec<Token>| {
            chunk
                .iter()
                .all(|token| token.token_type == TokenType::SEMICOLON)
        };
        let skipped: Vec<String> = ahead
            .clone()
            .take_while(empty)
            .flatten()
            .flat_map(|token| token.comments.clone())
            .collect();
        let count = ahead.clone().take_while(empty).count();
        if ahead
            .clone()
            .nth(count)
            .and_then(|chunk| chunk.first())
            .is_some_and(|token| token.token_type == TokenType::ELSE)
        {
            (0..=count).for_each(|_| p.advance_chunk());
            p.ast.add_comments(on_true, &skipped, false);
        }
    }
    let on_false = match p.match_(TokenType::ELSE) {
        true => Value::from(parse_body(p)?),
        false => Value::Bool(false),
    };
    node!(p, Kind::IfBlock, this, true = on_true, false = on_false).map(Some)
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
    node!(p, Kind::UniqueColumnConstraint, this)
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
            Some(high) => node!(p, Kind::PartitionRange, this = low, expression = high).map(Some),
            None => Ok(low),
        }
    })?;
    let partition = node!(p, Kind::Partition, expressions)?;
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

// py: parsers/tsql.py::TSQLParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "CHARINDEX" => |p, args| {
            Ok(make!(
                p.ast,
                Kind::StrPosition,
                this = seq(&args, 1),
                substr = seq(&args, 0),
                position = seq(&args, 2)
            ))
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
            Ok(make!(
                p.ast,
                Kind::Coalesce,
                this = seq(&args, 0),
                expressions = rest(&args, 1),
                is_null = true
            ))
        },
        "JSON_QUERY" => build_json_query,
        "JSON_VALUE" => {
            |p, args| crate::parser::port::json_with_path(p, Kind::JSONExtractScalar, args)
        }
        "LEN" => |p, args| build_with_arg_as_text(p, Kind::Length, &args),
        "LEFT" => |p, args| build_with_arg_as_text(p, Kind::Left, &args),
        "MONTH" => |p, args| Ok(date_part_of(p, Kind::Month, &args)),
        "RIGHT" => |p, args| build_with_arg_as_text(p, Kind::Right, &args),
        "PARSENAME" => build_parsename,
        "SQUARE" => |p, args| {
            let two = p.ast.number("2");
            Ok(make!(
                p.ast,
                Kind::Pow,
                this = seq(&args, 0),
                expression = two
            ))
        },
        "TIMEFROMPARTS" => |p, args| {
            let keys = ["hour", "min", "sec", "fractions", "precision"];
            Ok(positional(p, Kind::TimeFromParts, keys, &args))
        },
        "YEAR" => |p, args| Ok(date_part_of(p, Kind::Year, &args)),
        _ => return None,
    })
}

fn seq(args: &[NodeId], index: usize) -> Value {
    args.get(index).copied().into()
}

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
    make!(
        p.ast,
        Kind::Count,
        this = seq(args, 0),
        expressions = rest(args, 1),
        big_int
    )
}

/// A date-part node over the first arg, with default date 1900-01-01.
fn date_part_of(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    let default = p.ast.string("1900-01-01");
    let date = make!(
        p.ast,
        Kind::TsOrDsToDate,
        this = seq(args, 0),
        default_date = default
    );
    make!(p.ast, kind, this = date)
}

/// The time mapping of the TSQL family, with `extra` on top.
fn mapping(pairs: &[(&str, &str)], extra: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .chain(extra)
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

/// The formatted text as a string literal; `None` becomes 'None'.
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
    Ok(make!(p.ast, Kind::TimeToStr, this, format))
}

/// Whether `text` contains a date format letter.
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
    Ok(make!(
        p.ast,
        kind,
        this = seq(&args, 0),
        format,
        culture = seq(&args, 2)
    ))
}

// py: parsers/tsql.py::_build_eomonth
fn build_eomonth(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let date = make!(p.ast, Kind::TsOrDsToDate, this = seq(&args, 0));
    let this = match args.get(1) {
        None => date,
        Some(&month_lag) => {
            let unit = p.ast.var(Name::Str("month"))?;
            make!(
                p.ast,
                Kind::DateAdd,
                this = date,
                expression = month_lag,
                unit
            )
        }
    };
    Ok(make!(p.ast, Kind::LastDay, this))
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
            return Ok(make!(
                p.ast,
                Kind::Anonymous,
                this = "HASHBYTES",
                expressions = copies.to_vec()
            ));
        }
    };
    let length = length.map(|length| p.ast.number(length));
    let node = make!(p.ast, target, this = data);
    if let Some(length) = length {
        p.ast.set(node, "length", length);
    }
    Ok(node)
}

/// The date `days` after 1900-01-01, as `%F`.
fn days_from_1900(days: &str) -> Res<String> {
    // Days from 0000-03-01 to 1900-01-01; FIRST and LAST bound the valid range.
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
        // Numbers are valid DATETIME values; only integers count as days.
        match p.ast.to_py(number)? {
            PyScalar::Int(days) => {
                let adds = days_from_1900(&days)?;
                start = Some(p.ast.string(&adds));
            }
            _ => {
                return Ok(make!(
                    p.ast,
                    Kind::DateDiff,
                    this,
                    expression = number,
                    unit,
                    big_int
                ));
            }
        }
    }
    let this = make!(p.ast, Kind::TimeStrToTime, this);
    let expression = make!(p.ast, Kind::TimeStrToTime, this = start);
    Ok(make!(
        p.ast,
        Kind::DateDiff,
        this,
        expression,
        unit,
        big_int
    ))
}

// py: parsers/tsql.py::_build_with_arg_as_text
fn build_with_arg_as_text(p: &mut Parser, kind: Kind, args: &[NodeId]) -> Res<NodeId> {
    let this = match args.first() {
        Some(&this) if !p.ast.is_string(this) => Some(cast_to(p, this, DType::TEXT)?),
        this => this.copied(),
    };
    let node = make!(p.ast, kind, this);
    if let Some(&expression) = args.get(1) {
        p.ast.set(node, "expression", expression);
    }
    Ok(node)
}

/// `total - part_index`, where the literal is an int or a Decimal.
fn part_number(p: &mut Parser, total: usize, part_index: NodeId) -> Res<NodeId> {
    // A Decimal writes its exponent its own way.
    let (PyScalar::Int(part) | PyScalar::Decimal(part)) = p.ast.to_py(part_index)? else {
        let message = "unsupported operand type(s) for -: 'int' and 'str'";
        return Err(SqlglotError::Value(message.to_owned()));
    };
    let text = count_sum(&total.to_string(), &part, true)?;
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
            let part = part_number(p, split_count + 1, part_index)?;
            let delimiter = p.ast.string(".");
            return Ok(make!(
                p.ast,
                Kind::SplitPart,
                this,
                delimiter,
                part_index = part
            ));
        }
    }
    Ok(make!(
        p.ast,
        Kind::Anonymous,
        this = "PARSENAME",
        expressions = args
    ))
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
        unit = Some(make!(p.ast, Kind::WeekStart, this = day));
    }
    Ok(make!(p.ast, Kind::TimestampTrunc, this, unit))
}
