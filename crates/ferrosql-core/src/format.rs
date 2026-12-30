//! A SQL formatter: line breaks, indentation and spaces change, and on request the case of keywords.
//!
//! The rule is "refuse rather than change": every statement written is parsed again and compared with
//! the source. One that would differ in anything else stays as it was and is reported.

mod layout;

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;

use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::log::quietly;
use crate::parser::ParserOptions;
use crate::split::statements;
use crate::tokenizer_core::py_isspace;
use crate::tokens::{Token, TokenType, TokenizerConfig};
use layout::{Comment, Word, layout};

/// How [`format_sql`] writes keywords. The names of functions and types always stay as they are.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum KeywordCase {
    #[default]
    Preserve,
    Upper,
    Lower,
}

/// Where a comma goes when a list is broken over lines.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Comma {
    #[default]
    Trailing,
    Leading,
}

/// The style.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Options {
    /// Spaces per level.
    pub indent: u8,
    /// Longest line, where the SQL has a place to break it.
    pub width: usize,
    pub keyword_case: KeywordCase,
    pub comma: Comma,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            indent: 2,
            width: 88,
            keyword_case: KeywordCase::default(),
            comma: Comma::default(),
        }
    }
}

/// Why a statement stayed as it was.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Reason {
    /// It does not tokenize or parse.
    Parse,
    /// The parser only keeps it as raw text (`exp.Command`).
    Command,
    /// A block of several statements, or a batch separator such as `GO`.
    Block,
    /// The formatted statement would not have been the same.
    Changed,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Parse => "it does not parse",
            Self::Command => "its syntax is only kept as raw text",
            Self::Block => "blocks and batches are not supported",
            Self::Changed => "formatting would have changed it",
        })
    }
}

/// A statement that was not formatted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Unchanged {
    /// The line to look at, counted from 1: that of the error if it does not parse, else its first.
    pub line: usize,
    pub reason: Reason,
    /// The column and message of the tokenizer or parser, such as `col 15: Invalid expression`.
    pub error: Option<String>,
}

impl Unchanged {
    fn new(line: usize, reason: Reason) -> Self {
        Self {
            line,
            reason,
            error: None,
        }
    }

    /// Moved to where `error` is in `source`, if it says.
    fn at(mut self, source: &str, error: &SqlglotError) -> Self {
        let (at, message) = match error {
            SqlglotError::Parse(found) => match found.errors.first() {
                Some(detail) => (
                    detail.line.zip(detail.col),
                    detail.description.as_deref().unwrap_or(&found.message),
                ),
                None => (None, found.message.as_str()),
            },
            SqlglotError::Token(found) => {
                let end = found.end.and_then(|end| usize::try_from(end).ok());
                (end.map(|end| position(source, end)), found.message.as_str())
            }
            _ => return self,
        };
        // one line per statement, also where the message quotes the SQL
        let message = message.replace(['\r', '\n'], " ");
        self.error = Some(match at {
            Some((line, col)) => {
                self.line = usize::try_from(line).unwrap_or(self.line);
                format!("col {col}: {message}")
            }
            None => message,
        });
        self
    }
}

/// Line and column, from 1, of the character at `offset`.
fn position(source: &str, offset: usize) -> (i64, i64) {
    source
        .chars()
        .take(offset)
        .fold((1, 1), |(line, col), c| match c {
            '\n' => (line + 1, 1),
            _ => (line, col + 1),
        })
}

/// What [`format_sql`] gives.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Formatted {
    pub sql: String,
    /// The number of statements, with the unchanged ones.
    pub statements: usize,
    pub unchanged: Vec<Unchanged>,
}

