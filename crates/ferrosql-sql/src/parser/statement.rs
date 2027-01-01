//! Statements, SELECT, CTEs and set operations.

use super::query::TableArgs;
use super::{Parser, Res, create_compact, upper_is, upper_text};
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::{Entry, ParserClass, ParserFlags};
use crate::expressions::Name;
use crate::parsers::{Key, Table, listed};
use crate::tokens::TokenType;

hooks! { statement;
    parse_statement => parse_statement_base() -> Res;
    parse_batch_end => parse_batch_end_base() -> Res<NodeId>;
    parse_batch_statements => parse_batch_statements_base(parse_method: crate::parsers::ParseFn, sep_first_statement: bool) -> Res<Vec<Option<NodeId>>>;
    parse_cte => parse_cte_base() -> Res;
    parse_projections => parse_projections_base() -> Res<(Vec<NodeId>, Option<Vec<NodeId>>)>;
    parse_wrapped_select => parse_wrapped_select_base(table: bool) -> Res;
    parse_table_alias => parse_table_alias_base(alias_tokens: Option<crate::dialects::TokenSet>) -> Res;
}

// py: expressions/core.py::QUERY_MODIFIERS
const QUERY_MODIFIERS: [&str; 22] = [
    "laterals",
    "joins",
    "connect",
    "pivots",
    "prewhere",
    "where",
    "group",
    "having",
    "qualify",
    "windows",
    "distribute",
    "sort",
    "cluster",
    "order",
    "limit",
    "offset",
    "locks",
    "sample",
    "settings",
    "format",
    "options",
    "for_",
];

#[derive(Clone, Copy, Debug)]
pub struct SelectArgs {
    pub nested: bool,
    pub table: bool,
    pub parse_subquery_alias: bool,
    pub parse_set_operation: bool,
    pub consume_pipe: bool,
}

impl Default for SelectArgs {
    fn default() -> Self {
        Self {
            nested: false,
            table: false,
            parse_subquery_alias: true,
            parse_set_operation: true,
            consume_pipe: true,
        }
    }
}

impl Parser {
    fn is_kept_as_written(&self) -> bool {
        let at = self.index as usize;
        let word = |word| upper_is(&self.curr().text, word);
        let next = |word| upper_is(&self.next_token().text, word);
        // `KILL STATS JOB` and `EXECUTE AS` have no grammar
        if word("KILL") && (next("STATS") || next("QUERY"))
            || (word("EXEC") || word("EXECUTE")) && self.next_type() == TokenType::ALIAS
        {
            return true;
        }
        let raiserror = word("RAISERROR");
        if self.curr_type() != TokenType::SET && !raiserror {
            return false;
        }
        let end = crate::parsers::tsql::command_end(&self.tokens, at);
        let tokens = &self.tokens[at..end];
        if raiserror {
            return tokens
                .iter()
                .any(|token| token.token_type == TokenType::WITH);
        }
        // XML's `@x.modify(..)` assigns without an `=`
        tokens
            .windows(3)
            .position(|three| {
                three[0].token_type == TokenType::DOT
                    && upper_is(&three[1].text, "MODIFY")
                    && three[2].token_type == TokenType::L_PAREN
            })
            .is_some_and(|at| !tokens[..at].iter().any(|t| t.token_type == TokenType::EQ))
    }

    /// `WITH` which starts no common table is an option of the statement before it. One with no
    /// grammar here, like `WITH RESULT SETS`, keeps that statement, which starts at `start`, as
    /// written.
    fn keep_with_option(&mut self, start: isize, statement: Option<NodeId>) -> Res {
        if !(self.script && self.peek(TokenType::WITH) && !self.may_follow()) {
            return Ok(statement);
        }
        let token = self.tokens[start as usize].clone();
        let end = crate::parsers::tsql::command_end(&self.tokens, self.index as usize);
        self.retreat(end as isize);
        let command = self.command_from(&token)?;
        self.attach_command_comments(command, &token.comments);
        Ok(Some(command))
    }

    /// Attaches comments from `start`, skipping trailing ones already captured in `Command.expression`.
    fn attach_command_comments(&mut self, command: NodeId, comments: &[String]) {
        if comments.is_empty() {
            return;
        }
        let expr = self.ast.text(command, "expression");
        let mut inside = 0_usize;
        if let Ok(config) = self.dialect.tokenizer_config() {
            let mut rest = expr;
            loop {
                rest = rest.trim_start();
                let found = config
                    .comments
                    .iter()
                    .filter(|(open, _)| rest.starts_with(open.as_str()))
                    .max_by_key(|(open, _)| open.len());
                let Some((open, close)) = found else {
                    break;
                };
                let after = &rest[open.len()..];
                let end = match close {
                    Some(close) => after.find(close.as_str()).map(|at| at + close.len()),
                    None => Some(after.find(['\n', '\r']).unwrap_or(after.len())),
                };
                let Some(len) = end else {
                    break;
                };
                rest = &after[len..];
                inside += 1;
            }
        }
        let leading = comments.len().saturating_sub(inside);
        if leading > 0 {
            self.ast.add_comments(command, &comments[..leading], true);
        }
    }

    fn command_with_comments(&mut self) -> Res {
        let start = self.curr().clone();
        self.advance();
        let command = self.parse_as_command(&start)?;
        self.attach_command_comments(command, &start.comments);
        Ok(Some(command))
    }

    /// A call without `EXEC` at the start of a batch, kept as written.
    fn parse_batch_call(&mut self) -> Res {
        let at = self.index as usize;
        let first = self.chunk_index == 0;
        let Some(name_end) = crate::parsers::tsql::batch_call(&self.tokens, at, first) else {
            return Ok(None);
        };
        let start = self.curr().clone();
        let end = crate::parsers::tsql::command_end(&self.tokens, at);
        self.retreat(name_end as isize);
        let this = self.find_sql(&start, self.prev()).to_owned();
        let name_end = self.prev().end + 1;
        self.retreat(end as isize);
        let expression = self.sql_between(name_end, self.prev().end + 1).to_owned();
        self.warn_unsupported();
        node!(self, Kind::Command, this, expression).map(Some)
    }

