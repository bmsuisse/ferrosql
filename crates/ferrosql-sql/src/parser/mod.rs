//! Port of `sqlglot/parser.py`: token navigation, errors and the statement loop. The grammar is
//! split by topic into the submodules; dialect differences live in [`crate::parsers`].

/// Declares the overridable methods of one topic: a slot per method, the base implementation as
/// its default, and the method that dispatches through the slot. A dialect overrides a slot in its
/// `hooks` function, which is how a Python subclass overrides the method.
macro_rules! hooks {
    ($field:ident; $($name:ident => $base:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {
        #[derive(Clone, Copy)]
        pub struct Hooks {
            $(pub $name: fn(&mut Parser $(, $ty)*) -> $ret,)*
        }

        pub const HOOKS: Hooks = Hooks {
            $($name: Parser::$base,)*
        };

        impl Parser {
            $(pub fn $name(&mut self $(, $arg: $ty)*) -> $ret {
                (self.hooks.$field.$name)(self $(, $arg)*)
            })*
        }
    };
}

pub mod commands;
pub mod ddl;
pub mod dml;
pub mod expr;
mod fixes;
pub mod functions;
mod misc;
pub(crate) use functions::TEMPORAL_TYPES;
pub mod port;
pub mod primary;
pub mod query;
pub mod schema;
pub mod statement;
pub mod types;

use std::cell::OnceCell;
use std::sync::{Arc, OnceLock};

use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::{Dialect, Entry, ParserClass, ParserFlags, TokenSet};
use crate::errors::{
    ErrorDetail, ErrorLevel, Highlight, HighlightError, ParseError, SqlglotError, concat_messages,
    highlight_sql, merge_errors,
};
use crate::optimizer::schema::MappingSchema;
use crate::overrides::Overrides;
use crate::parsers::{Key, ParseFn, Table, ported};
use crate::tokens::{Token, TokenType};
use crate::unported::Unported;

/// A parsing step: `None` is a Python method returning `None`.
pub type Res<T = Option<NodeId>> = Result<T, SqlglotError>;

/// Above anything sqlglot parses within Python's recursion limit (about 330 levels). The stack grows
/// on demand; this bounds the memory it takes.
const MAX_DEPTH: usize = 1000;

/// `repr` of the Python class of a node.
pub fn class_repr(kind: Kind) -> String {
    let info = kind.info();
    format!(
        "<class 'sqlglot.expressions.{}.{}'>",
        info.module, info.name
    )
}

/// The keyword arguments of `Parser.__init__`.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct ParserOptions {
    pub error_level: ErrorLevel,
    pub error_message_context: i64,
    pub max_errors: i64,
    pub max_nodes: i64,
}

impl Default for ParserOptions {
    fn default() -> Self {
        Self {
            error_level: ErrorLevel::Immediate,
            error_message_context: 100,
            max_errors: 3,
            max_nodes: -1,
        }
    }
}

/// The overridable methods, one group per topic.
#[derive(Clone, Copy)]
pub struct ParserHooks {
    pub statement: statement::Hooks,
    pub ddl: ddl::Hooks,
    pub dml: dml::Hooks,
    pub query: query::Hooks,
    pub expr: expr::Hooks,
    pub primary: primary::Hooks,
    pub functions: functions::Hooks,
    pub types: types::Hooks,
}

impl ParserHooks {
    pub const BASE: Self = Self {
        statement: statement::HOOKS,
        ddl: ddl::HOOKS,
        dml: dml::HOOKS,
        query: query::HOOKS,
        expr: expr::HOOKS,
        primary: primary::HOOKS,
        functions: functions::HOOKS,
        types: types::HOOKS,
    };
}

/// What `parse_into` makes of an error of `_parse`, which includes the schema's type inference.
// py: parser.py::Parser.parse_into
pub fn into_error(kind: Kind, sql: &str, error: SqlglotError) -> SqlglotError {
    let SqlglotError::Parse(mut error) = error else {
        return error;
    };
    if let Some(first) = error.errors.first_mut() {
        first.into_expression = Some(kind.info().name.to_owned());
    }
    if error.is_recursion() {
        return SqlglotError::Parse(error);
    }
    let errors = merge_errors(std::slice::from_ref(&error));
    // py: `sql or raw_tokens`, and no SQL means no tokens
    let sql = if sql.is_empty() { "[]" } else { sql };
    SqlglotError::Parse(ParseError::with_errors(
        &format!("Failed to parse '{sql}' into {}", class_repr(kind)),
        errors.into_iter().cloned().collect(),
    ))
}

const STRIDE: usize = 64;

// py: parser.py::Parser
pub struct Parser {
    pub dialect: Dialect,
    pub class: ParserClass,
    pub flags: &'static ParserFlags,
    pub(crate) hooks: ParserHooks,
    pub options: ParserOptions,
    pub ast: Ast,
    pub sql: String,
    /// The byte offset of every [`STRIDE`]th character of `sql`, built on first use.
    char_offsets: OnceCell<Vec<usize>>,
    errors: Vec<ParseError>,
    pub tokens: Vec<Token>,
    pub index: isize,
    pub prev_comments: Vec<String>,
    pub(crate) chunks: Vec<Vec<Token>>,
    pub(crate) chunk_index: usize,
    node_count: i64,
    /// `SENTINEL_NONE`, which every position outside the tokens reads as.
    sentinel: Token,
    depth: usize,
    /// `PRIOR` is a no paren function inside `CONNECT BY`.
    pub(crate) prior_is_function: bool,
    pub(crate) pipe_cte_counter: usize,
    /// The `schema` argument, for the dialects whose parser reads it.
    pub schema: Option<MappingSchema>,
    /// Python's subclass or table edits.
    pub user: Option<Arc<dyn Overrides>>,
    unported: Unported<ParserClass>,
}

/// The methods `class` lacks, worked out once per class.
fn unported(class: ParserClass) -> Unported<ParserClass> {
    type Missing = Arc<[(&'static str, ParserClass)]>;
    static CACHE: [OnceLock<Missing>; 64] = [const { OnceLock::new() }; 64];
    let find = || {
        Unported::new(class.lineage(), ParserClass::overrides, |class, name| {
            crate::parsers::port(class).ported.contains(&name)
        })
    };
    match CACHE.get(class as usize) {
        Some(cached) => Unported::of(cached.get_or_init(|| find().missing).clone()),
        None => find(),
    }
}

fn sentinel() -> Token {
    Token {
        token_type: TokenType::SENTINEL,
        text: "SENTINEL".into(),
        line: 1,
        col: 1,
        start: 0,
        end: 0,
        comments: Vec::new(),
    }
}

/// `text.upper() == upper`, allocating only for text outside ASCII.
fn upper_is(text: &str, upper: &str) -> bool {
    if !text.is_ascii() {
        return text.to_uppercase() == upper;
    }
    let mut pairs = text.bytes().zip(upper.bytes());
    text.len() == upper.len() && pairs.all(|(c, u)| c.to_ascii_uppercase() == u)
}

/// `dict.get(token_type)` of a token keyed table.
pub(crate) fn token_get<V: Copy>(table: &[(TokenType, V)], token_type: TokenType) -> Option<V> {
    let entry = table.iter().find(|(key, _)| *key == token_type);
    entry.map(|(_, value)| *value)
}

impl Parser {
    // py: parser.py::Parser.__init__
    pub fn new(dialect: Dialect, options: ParserOptions) -> Res<Self> {
        let class = dialect.data.parser;
        Self::with_class(dialect, class, options)
    }

    /// A parser whose class is not its dialect's, as Athena builds them.
    pub(crate) fn with_class(
        dialect: Dialect,
        class: ParserClass,
        options: ParserOptions,
    ) -> Res<Self> {
        let mut hooks = ParserHooks::BASE;
        for class in class.lineage() {
            (crate::parsers::port(*class).hooks)(&mut hooks);
        }
        Ok(Self {
            flags: class.flags(),
            user: dialect.user.clone(),
            schema: None,
            dialect,
            class,
            hooks,
            options,
            ast: Ast::new(),
            sql: String::new(),
            char_offsets: OnceCell::new(),
            errors: Vec::new(),
            tokens: Vec::new(),
            index: 0,
            prev_comments: Vec::new(),
            chunks: Vec::new(),
            chunk_index: 0,
            node_count: 0,
            sentinel: sentinel(),
            depth: 0,
            prior_is_function: false,
            pipe_cte_counter: 0,
            unported: unported(class),
        })
    }

    /// The base method `name` is running: see [`Unported`].
    pub(crate) fn reach(&self, name: &str) {
        self.unported.reach(name);
    }

    pub fn token(&self, index: isize) -> &Token {
        usize::try_from(index)
            .ok()
            .and_then(|index| self.tokens.get(index))
            .unwrap_or(&self.sentinel)
    }

    pub fn curr(&self) -> &Token {
        self.token(self.index)
    }

    pub fn next_token(&self) -> &Token {
        self.token(self.index + 1)
    }

    pub fn prev(&self) -> &Token {
        self.token(self.index - 1)
    }

    pub fn curr_type(&self) -> TokenType {
        self.curr().token_type
    }

    pub fn next_type(&self) -> TokenType {
        self.next_token().token_type
    }

    pub fn prev_type(&self) -> TokenType {
        self.prev().token_type
    }

    /// `if self._curr`.
    pub fn has_curr(&self) -> bool {
        self.curr_type() != TokenType::SENTINEL
    }

    pub fn has_next(&self) -> bool {
        self.next_type() != TokenType::SENTINEL
    }

    pub fn curr_upper(&self) -> String {
        self.curr().text.to_uppercase()
    }

    pub fn prev_upper(&self) -> String {
        self.prev().text.to_uppercase()
    }

    pub fn prev_text(&self) -> String {
        self.prev().text.to_string()
    }

    // py: parser.py::Parser._advance
    pub fn advance_by(&mut self, times: isize) {
        self.index += times;
        let index = usize::try_from(self.index - 1).ok();
        let prev = index.and_then(|index| self.tokens.get(index));
        match prev {
            Some(prev) if !prev.comments.is_empty() => {
                self.prev_comments = prev.comments.clone();
            }
            _ => self.prev_comments.clear(),
        }
    }

    pub fn advance(&mut self) {
        self.advance_by(1);
    }

    pub(crate) fn has_next_chunk(&self) -> bool {
        self.chunk_index < self.chunks.len()
    }

    // py: parser.py::Parser._advance_chunk
    pub(crate) fn advance_chunk(&mut self) {
        self.index = -1;
        // Python keeps every chunk; `_parse_batch_end` looks back at them.
        if self.chunk_index > 0 {
            self.chunks[self.chunk_index - 1] = std::mem::take(&mut self.tokens);
        }
        self.tokens = std::mem::take(&mut self.chunks[self.chunk_index]);
        self.chunk_index += 1;
        self.advance();
    }

    // py: parser.py::Parser._retreat
    pub fn retreat(&mut self, index: isize) {
        if index != self.index {
            self.advance_by(index - self.index);
        }
    }

    // py: parser.py::Parser._add_comments
    pub fn add_comments(&mut self, expression: Option<NodeId>) {
        if let Some(expression) = expression
            && !self.prev_comments.is_empty()
        {
            let comments = std::mem::take(&mut self.prev_comments);
            self.ast.add_comments(expression, &comments, false);
        }
    }

    // py: parser.py::Parser._match
    pub fn match_(&mut self, token_type: TokenType) -> bool {
        self.match_expr(token_type, None)
    }

    pub fn match_expr(&mut self, token_type: TokenType, expression: Option<NodeId>) -> bool {
        if self.curr_type() == token_type {
            self.advance();
            self.add_comments(expression);
            return true;
        }
        false
    }

    /// `_match(token_type, advance=False)`.
    pub fn peek(&self, token_type: TokenType) -> bool {
        self.curr_type() == token_type
    }

    // py: parser.py::Parser._match_set
    pub fn match_set(&mut self, types: &TokenSet) -> bool {
        let matched = types.contains(self.curr_type());
        if matched {
            self.advance();
        }
        matched
    }

    /// `_match_set` over a few literal token types.
    pub fn match_any(&mut self, types: &[TokenType]) -> bool {
        let matched = types.contains(&self.curr_type());
        if matched {
            self.advance();
        }
        matched
    }

    // py: parser.py::Parser._match_pair
    pub fn match_pair(&mut self, a: TokenType, b: TokenType) -> bool {
        let matched = self.peek_pair(a, b);
        if matched {
            self.advance_by(2);
        }
        matched
    }

    pub fn peek_pair(&self, a: TokenType, b: TokenType) -> bool {
        self.curr_type() == a && self.next_type() == b
    }

    fn curr_matches_text(&self) -> bool {
        !self
            .flags
            .text_match_excluded_tokens
            .contains(self.curr_type())
    }

    /// `_match_texts(texts, advance=False)`.
    pub fn peek_texts(&self, texts: &[&str]) -> bool {
        self.curr_matches_text() && texts.iter().any(|text| upper_is(&self.curr().text, text))
    }

    // py: parser.py::Parser._match_texts
    pub fn match_texts(&mut self, texts: &[&str]) -> bool {
        let matched = self.peek_texts(texts);
        if matched {
            self.advance();
        }
        matched
    }

    /// `_match_text_seq(*texts, advance=False)`.
    pub fn peek_text_seq(&mut self, texts: &[&str]) -> bool {
        let index = self.index;
        let matched = self.step_over(texts);
        self.retreat(index);
        matched
    }

    fn step_over(&mut self, texts: &[&str]) -> bool {
        let index = self.index;
        for text in texts {
            if self.curr_matches_text() && upper_is(&self.curr().text, text) {
                self.advance();
            } else {
                self.retreat(index);
                return false;
            }
        }
        true
    }

    // py: parser.py::Parser._match_text_seq
    pub fn match_text_seq(&mut self, texts: &[&str]) -> bool {
        let index = self.index;
        if !self.step_over(texts) {
            return false;
        }
        if texts.len() > 1 {
            let matched = index.max(0) as usize..self.index.max(0) as usize;
            let comments: Vec<String> = self.tokens[matched.clone()]
                .iter()
                .flat_map(|token| token.comments.iter().cloned())
                .collect();
            if !comments.is_empty() {
                for token in &mut self.tokens[matched.clone()] {
                    token.comments.clear();
                }
                if let Some(last) = matched.last() {
                    self.tokens[last].comments = comments.clone();
                }
                self.prev_comments = comments;
            }
        }
        true
    }

    // py: parser.py::Parser._is_connected
    pub fn is_connected(&self) -> bool {
        let (prev, curr) = (self.prev(), self.curr());
        prev.token_type != TokenType::SENTINEL
            && curr.token_type != TokenType::SENTINEL
            && prev.end + 1 == curr.start
    }

    /// `self.sql[start:end]`, counted in characters. It costs the length of the piece, not of
    /// what precedes it, which matters since backtracking builds errors all the time.
    pub(crate) fn sql_between(&self, start: usize, end: usize) -> &str {
        let offsets = self.char_offsets.get_or_init(|| {
            let starts = self.sql.char_indices().map(|(at, _)| at);
            starts.step_by(STRIDE).collect()
        });
        let byte = |index: usize| {
            let Some(&from) = offsets.get(index / STRIDE) else {
                return self.sql.len();
            };
            let found = self.sql[from..].char_indices().nth(index % STRIDE);
            found.map_or(self.sql.len(), |(at, _)| from + at)
        };
        &self.sql[byte(start)..byte(end.max(start))]
    }

    // py: parser.py::Parser._find_sql
    pub fn find_sql(&self, start: &Token, end: &Token) -> String {
        self.sql_between(start.start, end.end + 1).to_owned()
    }

    /// `highlight_sql(self.sql, [(start, end)], context)`, handed only the text it can show.
    fn highlight(&self, start: usize, end: usize) -> Result<Highlight, HighlightError> {
        let context = self.options.error_message_context;
        // Python slices with a negative context count from the end of the whole string
        let (from, to) = match usize::try_from(context) {
            Ok(context) => (
                start.saturating_sub(context),
                end.max(start).saturating_add(1).saturating_add(context),
            ),
            Err(_) => (0, usize::MAX),
        };
        let positions = [((start - from) as i64, end as i64 - from as i64)];
        highlight_sql(self.sql_between(from, to), &positions, context)
    }

    // py: parser.py::Parser._make_error
    fn make_error(&self, message: &str, token: Option<&Token>) -> SqlglotError {
        let token = [token, Some(self.curr()), Some(self.prev())]
            .into_iter()
            .flatten()
            .find(|token| token.token_type != TokenType::SENTINEL);
        let (start, end, line, col) = token.map_or((0, 0, 1, 1), |token| {
            (token.start, token.end, token.line, token.col)
        });
        let highlight = match self.highlight(start, end) {
            Ok(highlight) => highlight,
            Err(error) => return SqlglotError::Value(error.to_string()),
        };
        let formatted = format!(
            "{message}. Line {line}, Col: {col}.\n  {}",
            highlight.formatted_sql
        );
        let detail = ErrorDetail {
            description: Some(message.to_owned()),
            line: Some(line as i64),
            col: Some(col as i64),
            start_context: Some(highlight.start_context),
            highlight: Some(highlight.highlight),
            end_context: Some(highlight.end_context),
            into_expression: None,
        };
        SqlglotError::Parse(ParseError::new(&formatted, detail))
    }

    // py: parser.py::Parser.raise_error
    pub fn raise_error(&mut self, message: &str) -> Res<()> {
        self.raise_at(message, None)
    }

    pub fn raise_at(&mut self, message: &str, token: Option<&Token>) -> Res<()> {
        match self.make_error(message, token) {
            SqlglotError::Parse(error) if self.options.error_level != ErrorLevel::Immediate => {
                self.errors.push(error);
                Ok(())
            }
            error => Err(error),
        }
    }

    /// The errors collected so far, as `Parser.errors`.
    pub fn errors(&self) -> &[ParseError] {
        &self.errors
    }

    // py: parser.py::Parser.validate_expression
    pub fn validate_expression(&mut self, id: NodeId, args_len: Option<usize>) -> Res<NodeId> {
        if self.options.max_nodes > -1 {
            self.node_count += 1;
            if self.node_count > self.options.max_nodes {
                let message = format!(
                    "Maximum number of AST nodes ({}) exceeded",
                    self.options.max_nodes
                );
                self.raise_error(&message)?;
            }
        }
        if self.options.error_level != ErrorLevel::Ignore {
            for message in self.ast.error_messages(id, args_len) {
                self.raise_error(&message)?;
            }
        }
        Ok(id)
    }

    /// `self._try_parse(parse_method, retreat)`; `ok` is Python's truthiness of the result.
    // py: parser.py::Parser._try_parse
    pub fn try_parse<T: Default>(
        &mut self,
        retreat: bool,
        ok: impl Fn(&T) -> bool,
        parse: impl FnOnce(&mut Self) -> Res<T>,
    ) -> Res<T> {
        let index = self.index;
        let error_level = self.options.error_level;
        self.options.error_level = ErrorLevel::Immediate;
        let result = match parse(self) {
            Err(SqlglotError::Parse(error)) if !error.is_recursion() => Ok(T::default()),
            result => result,
        };
        if retreat || !result.as_ref().is_ok_and(&ok) {
            self.retreat(index);
        }
        self.options.error_level = error_level;
        result
    }

    /// `self.expression(kind(**args))`.
    // py: parser.py::Parser.expression
    pub fn expression<const N: usize>(
        &mut self,
        kind: Kind,
        args: [(&'static str, Value); N],
    ) -> Res<NodeId> {
        let id = self.ast.create(kind, args);
        self.finish(id, Vec::new())
    }

    /// `self.expression(instance, comments=comments)`.
    pub fn finish(&mut self, id: NodeId, comments: Vec<String>) -> Res<NodeId> {
        if comments.is_empty() {
            self.add_comments(Some(id));
        } else {
            self.ast.add_comments(id, &comments, false);
        }
        if self.ast[id].kind.info().is_primitive {
            return Ok(id);
        }
        self.validate_expression(id, None)
    }

    /// `self.expression(instance, token, comments)`.
    pub fn finish_at(&mut self, id: NodeId, token: &Token, comments: Vec<String>) -> Res<NodeId> {
        self.update_positions(id, token);
        self.finish(id, comments)
    }

    pub fn update_positions(&mut self, id: NodeId, token: &Token) {
        let positions = [token.line, token.col, token.start, token.end];
        self.ast
            .update_positions(id, positions.map(|position| Some(position as i64)));
    }

    /// Guards the recursive productions.
    #[recursive::recursive]
    pub(crate) fn nested<T>(&mut self, parse: impl FnOnce(&mut Self) -> Res<T>) -> Res<T> {
        if self.depth >= MAX_DEPTH {
            return Err(self.recursion_error());
        }
        self.depth += 1;
        let result = parse(self);
        self.depth -= 1;
        result
    }

    /// What sqlglot raises for Python's `RecursionError`.
    // py: parser.py::Parser._parse
    pub fn recursion_error(&mut self) -> SqlglotError {
        self.make_error(crate::errors::RECURSION, None)
    }

    /// `cls.TABLE.get(key)` of a table of `(self)` parsers.
    pub(crate) fn parser_entry(
        &self,
        entry: Option<Entry<ParserClass>>,
        table: Table,
        key: Key,
    ) -> Res<Option<ParseFn>> {
        match entry {
            None | Some(Entry::Null) => Ok(None),
            Some(_) => ported(entry, table, key, |port| (port.parser)(table, key)).map(Some),
        }
    }

    // py: parser.py::Parser.parse
    pub fn parse(
        self,
        raw_tokens: Vec<Token>,
        sql: &str,
    ) -> Result<(Ast, Vec<Option<NodeId>>), SqlglotError> {
        self.reach("parse");
        self.run(Self::parse_statement, raw_tokens, sql)
    }

    // py: parser.py::Parser.parse_into
    pub fn parse_into(
        self,
        kind: Kind,
        raw_tokens: Vec<Token>,
        sql: &str,
    ) -> Result<(Ast, Vec<Option<NodeId>>), SqlglotError> {
        self.reach("parse_into");
        let key = Key::Kind(kind);
        let entry = self.class.entry(|flags| flags.expression_parsers, &kind);
        let Some(parse) = self.parser_entry(entry, Table::Expression, key)? else {
            return Err(SqlglotError::Value(format!(
                "No parser registered for {}",
                kind.info().name
            )));
        };
        let result = self.run(parse, raw_tokens, sql);
        result.map_err(|error| into_error(kind, sql, error))
    }

    // py: parser.py::Parser.check_errors
    pub(crate) fn check_errors(&mut self) -> Res<()> {
        if self.options.error_level == ErrorLevel::Warn {
            for error in &self.errors {
                crate::log::log(crate::log::Source::ParserError, error.to_string());
            }
        }
        if self.options.error_level == ErrorLevel::Raise && !self.errors.is_empty() {
            return Err(SqlglotError::Parse(ParseError::with_errors(
                &concat_messages(&self.errors, self.options.max_errors),
                merge_errors(&self.errors).into_iter().cloned().collect(),
            )));
        }
        Ok(())
    }

    // py: parser.py::Parser._parse_batch_end
    pub(crate) fn parse_batch_end_base(&mut self) -> Res<NodeId> {
        self.reach("_parse_batch_end");
        Ok(self.ast.create(Kind::EndStatement, []))
    }

    // py: parser.py::Parser._parse_batch_statements
    pub(crate) fn parse_batch_statements_base(
        &mut self,
        parse_method: ParseFn,
        sep_first_statement: bool,
    ) -> Res<Vec<Option<NodeId>>> {
        self.reach("_parse_batch_statements");
        let mut expressions = Vec::new();
        if sep_first_statement {
            self.match_(TokenType::BEGIN);
            expressions.push(parse_method(self)?);
        }
        while self.chunk_index < self.chunks.len() {
            self.advance_chunk();
            if self.peek(TokenType::ELSE) {
                return Ok(expressions);
            }
            if !expressions.is_empty() && !self.has_next() && self.match_(TokenType::END) {
                expressions.push(Some(self.parse_batch_end()?));
                continue;
            }
            expressions.push(parse_method(self)?);
            if self.index < self.tokens.len() as isize {
                self.raise_error("Invalid expression / Unexpected token")?;
            }
            self.check_errors()?;
        }
        Ok(expressions)
    }

    // py: parser.py::Parser._parse
    fn run(
        mut self,
        parse_method: ParseFn,
        raw_tokens: Vec<Token>,
        sql: &str,
    ) -> Result<(Ast, Vec<Option<NodeId>>), SqlglotError> {
        self.sql = sql.to_owned();
        self.char_offsets = OnceCell::new();
        let total = raw_tokens.len();
        // Nearly every token becomes at most one node
        self.ast.reserve(total);
        let splits =
            |token: &Token| matches!(token.token_type, TokenType::SEMICOLON | TokenType::UESCAPE);
        // Most inputs are one statement, whose tokens are the only chunk as they are.
        let (mut chunks, raw_tokens) = match raw_tokens.iter().any(splits) {
            true => (vec![Vec::new()], raw_tokens),
            false => (vec![raw_tokens], Vec::new()),
        };
        let mut tokens = raw_tokens.into_iter().enumerate().peekable();
        while let Some((i, mut token)) = tokens.next() {
            let last = chunks.len() - 1;
            if token.token_type == TokenType::SEMICOLON {
                if !token.comments.is_empty() {
                    chunks.push(vec![token]);
                }
                if i + 1 < total {
                    chunks.push(Vec::new());
                }
            } else if token.token_type == TokenType::UESCAPE && !chunks[last].is_empty() {
                // One identifier covers the whole clause, including its comments
                if let Some(identifier) = chunks[last].pop() {
                    let mut comments = identifier.comments;
                    comments.append(&mut token.comments);
                    while let Some((_, next)) =
                        tokens.next_if(|(_, next)| next.token_type == TokenType::UESCAPE)
                    {
                        token = next;
                        comments.append(&mut token.comments);
                    }
                    chunks[last].push(Token {
                        token_type: TokenType::IDENTIFIER,
                        text: identifier.text,
                        start: identifier.start,
                        comments,
                        ..token
                    });
                }
            } else {
                chunks[last].push(token);
            }
        }
        self.chunks = chunks;
        let statements = self.parse_batch_statements(parse_method, false);
        let statements = self.unported.finish("Parser", statements)?;
        Ok((self.ast, statements))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The window handed to `highlight_sql` must change nothing, whatever the characters.
    #[test]
    fn highlight_of_a_window_equals_highlight_of_the_whole_text() {
        let sql = "SELECT 'é€😀' AS ü, b\n".repeat(20);
        let len = sql.chars().count();
        let dialect = Dialect::get_or_raise("").unwrap();
        for context in [-300, -3, 0, 1, 7, 100, i64::MAX] {
            let options = ParserOptions {
                error_message_context: context,
                ..ParserOptions::default()
            };
            let mut parser = Parser::new(dialect.clone(), options).unwrap();
            parser.sql = sql.clone();
            for start in (0..len + 70).step_by(3) {
                for end in [start, start + 1, start + 65, len.saturating_sub(1)] {
                    let whole = highlight_sql(&sql, &[(start as i64, end as i64)], context);
                    assert_eq!(
                        parser.highlight(start, end),
                        whole,
                        "{context} {start} {end}"
                    );
                    let text: String = sql
                        .chars()
                        .skip(start)
                        .take((end + 1).saturating_sub(start))
                        .collect();
                    assert_eq!(parser.sql_between(start, end + 1), text);
                }
            }
        }
    }
}
