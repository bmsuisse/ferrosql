//! A large script, read statement by statement in bounded windows. Semicolons inside strings and
//! comments do not end statements; a block that runs to the end of the script stays one statement.

use std::collections::VecDeque;
use std::io::{self, BufRead};
use std::num::NonZeroUsize;
use std::ops::Range;
use std::thread;

use crate::ast::{Ast, Kind, NodeId};
use crate::batch::{Outcome, parallel};
use crate::dialects::{Dialect, ParserClass};
use crate::errors::SqlglotError;
use crate::parser::{Parser, ParserOptions};
use crate::parsers::tsql::{NOT_BLOCKS, defines_module, is_go, keyword};
use crate::tokenizer_core::TokenizerCore;
use crate::tokens::{Token, TokenType};

/// Bytes tokenized at a time and per thread, unless one statement is longer.
const WINDOW: usize = 64 << 10;

/// The text of the statement appended to a piece: a block still open at its end swallows it.
const SENTINEL: &str = "\0ferrosql";

type Trees = Result<(Ast, Vec<Option<NodeId>>), SqlglotError>;

/// One piece of a script: usually one statement and its semicolon.
#[derive(Debug)]
pub struct Statement {
    /// Byte range in the script, from the first token to the end of the last one.
    pub span: Range<usize>,
    /// Line of the first token, counted from 1.
    pub line: usize,
    /// The text at `span`.
    pub sql: String,
    /// The piece as `Dialect::parse` of the script would give it. Lines and columns of the trees
    /// and errors are the script's; character offsets and error context are the piece's.
    pub trees: Trees,
}

/// The statements of a script, as [`statements`] reads them.
pub struct Statements<R> {
    dialect: Dialect,
    options: ParserOptions,
    threads: usize,
    reader: R,
    core: TokenizerCore,
    /// The input not yet given out.
    buf: String,
    /// The start of a character which the reader has cut in two.
    partial: Vec<u8>,
    eof: bool,
    done: bool,
    ready: VecDeque<Statement>,
    window: usize,
    /// The byte offset of `buf` in the script.
    offset: usize,
    /// A byte of `buf` and its line in the script.
    counted: (usize, usize),
    /// The tokenizer's own line and column there, which are not always the true ones.
    token_line: usize,
    token_col: usize,
    /// The comments of the first token of `buf`, as read before it was cut there: a fresh read
    /// would also give it those which trail the semicolon before it.
    lead: Option<Vec<String>>,
    /// Set once a piece has been given out.
    later: bool,
    /// The rest of the script is one piece.
    rest: bool,
}

/// The statements of the script that `reader` reads; `sql.as_bytes()` reads a `&str`.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::split::statements;
///
/// let sql = "SELECT ';';\nSELECT (;\nSELECT 2";
/// let dialect = Dialect::get_or_raise("duckdb")?;
/// let mut lines = Vec::new();
/// for statement in statements(dialect, sql.as_bytes(), Default::default())? {
///     let statement = statement.map_err(|error| ferrosql_core::errors::SqlglotError::Value(error.to_string()))?;
///     lines.push((statement.line, statement.trees.is_ok()));
/// }
/// assert_eq!(lines, [(1, true), (2, false), (3, true)]);
/// # Ok::<(), ferrosql_core::errors::SqlglotError>(())
/// ```
pub fn statements<R: BufRead>(
    dialect: Dialect,
    reader: R,
    options: ParserOptions,
) -> Result<Statements<R>, SqlglotError> {
    // Athena tokenizes by the whole statement list, and DAX needs no semicolons.
    if matches!(dialect.data.parser, ParserClass::Athena | ParserClass::DAX) {
        return Err(SqlglotError::Value(
            "this dialect cannot be read statement by statement".to_owned(),
        ));
    }
    let core = TokenizerCore::_init_core(&dialect.script_config()?);
    Ok(Statements {
        dialect,
        options,
        threads: 1,
        reader,
        core,
        buf: String::new(),
        partial: Vec::new(),
        eof: false,
        done: false,
        ready: VecDeque::new(),
        window: WINDOW,
        offset: 0,
        counted: (0, 1),
        token_line: 1,
        token_col: 0,
        lead: None,
        later: false,
        rest: false,
    })
}

/// Whether the token at `at` is one of the keywords `words`.
fn is_word(tokens: &[Token], at: usize, words: &[&str]) -> bool {
    tokens.get(at).is_some_and(|token| {
        words
            .iter()
            .any(|word| keyword(token).eq_ignore_ascii_case(word.as_bytes()))
    })
}