    // py: parser.py::Parser._parse_statement
    pub fn parse_statement_base(&mut self) -> Res {
        self.reach("_parse_statement");
        if !self.has_curr() {
            return Ok(None);
        }
        if self.opens_unparsed_statement() {
            return self.command_with_comments();
        }
        let token_type = self.curr_type();
        let first = self.index;
        // `label:`, a call without `EXEC`, and `RAISERROR (..) WITH NOWAIT`, which holds no query
        if self.script {
            if crate::parsers::tsql::labels(&self.tokens, self.index as usize) {
                let this = format!("{}:", self.curr().text.as_str());
                self.advance_by(2);
                return node!(self, Kind::Command, this).map(Some);
            }
            if self.is_kept_as_written() {
                return self.command_with_comments();
            }
            if let Some(call) = self.parse_batch_call()? {
                return Ok(Some(call));
            }
        }
        if let Some((entry, fun)) = self.tables.statement_parsers.get(token_type) {
            let parse = match (entry, fun) {
                (Entry::Null, _) => None,
                (_, Some(parse)) => Some(parse),
                (entry, None) => {
                    return Err(crate::parsers::not_ported(
                        Table::Statement,
                        Key::Token(token_type),
                        Some(entry),
                    ));
                }
            };
            if let Some(parse) = parse {
                self.advance();
                let comments = self.prev_comments.clone();
                let statement = self.nested(parse)?;
                if let Some(statement) = statement {
                    if self.ast.is(statement, Kind::Command) {
                        self.attach_command_comments(statement, &comments);
                    } else {
                        self.ast.add_comments(statement, &comments, true);
                    }
                }
                return self.keep_with_option(first, statement);
            }
        }
        if !matches!(
            token_type,
            TokenType::SELECT | TokenType::WITH | TokenType::L_PAREN
        ) && (self
            .dialect
            .tokenizer_config()?
            .commands
            .contains(&token_type))
        {
            self.advance();
            return self.parse_command().map(Some);
        }
        // `END` is no command to the T-SQL tokenizer, a block's `END` needs its own tokens
        if self.is_tsql() && self.curr_type() == TokenType::END && !self.has_next() {
            self.advance();
            return self.parse_command().map(Some);
        }
        // Any other `END` left over, and a natively compiled `ATOMIC WITH`, stay commands
        let index = self.index;
        if self.is_tsql()
            && (self.curr_type() == TokenType::END || self.match_text_seq(&["ATOMIC", "WITH"]))
        {
            self.retreat(index);
            return self.command_with_comments();
        }
        // No command to the T-SQL tokenizer, a block's `END` may follow it
        if self.is_tsql() && self.curr_type() == TokenType::FETCH && self.has_next() {
            return self.command_with_comments();
        }
        // A statement with no grammar of its own, whose next word would else be its alias
        let grammar = [
            "BREAK",
            "CONTINUE",
            "ELSE",
            "IF",
            "RAISERROR",
            "RETURN",
            "SELECT",
            "WHILE",
            "WITH",
        ];
        if self.is_tsql()
            && (!matches!(
                self.next_type(),
                TokenType::DOT | TokenType::EQ | TokenType::L_PAREN
            )
                // `WAITFOR (RECEIVE ..), TIMEOUT 5`
                || self.script && upper_is(&self.curr().text, "WAITFOR"))
            // `EXPLAIN` and the other command words of the tokenizer
            // `THROW` where a statement stands is none but the statement
            && (self.script && (token_type == TokenType::COMMAND || upper_is(&self.curr().text, "THROW"))
                || crate::parsers::tsql::starter(&self.tokens, self.index as usize)
                    .is_some_and(|word| !grammar.contains(&word)))
        {
            return self.command_with_comments();
        }
        // T-SQL control flow, which would else be a name or read the next word as its alias
        if self.is_tsql()
            && !matches!(
                self.next_type(),
                TokenType::DOT | TokenType::EQ | TokenType::L_PAREN
            )
            && (upper_is(&self.curr().text, "RETURN")
                || upper_is(&self.curr().text, "BREAK")
                || upper_is(&self.curr().text, "CONTINUE"))
        {
            let this = upper_text(&self.curr().text);
            self.advance();
            let mut value = None;
            if this.as_str() == "RETURN" && !self.at_end() {
                value = Some(self.source_text()?);
            }
            return node!(self, Kind::Command, this, expression = value).map(Some);
        }
        if self.match_text_seq(&["WHILE"]) {
            return self.nested(|p| p.parse_whileblock().map(Some));
        }
        if self.is_table_query() {
            return self.parse_select(SelectArgs::default());
        }
        let expression = self.parse_expression()?;
        let expression = match expression {
            Some(expression) => self.parse_set_operations(Some(expression))?,
            None => self.parse_select(SelectArgs::default())?,
        };
        let expression = match expression {
            Some(query)
                if self.peek(TokenType::PIPE_GT)
                    && (self.ast.is(query, Kind::Subquery) || self.ast.is(query, Kind::Values)) =>
            {
                Some(self.parse_pipe_syntax_query(query)?)
            }
            expression => expression,
        };
        let statement = self.parse_query_modifiers(expression)?;
        self.keep_with_option(first, statement)
    }

    /// Databricks 18 writes `|` for `|>`. It is read so only after a `FROM` or `TABLE` which
    /// could not go on otherwise, and then for the rest of that query. `ahead`: before the
    /// `FROM` is parsed, from the first `|` whose next word cannot be an operand.
    fn read_bar_pipes(&mut self, ahead: bool) {
        if self.dialect.data.name != "databricks" {
            return;
        }
        if self.token_flags & crate::tokenizer_core::TOKEN_FLAG_VALID != 0
            && self.token_flags & crate::tokenizer_core::TOKEN_FLAG_HAS_PIPE == 0
        {
            return;
        }
        let Ok(start) = usize::try_from(self.index) else {
            return;
        };
        if !(ahead || self.opens_bar_operator(start)) {
            return;
        }
        let mut found = !ahead;
        let mut depth = 0_usize;
        for index in start..self.tokens.len() {
            match self.tokens[index].token_type {
                TokenType::L_PAREN => depth += 1,
                TokenType::R_PAREN | TokenType::SEMICOLON if depth == 0 => break,
                TokenType::R_PAREN => depth -= 1,
                // the next `FROM` looks for itself, which keeps a long `UNION` linear
                TokenType::UNION | TokenType::EXCEPT | TokenType::INTERSECT
                    if depth == 0 && !found =>
                {
                    break;
                }
                TokenType::PIPE if depth == 0 && self.opens_bar_operator(index) => {
                    found = found
                        || self.tokens.get(index + 1).is_some_and(|next| {
                            matches!(
                                next.token_type,
                                TokenType::WHERE
                                    | TokenType::SELECT
                                    | TokenType::ORDER_BY
                                    | TokenType::LIMIT
                            )
                        });
                    if found {
                        self.tokens[index].token_type = TokenType::PIPE_GT;
                    }
                }
                _ => {}
            }
        }
        self.advance_by(0);
    }