/// Formats the statements of `sql`. Formatting the result again changes nothing.
///
/// An error only comes from a dialect that cannot be read statement by statement (Athena, DAX).
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::format::{Options, format_sql};
///
/// let dialect = Dialect::get_or_raise("databricks")?;
/// let options = Options { width: 30, ..Options::default() };
/// let found = format_sql("select a, -- first\n  nvl(b,0) from t where c=1", &dialect, &options)?;
/// assert_eq!(found.sql, "select\n  a, -- first\n  nvl(b, 0)\nfrom t\nwhere c = 1");
/// # Ok::<(), ferrosql_core::errors::SqlglotError>(())
/// ```
pub fn format_sql(
    sql: &str,
    dialect: &Dialect,
    options: &Options,
) -> Result<Formatted, SqlglotError> {
    quietly(|| {
        let config = dialect.tokenizer_config()?;
        let (mark, body) = match sql.strip_prefix('\u{feff}') {
            Some(body) => ("\u{feff}", body),
            None => ("", sql),
        };
        let tokens = match dialect.tokenize(body) {
            Ok(tokens) => tokens,
            Err(error) => {
                return Ok(Formatted {
                    sql: sql.to_owned(),
                    statements: 1,
                    unchanged: vec![Unchanged::new(1, Reason::Parse).at(body, &error)],
                });
            }
        };
        let mut found = format_script(body, dialect, config, options)?;
        if found.sql != body && !same_tokens(&tokens, &found.sql, dialect, options) {
            found.sql = body.to_owned();
            found.unchanged = vec![Unchanged::new(1, Reason::Changed)];
        }
        found.sql.insert_str(0, mark);
        Ok(found)
    })
}

fn format_script(
    sql: &str,
    dialect: &Dialect,
    config: &TokenizerConfig,
    options: &Options,
) -> Result<Formatted, SqlglotError> {
    let formatter = Formatter {
        dialect,
        config,
        options,
        newline: match sql.find('\n') {
            Some(at) if sql[..at].ends_with('\r') => "\r\n",
            _ => "\n",
        },
    };
    let mut found = Formatted {
        sql: String::with_capacity(sql.len()),
        statements: 0,
        unchanged: Vec::new(),
    };
    let mut end = 0;
    for statement in statements(dialect.clone(), sql.as_bytes(), ParserOptions::default())? {
        let statement = statement.map_err(|error| SqlglotError::Value(error.to_string()))?;
        let gap = &sql[end..statement.span.start];
        end = statement.span.end;
        found.statements += 1;
        let mut failed = None;
        let written = formatter.statement(
            &statement.sql,
            gap.chars().count(),
            statement.trees.map_err(|error| {
                failed = Some(error);
                Reason::Parse
            }),
        );
        formatter.between(gap, &mut found.sql, true);
        match written {
            Ok(written) => found.sql.push_str(&written),
            Err(reason) => {
                found.sql.push_str(&statement.sql);
                let unchanged = Unchanged::new(statement.line, reason);
                // lines of the errors of `statements` are the script's
                found.unchanged.push(match &failed {
                    Some(error) => unchanged.at(sql, error),
                    None => unchanged,
                });
            }
        }
    }
    if formatter.between(&sql[end..], &mut found.sql, false) {
        found.sql.push_str(formatter.newline);
    }
    Ok(found)
}

type Trees = (Ast, Vec<Option<NodeId>>);

struct Formatter<'a> {
    dialect: &'a Dialect,
    config: &'a TokenizerConfig,
    options: &'a Options,
    newline: &'static str,
}