/// The tokens of one piece, and its bytes in `buf`.
struct Piece {
    tokens: Vec<Token>,
    bytes: Range<usize>,
    /// From the first token to the end of the last.
    span: Range<usize>,
    /// The comments of the token after it.
    next: Option<Vec<String>>,
}

impl<R: BufRead> Statements<R> {
    /// Parses on up to `threads` threads (0: one per CPU). The splitting stays on this one, and a
    /// dialect with overrides stays serial.
    pub fn threads(mut self, threads: usize) -> Self {
        let threads = match threads {
            0 => thread::available_parallelism().map_or(1, NonZeroUsize::get),
            given => given,
        };
        if self.dialect.user.is_none() {
            self.threads = threads;
            self.window = WINDOW.saturating_mul(threads);
        }
        self
    }

    /// Reads until `buf` has `want` bytes or the input ends.
    fn fill(&mut self, want: usize) -> io::Result<()> {
        while !self.eof && self.buf.len() < want {
            let chunk = self.reader.fill_buf()?;
            let taken = chunk.len().min(WINDOW);
            self.eof = taken == 0;
            self.partial.extend_from_slice(&chunk[..taken]);
            self.reader.consume(taken);
            let valid = match std::str::from_utf8(&self.partial) {
                Ok(text) => text.len(),
                Err(error) if error.error_len().is_none() && !self.eof => error.valid_up_to(),
                Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
            };
            let text = std::str::from_utf8(&self.partial[..valid]);
            self.buf.push_str(text.map_err(io::Error::other)?);
            self.partial.drain(..valid);
        }
        Ok(())
    }

    /// Fills `ready` from the next window.
    fn advance(&mut self) -> io::Result<()> {
        let want = if self.rest { usize::MAX } else { self.window };
        self.fill(want)?;
        let (mut tokens, failed) = match self.core.tokenize_once(&self.buf) {
            Ok(tokens) => (tokens, None),
            Err(error) => (self.core.tokens().to_vec(), Some(error)),
        };
        if let (Some(first), Some(lead)) = (tokens.first_mut(), &self.lead) {
            first.comments.clone_from(lead);
        }
        for token in &mut tokens {
            if token.line == 1 {
                token.col += self.token_col;
            }
            token.line += self.token_line - 1;
        }
        let complete = self.eof && failed.is_none();
        // What is left after the last semicolon before a tokenizer error fails on its own
        let pieces = self.cut(tokens, complete, self.eof && failed.is_some());
        if pieces.is_empty() {
            if !self.eof {
                // ponytail: a tokenizer error which more input cannot mend also reads to the end
                self.window = self.window.saturating_mul(2);
                return Ok(());
            }
            self.done = true;
            if let Some(error) = failed {
                let start = self.buf.len() - self.buf.trim_start().len();
                let end = self.buf.trim_end().len().max(start);
                self.give(start..end, Err(error.into()));
            }
            return Ok(());
        }
        self.window = WINDOW.saturating_mul(self.threads);

        let (dialect, options, later, probe, buf) = (
            &self.dialect,
            &self.options,
            self.later,
            !self.rest,
            self.buf.as_str(),
        );
        let numbered: Vec<_> = pieces.iter().enumerate().collect();
        let parsed = parallel(&numbered, self.threads, |&(at, piece)| {
            let later = later || at > 0;
            Outcome::of(|| {
                let sql = &buf[piece.bytes.clone()];
                Ok(parse(
                    dialect,
                    options,
                    piece.tokens.clone(),
                    sql,
                    later,
                    probe,
                ))
            })
        });

        let mut used = 0;
        let mut last = None;
        for (piece, outcome) in pieces.into_iter().zip(parsed) {
            let (trees, open) = outcome
                .into_result()
                .unwrap_or_else(|error| (Err(error), false));
            if open {
                self.rest = true;
                break;
            }
            self.give(piece.span.clone(), trees);
            used = piece.bytes.end;
            last = piece
                .tokens
                .into_iter()
                .last()
                .map(|last| (last, piece.next));
        }
        if let Some((last, next)) = last {
            self.later = true;
            self.offset += used;
            let (at, lines) = self.counted;
            self.counted = (0, lines + newlines(&self.buf[at..used]));
            self.buf.drain(..used);
            (self.token_line, self.token_col) = (last.line, last.col);
            self.lead = next;
        }
        self.done = complete && self.buf.is_empty();
        // Comments and blanks after the last semicolon are not a statement
        self.done |= complete && !self.rest && used > 0;
        Ok(())
    }