    pub(super) fn opens_bar_operator(&self, index: usize) -> bool {
        const OPERATORS: &[&str] = &[
            "AGGREGATE",
            "AS",
            "CROSS",
            "DISTINCT",
            "DROP",
            "EXCEPT",
            "EXTEND",
            "FULL",
            "INNER",
            "INTERSECT",
            "JOIN",
            "LEFT",
            "LIMIT",
            "NATURAL",
            "OFFSET",
            "ORDER",
            "PIVOT",
            "RIGHT",
            "SELECT",
            "SET",
            "TABLESAMPLE",
            "UNION",
            "UNPIVOT",
            "WHERE",
            "WINDOW",
        ];
        let Some([bar, next, rest @ ..]) = self.tokens.get(index..) else {
            return false;
        };
        let word = next.text.split(' ').next().unwrap_or_default();
        bar.token_type == TokenType::PIPE
            && OPERATORS.iter().any(|name| word.eq_ignore_ascii_case(name))
            // `left(..)` and `right(..)` are functions
            && !(["LEFT", "RIGHT"].iter().any(|name| word.eq_ignore_ascii_case(name))
                && rest.first().is_some_and(|token| token.token_type == TokenType::L_PAREN))
    }

    /// A statement of the engine which has no parser here. Read as an expression, its next word
    /// would be an alias and `CHECKPOINT db` a column (sqlglot does that).
    fn opens_unparsed_statement(&self) -> bool {
        if !self.has_next() || self.curr_type() == TokenType::IDENTIFIER {
            return false;
        }
        let words: &[&str] = match self.dialect.data.name {
            "postgres" => &[
                "ABORT",
                "CHECKPOINT",
                "CLOSE",
                "CLUSTER",
                "MOVE",
                "REASSIGN",
                "REPACK",
            ],
            // `UPDATE EXTENSIONS` is no `UPDATE` of a table
            "duckdb" if upper_is(&self.curr().text, "UPDATE") => {
                return upper_is(&self.next_token().text, "EXTENSIONS")
                    && matches!(
                        self.token(self.index + 2).token_type,
                        TokenType::L_PAREN | TokenType::SENTINEL | TokenType::SEMICOLON
                    );
            }
            "duckdb" => &["ABORT", "CHECKPOINT", "DEALLOCATE", "EXPORT", "IMPORT"],
            "databricks" if matches!(self.curr_type(), TokenType::DESCRIBE | TokenType::DESC) => {
                return upper_is(&self.next_token().text, "FLOW")
                    && !matches!(
                        self.token(self.index + 2).token_type,
                        TokenType::DOT | TokenType::SENTINEL | TokenType::SEMICOLON
                    );
            }
            "databricks" => &[
                "APPLY",
                "CLOSE",
                "DEALLOCATE",
                "FSCK",
                "LIST",
                "MSCK",
                "REORG",
                "REPAIR",
                "RESTORE",
                "SYNC",
                "UNDROP",
                "UNSET",
            ],
            "spark" => &["LIST", "MSCK", "REPAIR"],
            _ => return false,
        };
        // Only where the next word would be an alias
        matches!(
            self.next_type(),
            TokenType::VAR
                | TokenType::IDENTIFIER
                | TokenType::STRING
                | TokenType::TABLE
                | TokenType::DATABASE
                | TokenType::SCHEMA
                | TokenType::ALL
        ) && words.iter().any(|word| upper_is(&self.curr().text, word))
    }

    // py: parser.py::Parser._parse_whileblock
    fn parse_whileblock(&mut self) -> Res<NodeId> {
        let condition = match self.is_tsql() {
            true => self.parse_tsql_condition()?,
            false => self.parse_wrapped(true, |p| p.parse_expression())?,
        };
        let body = crate::parsers::tsql::parse_body(self)?;
        node!(self, Kind::WhileBlock, this = condition, body)
    }

    /// A T-SQL `IF` or `WHILE` condition. It takes no alias: that would be the body's first word.
    pub(crate) fn parse_tsql_condition(&mut self) -> Res {
        let index = self.index;
        // `DROP COLUMN IF EXISTS a, IF EXISTS b` reads the alias
        let listed = index >= 2 && self.tokens[index as usize - 2].token_type == TokenType::COMMA;
        // Parentheses are the statement's own, or a function's, unless `(a) AND ..` or `(a) OR ..`
        if listed || (self.peek(TokenType::L_PAREN) && !self.joined_parens()) {
            return self.parse_wrapped(true, |p| p.parse_expression());
        }
        let condition = self.parse_disjunction()?;
        if self.peek(TokenType::ALIAS) {
            self.retreat(index);
            return self.parse_wrapped(true, |p| p.parse_expression());
        }
        Ok(condition)
    }

    /// Whether an operator follows the parentheses which open here and hold no list.
    fn joined_parens(&self) -> bool {
        let mut depth = 0;
        let mut rest = self.tokens[self.index as usize..].iter();
        for token in rest.by_ref() {
            match token.token_type {
                TokenType::L_PAREN => depth += 1,
                TokenType::R_PAREN => depth -= 1,
                TokenType::COMMA if depth == 1 => return false,
                _ => {}
            }
            if depth == 0 {
                break;
            }
        }
        rest.next().is_some_and(|t| {
            matches!(
                t.token_type,
                TokenType::PLUS
                    | TokenType::DASH
                    | TokenType::STAR
                    | TokenType::SLASH
                    | TokenType::MOD
                    | TokenType::AMP
                    | TokenType::PIPE
                    | TokenType::CARET
                    | TokenType::DPIPE
                    | TokenType::COLLATE
                    | TokenType::DOT
                    | TokenType::AND
                    | TokenType::OR
                    | TokenType::EQ
                    | TokenType::NEQ
                    | TokenType::LT
                    | TokenType::LTE
                    | TokenType::GT
                    | TokenType::GTE
                    | TokenType::IS
                    | TokenType::IN
                    | TokenType::LIKE
                    | TokenType::BETWEEN
                    | TokenType::NOT
            )
        })
    }

    /// The next expression as it is written.
    fn source_text(&mut self) -> Res<NodeId> {
        let start = self.curr().clone();
        self.parse_disjunction()?;
        let text = self.find_sql(&start, self.prev()).to_owned();
        Ok(self.ast.string(&text))
    }

    // py: parser.py::Parser._parse_command
    pub fn parse_command(&mut self) -> Res<NodeId> {
        self.warn_unsupported();
        let comments = self.prev_comments.clone();
        let this = upper_text(&self.prev().text);
        let expression = match this.as_str() {
            // Its argument as written: a block's `END` may follow.
            "PRINT" if self.is_tsql() && self.has_curr() => Some(self.source_text()?),
            // `GO 5` repeats the batch
            "GO" => match self.parse_string()? {
                Some(text) => Some(text),
                None => self.parse_number()?,
            },
            _ if self.script => {
                let from = self.index.max(1) as usize - 1;
                let end = crate::parsers::tsql::command_end(&self.tokens, from);
                (end as isize > self.index).then(|| {
                    let start = self.curr().clone();
                    self.retreat(end as isize);
                    let text = self.find_sql(&start, self.prev()).to_owned();
                    self.ast.string(&text)
                })
            }
            _ => self.parse_string()?,
        };
        let id = make!(self.ast, Kind::Command, this, expression);
        self.finish(id, comments)
    }