impl Formatter<'_> {
    /// The statement, formatted. `offset` is where the positions in its `trees` count from.
    fn statement(
        &self,
        sql: &str,
        offset: usize,
        trees: Result<Trees, Reason>,
    ) -> Result<String, Reason> {
        let trees = trees?;
        let (written, trees) = self.rewrite(sql, offset, &trees)?;
        // What is not stable is not formatted
        match trees {
            Some(trees) if self.rewrite(&written, 0, &trees)?.0 != written => Err(Reason::Changed),
            _ => Ok(written),
        }
    }

    /// The first layout that is still the same statement, with its trees unless it is `sql` itself.
    fn rewrite(
        &self,
        sql: &str,
        offset: usize,
        trees: &Trees,
    ) -> Result<(String, Option<Trees>), Reason> {
        let (ast, roots) = trees;
        let mut names = HashSet::new();
        let mut heredocs = 0;
        for id in roots.iter().flatten().flat_map(|&root| ast.dfs(root)) {
            match ast[id].kind {
                // `GO` is reported as a batch, below
                Kind::Command if ast.text(id, "this") != "GO" => return Err(Reason::Command),
                Kind::Heredoc => heredocs += 1,
                // With its text, as the positions within a hint count from the hint
                Kind::Identifier => {
                    let start = ast[id].meta.get("start").as_int();
                    names.extend(start.map(|start| (start, ast.text(id, "this"))));
                }
                _ => {}
            }
        }
        let tokens = self.dialect.tokenize(sql).map_err(|_| Reason::Parse)?;
        self.check_single(&tokens)?;

        let preserve = Options {
            keyword_case: KeywordCase::Preserve,
            ..*self.options
        };
        let name = |start: usize, text: &str| {
            i64::try_from(start + offset).is_ok_and(|at| names.contains(&(at, text)))
        };
        for (options, verbatim) in [(self.options, false), (&preserve, false), (&preserve, true)] {
            let words = self
                .words(sql, &tokens, options, heredocs, name)
                .ok_or(Reason::Changed)?;
            let written = layout(&words, options, verbatim, self.newline);
            if written == sql {
                return Ok((written, None));
            }
            let Ok(again) = self.dialect.parse(&written, ParserOptions::default()) else {
                continue;
            };
            if same_trees(trees, &again) && same_tokens(&tokens, &written, self.dialect, options) {
                return Ok((written, Some(again)));
            }
        }
        Err(Reason::Changed)
    }

    fn check_single(&self, tokens: &[Token]) -> Result<(), Reason> {
        let end = tokens
            .iter()
            .position(|token| token.token_type == TokenType::SEMICOLON)
            .unwrap_or(tokens.len());
        let more = tokens[end..]
            .iter()
            .any(|token| token.token_type != TokenType::SEMICOLON);
        // `GO` ends a batch only on a line of its own, and reads as an alias here
        let batches = matches!(self.dialect.data.name, "tsql" | "fabric")
            && tokens
                .iter()
                .any(|token| token.text.eq_ignore_ascii_case("GO"));
        match more || batches {
            true => Err(Reason::Block),
            false => Ok(()),
        }
    }

    /// The tokens as they stand in `sql`; `None` if there is something between them which is neither
    /// a blank nor a comment.
    fn words<'a>(
        &self,
        sql: &'a str,
        tokens: &[Token],
        options: &Options,
        mut heredocs: usize,
        is_name: impl Fn(usize, &str) -> bool,
    ) -> Option<Vec<Word<'a>>> {
        let mut chars = sql.char_indices().map(|(at, _)| at).chain([sql.len()]);
        let mut next_char = 0;
        // The byte at a character. These never go back.
        let mut byte = |index: usize| {
            let found = chars.nth(index.checked_sub(next_char)?);
            next_char = index + 1;
            found
        };
        let mut words: Vec<Word<'a>> = Vec::with_capacity(tokens.len());
        let (mut end, mut end_char) = (0, 0);
        for token in tokens {
            // `1L` is three tokens in one place
            if token.start < end_char {
                continue;
            }
            // The first of two that meet has its end where the other starts
            let start = if token.start == end_char && end_char > 0 {
                end
            } else {
                byte(token.start)?
            };
            let gap = &sql[end..start];
            end_char = token.end + 1;
            // Some dialects read `$$ .. $$` token by token, and the parser takes its text
            if heredocs > 0 && token.text == "$" {
                heredocs -= 1;
                let length = heredoc(&sql[start..])?;
                end_char = token.start + sql[start..start + length].chars().count();
            }
            end = byte(end_char)?;
            let text = &sql[start..end];
            let (comments, lines) = self.gap(gap)?;
            let is_word = !matches!(token.token_type, TokenType::IDENTIFIER | TokenType::NUMBER)
                && text.starts_with(|c: char| c.is_ascii_alphabetic())
                && text
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || py_isspace(c));
            let is_word = is_word && !is_name(token.start, text);
            let text = match is_word && text.contains(py_isspace) {
                true => Cow::from(
                    text.split(py_isspace)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" "),
                ),
                false => Cow::from(text),
            };
            let keyword = match is_word {
                true => text.to_ascii_uppercase(),
                false => String::new(),
            };
            words.push(Word {
                kind: token.token_type,
                text,
                keyword,
                comments,
                gap: !gap.is_empty(),
                newline: lines > 0,
            });
        }
        for at in 0..words.len() {
            let keyword = words[at].keyword.as_str();
            // `LEFT(a, 1)`, but not `WHEN NOT MATCHED THEN INSERT (a)`
            if FUNCTIONS.contains(&keyword)
                && words.get(at + 1).is_some_and(|next| next.text == "(")
                && (keyword != "INSERT" || words[0].keyword != "MERGE")
            {
                words[at].keyword.clear();
            } else if KEYWORDS.contains(&keyword) {
                match options.keyword_case {
                    KeywordCase::Preserve => {}
                    KeywordCase::Upper => words[at].text = Cow::from(keyword.to_owned()),
                    KeywordCase::Lower => words[at].text = Cow::from(keyword.to_ascii_lowercase()),
                }
            }
        }
        move_comments(&mut words, options.comma);
        Some(words)
    }

    /// The comments between two tokens and the number of line breaks after the last one. `None` if
    /// there is anything else but blanks, or a comment without an end.
    fn gap<'a>(&self, gap: &'a str) -> Option<(Vec<Comment<'a>>, usize)> {
        let mut comments: Vec<Comment<'a>> = Vec::new();
        let (mut at, mut lines) = (0, 0);
        while let Some(next) = gap[at..].chars().next() {
            if py_isspace(next) {
                at += next.len_utf8();
                lines += usize::from(next == '\n');
                continue;
            }
            let rest = &gap[at..];
            let known = self.config.comments.iter();
            let (open, close) = known
                .filter(|(open, _)| rest.starts_with(open.as_str()))
                .max_by_key(|(open, _)| open.len())?;
            let length = match close {
                Some(close) => self.block_comment(rest, open, close)?,
                None if self.config.comments_terminate_at_newline_only => {
                    rest.find('\n').unwrap_or(rest.len())
                }
                None => rest.find(['\n', '\r']).unwrap_or(rest.len()),
            };
            if let Some(last) = comments.last_mut() {
                last.ends |= lines > 0;
            }
            comments.push(Comment {
                text: rest[..length].trim_end_matches('\r'),
                own: lines > 0,
                ends: close.is_none(),
                blank: lines > 1,
            });
            at += length;
            lines = 0;
        }
        if let Some(last) = comments.last_mut() {
            last.ends |= lines > 0;
        }
        Some((comments, lines))
    }

    /// The length of the comment that `text` starts with.
    fn block_comment(&self, text: &str, open: &str, close: &str) -> Option<usize> {
        let (mut at, mut depth) = (open.len(), 1);
        loop {
            let rest = &text[at..];
            if rest.starts_with(close) {
                at += close.len();
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            } else if self.config.nested_comments && rest.starts_with(open) {
                at += open.len();
                depth += 1;
            } else {
                at += rest.chars().next()?.len_utf8();
            }
        }
    }

    /// Writes what stands between two statements, up to where the next one starts if there is one.
    /// Returns whether a line break ends it.
    fn between(&self, gap: &str, out: &mut String, more: bool) -> bool {
        let Some((comments, lines)) = self.gap(gap) else {
            out.push_str(gap);
            return false;
        };
        for comment in &comments {
            if !out.is_empty() {
                let breaks = usize::from(comment.own) + usize::from(comment.blank);
                self.separate(out, breaks);
            }
            out.push_str(comment.text);
        }
        if more && !out.is_empty() {
            let breaks = match comments.last() {
                Some(last) if !last.ends => 0,
                _ => lines.clamp(1, 2),
            };
            self.separate(out, breaks);
        }
        lines > 0
    }

    fn separate(&self, out: &mut String, breaks: usize) {
        match breaks {
            0 => out.push(' '),
            _ => out.extend(std::iter::repeat_n(self.newline, breaks)),
        }
    }
}