    /// The pieces that end within these tokens. Unless the input has ended, two more tokens must
    /// follow a semicolon: its trailing comments are then read in full.
    fn cut(&self, tokens: Vec<Token>, complete: bool, failed: bool) -> Vec<Piece> {
        let mut ends = Vec::new();
        if !self.rest {
            // SQLite reads a bare `END` by the `CREATE TRIGGER` before it: one piece up to there
            let sqlite = self.dialect.data.parser == ParserClass::SQLite;
            let (mut from, mut trigger) = (0, false);
            // T-SQL's blocks still open, and a module before its `GO`: their `;` end no statement
            let tsql = self.dialect.is_tsql();
            let (mut open, mut cases, mut module) = (0_usize, 0_usize, false);
            for (at, token) in tokens.iter().enumerate() {
                let next = tokens.get(at + 1).map(|next| next.token_type);
                if tsql {
                    match token.token_type {
                        TokenType::BEGIN if !is_word(&tokens, at + 1, NOT_BLOCKS) => open += 1,
                        TokenType::CASE => cases += 1,
                        // `GENERATED ALWAYS AS ROW END`
                        TokenType::END if at > 2 && is_word(&tokens, at - 3, &["ALWAYS"]) => {}
                        TokenType::END if cases > 0 => cases -= 1,
                        TokenType::END if !is_word(&tokens, at + 1, &["CONVERSATION"]) => {
                            open = open.saturating_sub(1);
                        }
                        // No `CASE` holds one: a `CASE` without its `END` keeps no `;`
                        TokenType::SEMICOLON => cases = 0,
                        _ => {}
                    }
                    if is_go(&tokens, at) {
                        // The batch ends, so does what is open: the next one is a piece of its own
                        if (open > 0 || module) && (at + 2 < tokens.len() || complete) {
                            ends.push(at);
                        }
                        (open, cases, module) = (0, 0, false);
                    }
                    module |= defines_module(&tokens, at);
                }
                // Runs of semicolons stay together: comments between them belong to the first
                if token.token_type == TokenType::SEMICOLON
                    && next != Some(TokenType::SEMICOLON)
                    && open == 0
                    && !module
                    // T-SQL's `ELSE` goes with the `IF` before the `;`, `BEGIN CATCH` with its `TRY`
                    && !(tsql
                        && (next == Some(TokenType::ELSE)
                            || is_word(&tokens, at + 2, &["CATCH"])
                                && next == Some(TokenType::BEGIN)))
                    && (failed || at + 2 < tokens.len() || complete && next.is_some())
                {
                    if sqlite {
                        let statement = &tokens[from..=at];
                        trigger = statement[0].token_type != TokenType::END
                            && (trigger || is_trigger(statement));
                        from = at + 1;
                    }
                    if !trigger {
                        ends.push(at + 1);
                    }
                }
            }
        }
        if complete && !tokens.is_empty() {
            ends.push(tokens.len());
        }

        let mut chars = self.buf.char_indices().peekable();
        let mut read = 0;
        // The byte of the `index`th character, for indexes that never go back
        let mut byte = |index: usize| {
            while read < index && chars.next().is_some() {
                read += 1;
            }
            chars.peek().map_or(self.buf.len(), |&(byte, _)| byte)
        };
        let mut pieces = Vec::with_capacity(ends.len());
        let mut tokens = tokens.into_iter().peekable();
        let (mut at, mut from_char, mut from_byte) = (0, 0, 0);
        for end in ends {
            let mut own: Vec<Token> = tokens.by_ref().take(end - at).collect();
            at = end;
            let (Some(first), Some(last)) = (own.first(), own.last()) else {
                continue;
            };
            let (start, stop) = (first.start, last.end + 1);
            let span = byte(start)..byte(stop);
            let bytes = from_byte..span.end;
            for token in &mut own {
                token.start -= from_char;
                token.end -= from_char;
            }
            (from_char, from_byte) = (stop, span.end);
            pieces.push(Piece {
                next: tokens.peek().map(|token| token.comments.clone()),
                tokens: own,
                bytes,
                span,
            });
        }
        pieces
    }