    // py: parser.py::Parser._parse_projections
    pub fn parse_projections_base(&mut self) -> Res<(Vec<NodeId>, Option<Vec<NodeId>>)> {
        self.reach("_parse_projections");
        Ok((self.parse_expressions()?, None))
    }

    // py: parser.py::Parser._parse_wrapped_select
    pub fn parse_wrapped_select_base(&mut self, table: bool) -> Res {
        self.reach("_parse_wrapped_select");
        // DuckDB allows FROM-first queries.
        let mut this = if self.match_any(&[TokenType::PIVOT, TokenType::UNPIVOT]) {
            let unpivot = self.prev_type() == TokenType::UNPIVOT;
            self.parse_simplified_pivot(Some(unpivot))?
        } else if table && !self.peek(TokenType::FROM) && !self.is_table_query() {
            self.parse_table(TableArgs {
                consume_pipe: true,
                ..Default::default()
            })?
        } else {
            self.parse_select(SelectArgs {
                nested: true,
                parse_set_operation: false,
                ..Default::default()
            })?
        };
        if let Some(values) = this
            && table
            && self.ast.is(values, Kind::Values)
            && !self.ast.alias(values).is_empty()
            && let Some(alias) = self.ast.child(values, "alias")
        {
            self.ast.pop(alias);
            this = Some(make!(self.ast, Kind::Table, this = values, alias));
        }
        if let Some(relation) = this
            && table
            && !self.has_arg(relation, "joins")
        {
            this = Some(self.parse_table_joins(relation, None)?);
        }
        let this = self.parse_set_operations(this)?;
        self.parse_query_modifiers(this)
    }

    /// Whether the node kind has an argument called `name`.
    pub(crate) fn has_arg(&self, id: NodeId, name: &str) -> bool {
        self.ast[id]
            .kind
            .info()
            .arg_types
            .iter()
            .any(|(key, _)| *key == name)
    }

    // py: parser.py::Parser._parse_select
    pub fn parse_select(&mut self, args: SelectArgs) -> Res {
        ferrosql_base::helper::maybe_grow(|| {
            let query = self.nested(|parser| parser.parse_select_query(args))?;
            match query {
                Some(query)
                    if args.consume_pipe
                        && self.peek(TokenType::PIPE_GT)
                        && self.ast.is(query, Kind::Query) =>
                {
                    let query = self.parse_pipe_syntax_query(query)?;
                    Ok(Some(match args.table {
                        true => self.ast.subquery(query, None, false)?,
                        false => query,
                    }))
                }
                query => Ok(query),
            }
        })
    }

    // py: parser.py::Parser._parse_select_query
    pub fn parse_select_query(&mut self, args: SelectArgs) -> Res {
        if let Some(cte) = self.parse_with(false)? {
            let Some(mut this) = self.parse_statement()? else {
                self.raise_error("Failed to parse any statement following CTE")?;
                return Ok(Some(cte));
            };
            while self.ast.is(this, Kind::Subquery)
                && self.is_wrapper(this)
                && let Some(inner) = self.ast.child(this, "this")
            {
                this = inner;
            }
            if self.has_arg(this, "with_") {
                if let Some(inner) = self.ast.child(this, "with_") {
                    let mut expressions = self.ast.expressions(cte).to_vec();
                    expressions.extend_from_slice(self.ast.expressions(inner));
                    self.ast.set(cte, "expressions", Value::List(expressions));
                    if self.ast.get(inner, "recursive").truthy() {
                        self.ast.set(cte, "recursive", true);
                    }
                }
                self.ast.set(this, "with_", cte);
            } else {
                let key = self.ast[this].kind.info().key;
                self.raise_error(&format!("{key} does not support CTE"))?;
                this = cte;
            }
            return Ok(Some(this));
        }

        let mut from = if self.peek(TokenType::FROM) {
            // before a condition of a join takes `|` as its operator
            self.read_bar_pipes(true);
            self.parse_from(true, false, true)?
        } else {
            None
        };
        let mut laterals = Vec::new();
        if from.is_some() {
            while let Some(lateral) = self.parse_lateral()? {
                laterals.push(lateral);
            }
            self.read_bar_pipes(false);
        }

        // Hive supports multi-table inserts: FROM x INSERT ... SELECT ... [INSERT ... SELECT ...]
        if let Some(from) = from
            && self.peek(TokenType::INSERT)
        {
            let source = self.ast.child(from, "this");
            if let Some(source) = source {
                let laterals = (!laterals.is_empty()).then(|| std::mem::take(&mut laterals));
                self.ast.set(source, "laterals", laterals);
            }
            let mut inserts = Vec::new();
            while self.peek(TokenType::INSERT) {
                inserts.extend(self.parse_statement()?);
            }
            let comments = self.ast[from].comments.clone();
            let id = make!(
                self.ast,
                Kind::MultitableInserts,
                expressions = inserts,
                source
            );
            return self.finish(id, comments).map(Some);
        }

        let this = if self.match_(TokenType::SELECT) {
            let comments = self.prev_comments.clone();
            let hint = self.parse_hint()?;
            let (all, mut matched_distinct) =
                if self.has_next() && self.next_type() != TokenType::DOT {
                    let all = self.match_(TokenType::ALL);
                    let flags = self.flags;
                    (all, self.match_set(&flags.distinct_tokens))
                } else {
                    (false, false)
                };
            let kind = (self.match_(TokenType::ALIAS) && self.match_texts(&["STRUCT", "VALUE"]))
                .then(|| upper_text(&self.prev().text));
            let mut distinct = self.parse_select_distinct(matched_distinct)?;

            let mut operation_modifiers = Vec::new();
            let flags = self.flags;
            while self.has_curr() && self.match_texts(flags.operation_modifiers) {
                let name = upper_text(&self.prev().text);
                operation_modifiers.push(self.ast.var(Name::Str(&name))?);
            }

            let limit = self.parse_limit(None, true, false)?;

            let mut all = all;
            // Some dialects (e.g. Redshift, T-SQL) allow SELECT TOP N DISTINCT ...
            if limit.is_some() && !matched_distinct && !all {
                matched_distinct = self.match_set(&flags.distinct_tokens);
                if matched_distinct {
                    distinct = self.parse_select_distinct(true)?;
                } else {
                    all = self.match_(TokenType::ALL);
                }
            }

            if all && distinct.is_some() {
                self.raise_error("Cannot specify both ALL and DISTINCT after SELECT")?;
            }

            let (projections, exclude) = self.parse_projections()?;

            let this = node!(
                self,
                Kind::Select,
                kind,
                hint,
                distinct,
                expressions = projections,
                limit,
                exclude,
                operation_modifiers =
                    (!operation_modifiers.is_empty()).then_some(operation_modifiers)
            )?;
            self.ast[this].comments = comments;

            if let Some(into) = self.parse_into_clause()? {
                self.ast.set(this, "into", into);
            }
            if from.is_none() {
                from = self.parse_from(false, false, false)?;
            }
            if let Some(from) = from {
                self.ast.set(this, "from_", from);
            }
            self.parse_query_modifiers(Some(this))?
        } else if !args.table && self.is_table_query() {
            self.advance();
            let comments = self.prev_comments.clone();
            let only = self.match_(TokenType::ONLY);
            let relation = self.parse_wrapped(true, |parser| parser.parse_table_parts_default())?;
            if only && let Some(relation) = relation {
                self.ast.set(relation, "only", true);
            }
            self.match_(TokenType::STAR);
            self.read_bar_pipes(false);
            let star = make!(self.ast, Kind::Star);
            let from = make!(self.ast, Kind::From, this = relation);
            let id = make!(
                self.ast,
                Kind::Select,
                expressions = vec![star],
                from_ = from
            );
            let this = self.finish(id, comments)?;
            self.parse_query_modifiers(Some(this))?
        } else if (args.table || args.nested) && self.match_(TokenType::L_PAREN) {
            let comments = self.prev_comments.clone();
            let this = self.parse_wrapped_select(args.table)?;
            if let Some(this) = this {
                self.ast.add_comments(this, &comments, true);
            }
            self.match_r_paren(None)?;
            return self.parse_subquery(this, args.parse_subquery_alias);
        } else if self.peek(TokenType::VALUES) {
            self.parse_derived_table_values(false)?
        } else if let Some(from) = from {
            let star = make!(self.ast, Kind::Star);
            let select = make!(self.ast, Kind::Select, expressions = vec![star]);
            if let Some(source) = self.ast.child(from, "this") {
                let from = make!(self.ast, Kind::From, this = source);
                self.ast.set(select, "from_", from);
            }
            self.parse_query_modifiers(Some(select))?
        } else if self.match_(TokenType::SUMMARIZE) {
            let table = self.match_(TokenType::TABLE);
            let mut this = self.parse_select(SelectArgs::default())?;
            if this.is_none() {
                this = self.parse_string()?;
            }
            if this.is_none() {
                this = self.parse_table(TableArgs::default())?;
            }
            return node!(self, Kind::Summarize, this, table).map(Some);
        } else if self.match_(TokenType::DESCRIBE) {
            return self.parse_describe().map(Some);
        } else {
            None
        };

        if !laterals.is_empty()
            && let Some(this) = this
            && self.ast.is(this, Kind::Select)
        {
            let mut all: Vec<Value> = laterals.into_iter().map(Value::Node).collect();
            all.extend_from_slice(self.ast.get(this, "laterals").items());
            self.ast.set(this, "laterals", Value::List(all));
        }

        if args.parse_set_operation {
            self.parse_set_operations(this)
        } else {
            Ok(this)
        }
    }