/// Puts the comments at the end of an item on the side of the comma where the line ends.
fn move_comments(words: &mut [Word<'_>], comma: Comma) {
    for at in 1..words.len() {
        // From the comma to the word after it, or from there to the comma
        let (of, to) = match comma {
            Comma::Trailing => (at - 1, at),
            Comma::Leading => (at, at - 1),
        };
        let comments = &words[of].comments;
        // MySQL runs what is in `/*! */`
        let runs = |comment: &Comment<'_>| {
            comment.text.starts_with("/*!") || comment.text.starts_with("/*M!")
        };
        if words[at - 1].text != ","
            || comments.last().is_none_or(|last| !last.ends)
            || comments.iter().any(runs)
        {
            continue;
        }
        let mut moved = std::mem::take(&mut words[of].comments);
        let target = &mut words[to].comments;
        // What follows a comment that ends its line starts one
        match comma {
            Comma::Trailing => {
                if let Some(first) = target.first_mut() {
                    first.own = true;
                }
                target.splice(0..0, moved);
            }
            Comma::Leading => {
                if target.last().is_some_and(|last| last.ends) {
                    moved[0].own = true;
                }
                target.append(&mut moved);
            }
        }
    }
}

/// The length of the `$tag$ .. $tag$` that `text` starts with.
fn heredoc(text: &str) -> Option<usize> {
    let tag = text[1..].find('$')? + 2;
    Some(tag + text[tag..].find(&text[..tag])? + tag)
}