    fn give(&mut self, span: Range<usize>, trees: Trees) {
        self.ready.push_back(Statement {
            line: {
                let (at, lines) = self.counted;
                self.counted = (span.start, lines + newlines(&self.buf[at..span.start]));
                self.counted.1
            },
            sql: self.buf[span.clone()].to_owned(),
            span: self.offset + span.start..self.offset + span.end,
            trees,
        });
    }
}

/// Whether this statement opens a trigger, whose body may end with a bare `END`.
fn is_trigger(statement: &[Token]) -> bool {
    let kind = |at: usize| statement.get(at).map(|token| token.token_type);
    let explained = || statement.get(1).map(|token| token.text.to_uppercase());
    match kind(0) {
        Some(TokenType::CREATE) => {
            let at = if kind(1) == Some(TokenType::TEMPORARY) {
                2
            } else {
                1
            };
            kind(at) == Some(TokenType::TRIGGER)
        }
        Some(TokenType::COMMAND) => explained().is_some_and(|text| text.contains("TRIGGER")),
        _ => false,
    }
}

/// Line breaks as the tokenizer counts them: `\n`, `\r\n` and a lone `\r`.
fn newlines(text: &str) -> usize {
    let bytes = text.as_bytes();
    let ends_line = |(at, &byte): (usize, &u8)| {
        byte == b'\n' || byte == b'\r' && bytes.get(at + 1) != Some(&b'\n')
    };
    bytes
        .iter()
        .enumerate()
        .filter(|&found| ends_line(found))
        .count()
}

/// Parses one piece as a part of its script, and says whether a block in it is still open.
fn parse(
    dialect: &Dialect,
    options: &ParserOptions,
    mut tokens: Vec<Token>,
    sql: &str,
    later: bool,
    probe: bool,
) -> (Trees, bool) {
    let made = |token_type, text: &str| Token {
        token_type,
        text: text.into(),
        line: 1,
        col: 1,
        start: 0,
        end: 0,
        comments: Vec::new(),
    };
    // A statement before it, as in the script: a bare `END` reads differently after one
    let before = || {
        [
            made(TokenType::NUMBER, "0"),
            made(TokenType::SEMICOLON, ";"),
        ]
    };
    if dialect.is_tsql() {
        // T-SQL reads nothing else differently, and no statement is added where none is needed
        let after = later
            && tokens
                .first()
                .is_some_and(|t| t.token_type == TokenType::END);
        if after {
            // on no line, so no `Command` of the whole starts with them
            tokens.splice(0..0, before().map(|token| Token { line: 0, ..token }));
        }
        // `cut` keeps a block and a module whole, so a piece which fails hides no later one
        let mut trees = dialect.parse_tokens(sql, *options, tokens);
        // a `Command` of the whole piece holds no statement of ours
        if after
            && let Ok((ast, statements)) = &mut trees
            && statements
                .first()
                .copied()
                .flatten()
                .is_some_and(|id| ast[id].kind == Kind::Literal)
        {
            statements.remove(0);
        }
        return (trees, false);
    }
    let begins = tokens.iter().any(|t| t.token_type == TokenType::BEGIN);
    let add = |tokens: &mut Vec<Token>| {
        if later {
            tokens.splice(0..0, before());
        }
        if probe {
            if tokens
                .last()
                .is_none_or(|t| t.token_type != TokenType::SEMICOLON)
            {
                tokens.push(made(TokenType::SEMICOLON, ";"));
            }
            tokens.push(made(TokenType::STRING, SENTINEL));
        }
    };
    add(&mut tokens);
    // Trino's routine parser fails, rather than stops, where a block is cut
    let cuts = dialect.data.parser == ParserClass::Trino;
    let mut open = false;
    let result = Parser::new(dialect.clone(), *options).and_then(|p| p.parse(tokens, sql));
    let trees = result.map(|(ast, mut statements)| {
        if probe {
            let last = statements.pop().flatten();
            open =
                !last.is_some_and(|id| ast[id].kind == Kind::Literal && ast.name(id) == SENTINEL);
        }
        if later && !statements.is_empty() {
            statements.remove(0);
        }
        (ast, statements)
    });
    open |= probe && begins && trees.is_err() && cuts;
    (trees, open)
}

impl<R: BufRead> Iterator for Statements<R> {
    type Item = io::Result<Statement>;

    fn next(&mut self) -> Option<Self::Item> {
        while self.ready.is_empty() && !self.done {
            if let Err(error) = self.advance() {
                self.done = true;
                return Some(Err(error));
            }
        }
        self.ready.pop_front().map(Ok)
    }
}