    fn parse_select_distinct(&mut self, matched: bool) -> Res {
        if !matched {
            return Ok(None);
        }
        let on = if self.match_(TokenType::ON) {
            self.parse_value(false)?
        } else {
            None
        };
        node!(self, Kind::Distinct, on).map(Some)
    }

    fn is_wrapper(&self, id: NodeId) -> bool {
        self.ast[id]
            .args
            .iter()
            .all(|(key, value)| key == "this" || value.is_none())
    }

    // py: parser.py::Parser._parse_with
    pub fn parse_with(&mut self, skip_with_token: bool) -> Res {
        if !skip_with_token && !self.match_(TokenType::WITH) {
            return Ok(None);
        }
        let comments = self.prev_comments.clone();
        let mut recursive = self.match_(TokenType::RECURSIVE);
        let mut last_comments: Vec<String> = Vec::new();
        let mut expressions = Vec::new();
        let mut udfs = Vec::new();
        loop {
            if let Some(cte) = self.parse_cte()? {
                if self.ast.is(cte, Kind::FunctionSpecification) {
                    udfs.push(cte);
                } else {
                    expressions.push(cte);
                }
                if !last_comments.is_empty() {
                    self.ast.add_comments(cte, &last_comments, false);
                }
            }
            if !self.match_(TokenType::COMMA) && !self.match_(TokenType::WITH) {
                break;
            }
            self.match_(TokenType::WITH);
            recursive = self.match_(TokenType::RECURSIVE) || recursive;
            last_comments = self.prev_comments.clone();
        }
        let search = self.parse_recursive_with_search()?;
        // A SEARCH clause can be followed by a CYCLE clause
        let cycle = match search {
            Some(search)
                if self.ast.text(search, "kind") != "CYCLE" && self.peek_text_seq(&["CYCLE"]) =>
            {
                self.parse_recursive_with_search()?
            }
            _ => None,
        };
        let id = create_compact(
            &mut self.ast,
            Kind::With,
            &mut args!(
                expressions,
                recursive = recursive.then_some(true),
                search,
                cycle,
                udfs = (!udfs.is_empty()).then_some(udfs)
            ),
        );
        self.finish(id, comments).map(Some)
    }