/// Whether both hold the same statements, comments and positions aside.
fn same_trees((a, a_roots): &Trees, (b, b_roots): &Trees) -> bool {
    // A comment behind a semicolon is a node of its own
    let roots = |ast: &Ast, roots: &[Option<NodeId>]| -> Vec<NodeId> {
        let roots = roots.iter().flatten().copied();
        roots.filter(|&id| !ast.is(id, Kind::Semicolon)).collect()
    };
    let (a_roots, b_roots) = (roots(a, a_roots), roots(b, b_roots));
    if a_roots.len() != b_roots.len() {
        return false;
    }
    let mut nodes: Vec<(NodeId, NodeId)> = a_roots.into_iter().zip(b_roots).collect();
    let mut values: Vec<(&Value, &Value)> = Vec::new();
    while let Some((x, y)) = nodes.pop() {
        let (x, y) = (&a[x], &b[y]);
        if x.kind != y.kind
            || x.subclass != y.subclass
            || x.args.entries().len() != y.args.entries().len()
        {
            return false;
        }
        match (x.dtype, y.dtype) {
            (None, None) => {}
            (Some(x), Some(y)) => nodes.push((x, y)),
            _ => return false,
        }
        // These keep the text of a keyword
        let any_case = matches!(x.kind, Kind::WindowSpec | Kind::Var);
        for ((x_key, x), (y_key, y)) in x.args.iter().zip(y.args.iter()) {
            if x_key != y_key {
                return false;
            }
            values.push((x, y));
        }
        while let Some(pair) = values.pop() {
            match pair {
                (Value::Node(x), Value::Node(y)) => nodes.push((*x, *y)),
                (Value::List(x), Value::List(y)) if x.len() == y.len() => {
                    values.extend(x.iter().zip(y));
                }
                (Value::Str(x), Value::Str(y)) if any_case && same_keyword(x, y) => {}
                (x, y) if x == y => {}
                _ => return false,
            }
        }
    }
    true
}