    // py: parser.py::Parser._parse_recursive_with_search
    fn parse_recursive_with_search(&mut self) -> Res {
        self.match_text_seq(&["SEARCH"]);
        let flags = self.flags;
        if !self.match_texts(flags.recursive_cte_search_kind) {
            return Ok(None);
        }
        let kind = upper_text(&self.prev().text);
        self.match_text_seq(&["FIRST", "BY"]);
        let this = self.parse_id_var_default()?;
        let expression = match self.match_text_seq(&["SET"]) {
            true => Value::from(self.parse_id_var_default()?),
            false => false.into(),
        };
        let to = match self.match_text_seq(&["TO"]) {
            true => Value::from(self.parse_bitwise()?),
            false => false.into(),
        };
        let default = match self.match_(TokenType::DEFAULT) {
            true => Value::from(self.parse_bitwise()?),
            false => false.into(),
        };
        let using = match self.match_text_seq(&["USING"]) {
            true => Value::from(self.parse_id_var_default()?),
            false => false.into(),
        };
        node!(
            self,
            Kind::RecursiveWithSearch,
            kind,
            this,
            expression,
            to,
            default,
            using
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_cte
    pub fn parse_cte_base(&mut self) -> Res {
        self.reach("_parse_cte");
        let index = self.index;
        let flags = self.flags;
        let alias = self.parse_table_alias(Some(flags.id_var_tokens))?;
        if !alias.is_some_and(|alias| self.ast.this(alias).truthy()) {
            self.raise_error("Expected CTE to have alias")?;
        }
        let recursion_level = if self.match_text_seq(&["MAX", "RECURSION", "LEVEL"]) {
            self.parse_primary()?
        } else {
            None
        };
        let key_expressions = if self.match_text_seq(&["USING", "KEY"]) {
            // DuckDB also takes aggregates here: `USING KEY (k, max(v))`.
            Some(
                self.parse_wrapped_csv(false, |p| match p.next_type() == TokenType::L_PAREN {
                    true => p.parse_function(false, true, false),
                    false => p.parse_id_var_default(),
                })?,
            )
        } else {
            None
        };
        if !self.match_(TokenType::ALIAS) && !flags.optional_alias_token_cte {
            self.retreat(index);
            return Ok(None);
        }
        let comments = self.prev_comments.clone();
        let materialized = if self.match_text_seq(&["NOT", "MATERIALIZED"]) {
            Some(false)
        } else {
            self.match_text_seq(&["MATERIALIZED"]).then_some(true)
        };
        let this = self.parse_wrapped(false, |parser| parser.parse_statement())?;
        // After the last CTE the comment on `)` belongs to the query, as one on its own line does:
        // only before a word whose node keeps it
        if !self.prev_comments.is_empty()
            && matches!(
                self.curr_type(),
                TokenType::SELECT
                    | TokenType::INSERT
                    | TokenType::UPDATE
                    | TokenType::DELETE
                    | TokenType::MERGE
            )
        {
            self.comments_to_current();
        }
        let id = create_compact(
            &mut self.ast,
            Kind::CTE,
            &mut args!(this, alias, materialized, key_expressions),
        );
        let cte = self.finish(id, comments)?;
        if let Some(level) = recursion_level {
            self.ast.set(cte, "recursion_level", level);
        }
        if let Some(values) = self.ast.child(cte, "this")
            && self.ast.is(values, Kind::Values)
        {
            let select = self.values_to_select(values);
            self.ast.set(cte, "this", select);
        }
        Ok(Some(cte))
    }

    // py: parser.py::Parser._values_to_select
    pub(crate) fn values_to_select(&mut self, values: NodeId) -> NodeId {
        let star = make!(self.ast, Kind::Star);
        let select = make!(self.ast, Kind::Select, expressions = vec![star]);
        for key in QUERY_MODIFIERS {
            let modifier = self.ast.get(values, key).clone();
            if modifier.truthy() {
                self.ast.set(values, key, Value::None);
                self.ast.set(select, key, modifier);
            }
        }
        let mut source = self.ast.copy(values);
        if self.ast.alias(values).is_empty() {
            let name = self.ast.identifier("_values", None);
            let alias = make!(self.ast, Kind::TableAlias, this = name);
            self.ast.set(source, "alias", alias);
            source = self.ast.copy(source);
        }
        let from = make!(self.ast, Kind::From, this = source);
        self.ast.set(select, "from_", from);
        select
    }

    // py: parser.py::Parser._parse_table_alias
    pub fn parse_table_alias_base(
        &mut self,
        alias_tokens: Option<crate::dialects::TokenSet>,
    ) -> Res {
        self.reach("_parse_table_alias");
        // LIMIT and OFFSET are clauses here, not identifier aliases.
        if self.can_parse_limit_or_offset()? {
            return Ok(None);
        }
        // START WITH is a clause, never an alias.
        if upper_is(&self.curr().text, "START") && upper_is(&self.next_token().text, "WITH") {
            return Ok(None);
        }
        if self.can_parse_insert() {
            return Ok(None);
        }
        let any_token = self.match_(TokenType::ALIAS);
        let tokens = alias_tokens.unwrap_or(self.flags.table_alias_tokens);
        let mut alias = self.parse_id_var(any_token, Some(tokens))?;
        if alias.is_none() {
            alias = self.parse_string_as_identifier();
        }
        if alias.is_none() && any_token && self.script && self.reserved() {
            self.raise_error("Expected an alias")?;
        }
        let index = self.index;
        let mut columns = None;
        if self.match_(TokenType::L_PAREN) {
            let parsed = self.parse_csv(|parser| parser.parse_function_parameter())?;
            if parsed.is_empty() {
                self.retreat(index);
            } else {
                self.match_r_paren(None)?;
            }
            columns = Some(parsed);
        }
        if alias.is_none() && columns.as_ref().is_none_or(Vec::is_empty) {
            return Ok(None);
        }
        let table_alias = node!(self, Kind::TableAlias, this = alias, columns)?;
        if let Some(alias) = alias
            && self.ast.is(alias, Kind::Identifier)
        {
            let comments = self.ast.pop_comments(alias);
            self.ast.add_comments(table_alias, &comments, false);
        }
        Ok(Some(table_alias))
    }

    // py: parser.py::Parser._parse_subquery
    pub fn parse_subquery(&mut self, this: Option<NodeId>, parse_alias: bool) -> Res {
        let Some(this) = this else {
            return Ok(None);
        };
        let pivots = self.parse_pivots()?;
        let alias = match parse_alias {
            true => self.parse_table_alias(None)?,
            false => None,
        };
        let sample = self.parse_table_sample(false)?;
        node!(self, Kind::Subquery, this, pivots, alias, sample).map(Some)
    }

    // py: parser.py::Parser.parse_set_operation
    pub fn parse_set_operation(
        &mut self,
        this: Option<NodeId>,
        consume_pipe: bool,
        intersect_only: bool,
    ) -> Res {
        let start = self.index;
        let (_, side, kind) = self.parse_join_parts();
        let side = side.map(|token| token.text);
        let mut kind = kind.map(|token| token.text);
        let flags = self.flags;
        if !self.match_set(&flags.set_operations)
            || (intersect_only && self.prev_type() != TokenType::INTERSECT)
        {
            self.retreat(start);
            return Ok(None);
        }
        let operation = match self.prev_type() {
            TokenType::UNION => Kind::Union,
            TokenType::EXCEPT => Kind::Except,
            _ => Kind::Intersect,
        };
        let operator = self.index.max(1) as usize - 1;
        let mut comments = Vec::new();
        for token in self
            .tokens
            .get(start.max(0) as usize..=operator)
            .into_iter()
            .flatten()
        {
            comments.extend_from_slice(&token.comments);
        }
        let distinct = if self.match_(TokenType::DISTINCT) {
            Some(true)
        } else if self.match_(TokenType::ALL) {
            Some(false)
        } else {
            let distinct = self
                .dialect
                .set_op_distinct_by_default
                .iter()
                .find(|(kind, _)| *kind == operation)
                .and_then(|(_, distinct)| *distinct);
            if distinct.is_none() {
                let name = operation.info().name;
                self.raise_error(&format!("Expected DISTINCT or ALL for {name}"))?;
            }
            distinct
        };
        let mut by_name = (self.match_text_seq(&["BY", "NAME"])
            || self.match_text_seq(&["STRICT", "CORRESPONDING"]))
        .then_some(true);
        if self.match_text_seq(&["CORRESPONDING"]) {
            by_name = Some(true);
            if side.is_none() && kind.is_none() {
                kind = Some("INNER".into());
            }
        }
        let words_end = self.index.max(0) as usize;
        let mut on = None;
        if by_name.is_some() && self.match_texts(&["ON", "BY"]) {
            on = Some(self.parse_wrapped_csv(false, |parser| parser.parse_column())?);
        }
        // A comment after `ALL` or `BY NAME` goes to the query's `SELECT`, where the output of
        // one line puts it anyway; a dropped `DISTINCT` would not hold it there (docs/fixes.md).
        let to_query =
            (distinct == Some(false) || by_name.is_some()) && self.curr_type() == TokenType::SELECT;
        let mut trailing = Vec::new();
        for token in self
            .tokens
            .get_mut(operator + 1..words_end)
            .into_iter()
            .flatten()
        {
            match to_query {
                true => trailing.append(&mut token.comments),
                false => comments.extend_from_slice(&token.comments),
            }
        }
        if !trailing.is_empty()
            && let Some(query) = self.tokens.get_mut(self.index.max(0) as usize)
        {
            trailing.append(&mut query.comments);
            query.comments = trailing;
        }
        let mut expression = self.parse_select(SelectArgs {
            nested: true,
            parse_set_operation: false,
            consume_pipe,
            ..Default::default()
        })?;
        let mut this = this;
        for operand in [&mut this, &mut expression] {
            if let Some(values) = *operand
                && self.ast.is(values, Kind::Values)
            {
                *operand = Some(self.values_to_select(values));
            }
        }
        for operand in [this, expression].into_iter().flatten() {
            if self.ast.is(operand, Kind::Subquery) {
                let values = self.ast.unnest(operand);
                if self.ast.is(values, Kind::Values)
                    && let Some(wrapper) = self.ast[values].parent
                {
                    let select = self.values_to_select(values);
                    self.ast.set(wrapper, "this", select);
                }
            }
        }
        if let Some(alias) = this
            && self.ast.is(alias, Kind::Alias)
            && let Some(subquery) = self.ast.child(alias, "this")
            && self.ast.is(subquery, Kind::Subquery)
        {
            let name = self.ast.get(alias, "alias").clone();
            let table_alias = make!(self.ast, Kind::TableAlias, this = name);
            self.ast.set(subquery, "alias", table_alias);
            let comments = self.ast.pop_comments(alias);
            self.ast.add_comments(subquery, &comments, false);
            this = Some(subquery);
        }
        let id = make!(
            self.ast, operation, this, distinct, by_name, expression, side, kind, on
        );
        self.finish(id, comments).map(Some)
    }

    // py: parser.py::Parser._parse_set_operations
    pub fn parse_set_operations(&mut self, this: Option<NodeId>) -> Res {
        let intersect_binds_tighter = self.dialect.intersect_binds_tighter_than_union_and_except;
        let mut this = this;
        let mut last_setop = None;
        while let Some(operand) = this {
            let Some(setop) = self.parse_set_operation(Some(operand), false, false)? else {
                break;
            };
            last_setop = Some(setop);
            let is_intersect = self.ast.is(setop, Kind::Intersect);
            if is_intersect
                && !intersect_binds_tighter
                && let Some(left) = self.ast.child(setop, "this")
                && self.ast.is_any(left, &[Kind::Union, Kind::Except])
            {
                let subquery = self.ast.subquery(left, None, false)?;
                self.ast.set(setop, "this", subquery);
            } else if !is_intersect && intersect_binds_tighter {
                let start = self.ast.child(setop, "expression");
                let mut operand = start;
                while let Some(intersect) = self.parse_set_operation(operand, false, true)? {
                    last_setop = Some(intersect);
                    operand = Some(intersect);
                }
                if operand != start
                    && let Some(operand) = operand
                {
                    let subquery = self.ast.subquery(operand, None, false)?;
                    self.ast.set(setop, "expression", subquery);
                }
            }
            this = Some(setop);
        }

        if let Some(root) = this
            && self.ast.is(root, Kind::SetOperation)
            && self.flags.modifiers_attached_to_set_op
        {
            let expression = last_setop.and_then(|last| self.ast.child(last, "expression"));
            if let Some(expression) = expression {
                let flags = self.flags;
                for arg in flags.set_op_modifiers {
                    let value = self.ast.get(expression, arg).clone();
                    if !value.truthy() {
                        continue;
                    }
                    let top = value
                        .as_node()
                        .is_some_and(|node| self.ast[node].meta.get("top").truthy());
                    if !(*arg == "limit" && top) {
                        self.ast.set(expression, *arg, Value::None);
                        self.ast.set(root, *arg, value);
                    }
                }
            }
            if self.peek_query_modifier() {
                this = self.parse_query_modifiers(this)?;
            }
        }
        Ok(this)
    }

    pub(crate) fn peek_query_modifier(&self) -> bool {
        self.tables
            .query_modifier_parsers
            .contains(self.curr_type())
    }
}

type ParserTable = &'static [(&'static str, Option<Entry<ParserClass>>)];

impl Parser {
    // py: parser.py::Parser._find_parser
    pub(crate) fn find_parser(
        &mut self,
        table: fn(&'static ParserFlags) -> ParserTable,
    ) -> Option<(&'static str, Entry<ParserClass>)> {
        if !self.has_curr() {
            return None;
        }
        let index = self.index;
        let mut words: Vec<String> = Vec::new();
        loop {
            words.extend(self.curr_upper().split(' ').map(str::to_owned));
            self.advance();
            let mut prefix = false;
            let tables = self.class.lineage().iter();
            for &(name, _) in tables.flat_map(|class| table(class.flags())) {
                let mut key = name.split(' ');
                if words.iter().all(|word| key.next() == Some(word.as_str())) {
                    if key.next().is_none() {
                        return self.class.entry(table, name).map(|entry| (name, entry));
                    }
                    prefix = true;
                }
            }
            if !prefix || !self.has_curr() {
                break;
            }
        }
        self.retreat(index);
        None
    }

    // py: parser.py::Parser._parse_set
    pub fn parse_set_base(&mut self, unset: bool, tag: bool) -> Res {
        self.reach("_parse_set");
        let index = self.index;
        let items = self.parse_csv(|p| p.parse_set_item())?;
        let set = node!(self, Kind::Set, expressions = items, unset, tag)?;
        if !self.at_end() {
            self.retreat(index);
            let start = self.prev().clone();
            return self.parse_as_command(&start).map(Some);
        }
        Ok(Some(set))
    }

    // py: parser.py::Parser._parse_set_item
    // py: parser.py::Parser.SET_PARSERS
    pub(crate) fn parse_set_item(&mut self) -> Res {
        self.reach("_parse_set_item");
        let Some((name, entry)) = self.find_parser(|flags| flags.set_parsers) else {
            return self.parse_set_item_assignment(None);
        };
        use ParserClass::{DuckDB, MySQL, Root, Spark, Teradata};
        let ported = matches!(
            entry,
            Entry::Ported(Root | MySQL | Spark | Teradata | DuckDB)
        );
        listed("SET_PARSERS", name, ported)?;
        match name {
            "GLOBAL" | "LOCAL" | "SESSION" | "PERSIST" | "PERSIST_ONLY" => {
                self.parse_set_item_assignment(Some(name))
            }
            // py: parsers/spark.py::SparkParser.SET_PARSERS
            // py: parsers/duckdb.py::DuckDBParser.SET_PARSERS
            "VAR" | "VARIABLE" => self.parse_set_item_assignment(Some("VARIABLE")),
            "TRANSACTION" => self.parse_set_transaction(false).map(Some),
            "CHARACTER SET" | "CHARSET" => crate::parsers::mysql::parse_set_item_charset(self),
            "NAMES" => crate::parsers::mysql::parse_set_item_names(self),
            _ => {
                listed("SET_PARSERS", name, name == "QUERY_BAND")?;
                crate::parsers::teradata::parse_query_band(self)
            }
        }
    }

    // py: parser.py::Parser._parse_set_item_assignment
    fn parse_set_item_assignment(&mut self, kind: Option<&str>) -> Res {
        self.parse_set_item_assignment_with(kind, |p| match p.parse_primary()? {
            Some(left) => Ok(Some(left)),
            None => p.parse_column(),
        })
    }

    pub(crate) fn parse_set_item_assignment_with(
        &mut self,
        kind: Option<&str>,
        parse_left: impl FnOnce(&mut Self) -> Res,
    ) -> Res {
        self.reach("_parse_set_item_assignment");
        let index = self.index;
        if matches!(kind, Some("GLOBAL" | "SESSION")) && self.match_text_seq(&["TRANSACTION"]) {
            return self.parse_set_transaction(kind == Some("GLOBAL")).map(Some);
        }
        let left = parse_left(self)?;
        let compound = self.script && self.compound_operator().is_some();
        let delimiter = self.match_texts(self.flags.set_assignment_delimiters);
        let Some(left) =
            left.filter(|_| compound || delimiter || !self.flags.set_requires_assignment_delimiter)
        else {
            self.retreat(index);
            return Ok(None);
        };
        // T-SQL's `SET @a += 1` is `SET @a = @a + 1`
        if self.script
            && let Some(operator) = self.compound_operator()
        {
            self.advance_by(2);
            let Some(mut value) = self.parse_disjunction()? else {
                self.retreat(index);
                return Ok(None);
            };
            if !self.ast.is_any(
                value,
                &[
                    Kind::Literal,
                    Kind::Column,
                    Kind::Parameter,
                    Kind::National,
                    Kind::Paren,
                    Kind::Anonymous,
                ],
            ) {
                value = node!(self, Kind::Paren, this = value)?;
            }
            let old = self.ast.copy(left);
            let value = node!(self, operator, this = old, expression = value)?;
            if operator == Kind::Div {
                let (typed, safe) = (self.dialect.typed_division, self.dialect.safe_division);
                self.ast.set(value, "typed", typed);
                self.ast.set(value, "safe", safe);
            } else if operator == Kind::Mod {
                let safe = self.dialect.safe_division;
                self.ast.set(value, "safe", safe);
            }
            let this = node!(self, Kind::EQ, this = left, expression = value)?;
            return node!(self, Kind::SetItem, this, kind).map(Some);
        }
        // A T-SQL `END` closes its block, it is no value
        if self.script && self.peek(TokenType::END) {
            self.retreat(index);
            return Ok(None);
        }
        // a word which starts no statement here is a value: T-SQL's `SET @a = copy`
        let word = self.script
            && crate::dialects::statement_word(crate::parsers::tsql::keyword(self.curr()))
                .is_some()
            && !self.reserved();
        let value = match word {
            true => self.parse_disjunction()?,
            false => self.parse_statement()?,
        };
        let mut right = match value {
            Some(right) => Some(right),
            None => self.parse_id_var_default()?,
        };
        if let Some(node) = right
            && self.ast.is_any(node, &[Kind::Column, Kind::Identifier])
        {
            let name = self.ast.name(node).to_owned();
            right = Some(self.ast.var(Name::Str(&name))?);
        }
        let this = node!(self, Kind::EQ, this = left, expression = right)?;
        node!(self, Kind::SetItem, this, kind).map(Some)
    }

    /// The operator of `+=` and the like at the current token.
    fn compound_operator(&self) -> Option<Kind> {
        let operator = match self.curr_type() {
            TokenType::PLUS => Kind::Add,
            TokenType::DASH => Kind::Sub,
            TokenType::STAR => Kind::Mul,
            TokenType::SLASH => Kind::Div,
            TokenType::MOD => Kind::Mod,
            TokenType::AMP => Kind::BitwiseAnd,
            TokenType::PIPE => Kind::BitwiseOr,
            TokenType::CARET => Kind::BitwiseXor,
            _ => return None,
        };
        let next = self.tokens.get(self.index as usize + 1)?;
        (next.token_type == TokenType::EQ && next.start == self.curr().end + 1).then_some(operator)
    }

    // py: parser.py::Parser._parse_set_transaction
    fn parse_set_transaction(&mut self, global: bool) -> Res<NodeId> {
        self.reach("_parse_set_transaction");
        self.match_text_seq(&["TRANSACTION"]);
        let options = self.flags.transaction_characteristics;
        let characteristics = self.parse_csv(|p| p.parse_var_from_options(options, true))?;
        node!(
            self,
            Kind::SetItem,
            expressions = characteristics,
            kind = "TRANSACTION",
            global_ = global
        )
    }
}