/// Whether both are the same keyword in any case.
fn same_keyword(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) && KEYWORDS.contains(&a.to_ascii_uppercase().as_str())
}

/// Whether both have the same tokens in the same order, and the same comments.
fn same_tokens(a: &[Token], b: &str, dialect: &Dialect, options: &Options) -> bool {
    let Ok(b) = dialect.tokenize(b) else {
        return false;
    };
    let comments = |tokens: &[Token]| {
        let all = tokens.iter().flat_map(|token| &token.comments);
        let mut all: Vec<String> = all
            .map(|comment| comment.trim_end_matches('\r').to_owned())
            .collect();
        all.sort_unstable();
        all
    };
    let same_text = |x: &Token, y: &Token| {
        x.text == y.text
            || options.keyword_case != KeywordCase::Preserve && same_keyword(&x.text, &y.text)
    };
    a.len() == b.len()
        && a.iter()
            .zip(&b)
            .all(|(x, y)| x.token_type == y.token_type && same_text(x, y))
        && comments(a) == comments(&b)
}

/// Keywords that are also functions.
const FUNCTIONS: &[&str] = &[
    "ANY", "CUBE", "FIRST", "IF", "INSERT", "LAST", "LEFT", "REPLACE", "RIGHT", "ROLLUP", "ROW",
    "SCHEMA", "DATABASE", "VERSION",
];

/// What `keyword_case` applies to. Types and functions are left out.
#[rustfmt::skip]
const KEYWORDS: &[&str] = &[
    "ADD", "ALL", "ALTER", "AND", "ANTI", "ANY", "AS", "ASC", "ASOF", "ATTACH", "BETWEEN", "BY",
    "CASE", "CLUSTER BY", "COLUMN", "COMMENT", "CONFLICT", "CONSTRAINT", "COPY", "CREATE", "CROSS",
    "CUBE", "CURRENT", "DATABASE", "DECLARE", "DEFAULT", "DELETE", "DESC", "DESCRIBE", "DISTINCT",
    "DISTRIBUTE BY", "DO", "DROP", "ELSE", "END", "ESCAPE", "EXCEPT", "EXCLUDE", "EXISTS",
    "EXPLAIN", "FALSE", "FETCH", "FILTER", "FIRST", "FOLLOWING", "FOREIGN KEY", "FROM", "FULL",
    "FUNCTION", "GROUP", "GROUP BY", "GROUPING SETS", "HAVING", "IF", "ILIKE", "IN", "INNER",
    "INSERT", "INTERSECT", "INTERVAL", "INTO", "IS", "JOIN", "LANGUAGE", "LAST", "LATERAL", "LEFT",
    "LIKE", "LIMIT", "LOCAL", "LOCATION", "MATCHED", "MERGE", "MINUS", "NATURAL", "NOT", "NOTHING",
    "NULL", "NULLS", "OF", "OFFSET", "ON", "OPTIONS", "OR", "ORDER BY", "ORDINALITY", "OUTER",
    "OVER", "OVERWRITE", "PARTITION BY", "PARTITIONED BY", "PIVOT", "PRECEDING", "PRIMARY KEY",
    "QUALIFY", "RANGE", "RECURSIVE", "REFERENCES", "REPLACE", "RETURN", "RETURNING", "RETURNS",
    "RIGHT", "RLIKE", "ROLLUP", "ROW", "ROWS", "SAMPLE", "SCHEMA", "SELECT", "SEMI", "SET",
    "SORT BY", "TABLE", "TABLESAMPLE", "TBLPROPERTIES", "TEMP", "TEMPORARY", "THEN", "TO", "TOP",
    "TRUE", "TRUNCATE", "UNBOUNDED", "UNION", "UNPIVOT", "UPDATE", "USE", "USING", "VALUES",
    "VERSION", "VIEW", "WHEN", "WHERE", "WINDOW", "WITH", "WITHIN", "WITHOUT",
];
