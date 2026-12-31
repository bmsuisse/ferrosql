//! A SQL formatter: line breaks, indentation and spaces change, and on request the case of keywords.
//!
//! The rule is "refuse rather than change": every statement written is parsed again and compared with
//! the source. One that would differ in anything else stays as it was and is reported.

mod directives;
mod layout;
mod print;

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
use directives::{fmt_directive, scan_comments, write_gap};
use layout::{Comment, Word, layout};

/// Preset formatting style.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Style {
    #[default]
    Default,
    /// Layout compatible with `shandy-sqlfmt` (defaults: `indent=4`, `width=88`, `keyword_case=Lower`).
    Sqlfmt,
}

/// How [`format_sql`] writes keywords. Function names also lowercase under [`Style::Sqlfmt`].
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
    pub style: Style,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            indent: 2,
            width: 88,
            keyword_case: KeywordCase::default(),
            comma: Comma::default(),
            style: Style::default(),
        }
    }
}

impl Options {
    /// Preset matching `shandy-sqlfmt` defaults (`indent: 4`, `width: 88`, `keyword_case: Lower`).
    pub fn sqlfmt() -> Self {
        Self {
            indent: 4,
            width: 88,
            keyword_case: KeywordCase::Lower,
            comma: Comma::Trailing,
            style: Style::Sqlfmt,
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
    let mut fmt_off = false;
    for statement in statements(dialect.clone(), sql.as_bytes(), ParserOptions::default())? {
        let statement = statement.map_err(|error| SqlglotError::Value(error.to_string()))?;
        let gap = &sql[end..statement.span.start];
        end = statement.span.end;
        found.statements += 1;
        write_gap(gap, config, &mut fmt_off, &mut found.sql, |part, out| {
            formatter.between(part, out, true);
        });
        if fmt_off && !statement.sql.contains("--") {
            found.sql.push_str(&statement.sql);
            continue;
        }
        let started_off = fmt_off;
        let mut failed = None;
        let written = formatter.statement(
            &statement.sql,
            gap.chars().count(),
            statement.trees.map_err(|error| {
                failed = Some(error);
                Reason::Parse
            }),
            &mut fmt_off,
        );
        match written {
            Ok(written) => found.sql.push_str(&written),
            Err(reason) => {
                found.sql.push_str(&statement.sql);
                if !started_off {
                    let unchanged = Unchanged::new(statement.line, reason);
                    // lines of the errors of `statements` are the script's
                    found.unchanged.push(match &failed {
                        Some(error) => unchanged.at(sql, error),
                        None => unchanged,
                    });
                }
            }
        }
    }
    let tail = &sql[end..];
    write_gap(tail, config, &mut fmt_off, &mut found.sql, |part, out| {
        if formatter.between(part, out, false) {
            out.push_str(formatter.newline);
        }
    });
    Ok(found)
}

type Trees = (Ast, Vec<Option<NodeId>>);

struct WordMode<'a> {
    options: &'a Options,
    heredocs: usize,
    start_off: bool,
    recase: bool,
}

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
        fmt_off: &mut bool,
    ) -> Result<String, Reason> {
        let trees = trees?;
        let start_off = *fmt_off;
        let (written, trees, end_off) = self.rewrite(sql, offset, &trees, start_off)?;
        // What is not stable is not formatted
        match trees {
            Some(trees) if self.rewrite(&written, 0, &trees, start_off)?.0 != written => {
                Err(Reason::Changed)
            }
            _ => {
                *fmt_off = end_off;
                Ok(written)
            }
        }
    }

    /// The first layout that is still the same statement, with its trees unless it is `sql` itself.
    fn rewrite(
        &self,
        sql: &str,
        offset: usize,
        trees: &Trees,
        start_off: bool,
    ) -> Result<(String, Option<Trees>, bool), Reason> {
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
        for (options, verbatim, recase) in [
            (self.options, false, true),
            (&preserve, false, false),
            (&preserve, true, false),
        ] {
            let mode = WordMode {
                options,
                heredocs,
                start_off,
                recase,
            };
            let (words, raw_tail, end_off) = self
                .words(sql, &tokens, mode, name)
                .ok_or(Reason::Changed)?;
            let written = layout(&words, raw_tail, options, verbatim, self.newline);
            if written == sql {
                return Ok((written, None, end_off));
            }
            let Ok(again) = self.dialect.parse(&written, ParserOptions::default()) else {
                continue;
            };
            let lowercase_fns = recase && options.style == Style::Sqlfmt;
            if same_trees(trees, &again, lowercase_fns)
                && same_tokens(&tokens, &written, self.dialect, options)
            {
                return Ok((written, Some(again), end_off));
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
        mode: WordMode<'_>,
        is_name: impl Fn(usize, &str) -> bool,
    ) -> Option<(Vec<Word<'a>>, Option<&'a str>, bool)> {
        let WordMode {
            options,
            mut heredocs,
            start_off,
            recase,
        } = mode;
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
        let mut fmt_off = start_off;
        let mut raw_start = start_off.then_some(0_usize);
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
            let gap_start = end;
            end_char = token.end + 1;
            // Some dialects read `$$ .. $$` token by token, and the parser takes its text
            if heredocs > 0 && token.text == "$" {
                heredocs -= 1;
                let length = heredoc(&sql[start..])?;
                end_char = token.start + sql[start..start + length].chars().count();
            }
            end = byte(end_char)?;
            let text = &sql[start..end];
            let (raw_comments, lines) = scan_comments(gap, self.config)?;
            let mut comments = Vec::new();
            let mut raw_before = None;
            for comment in raw_comments {
                let directive = fmt_directive(comment.text);
                if !fmt_off {
                    comments.push(Comment {
                        text: comment.text,
                        indent: comment.indent,
                        own: comment.own,
                        ends: comment.ends,
                        blank: comment.blank,
                    });
                    if directive == Some(true) {
                        fmt_off = true;
                        raw_start = Some(gap_start + comment.after_line);
                    }
                } else if directive == Some(false) {
                    if let Some(rs) = raw_start.take() {
                        raw_before = Some(sql[rs..gap_start + comment.end].trim_end_matches('\r'));
                    }
                    fmt_off = false;
                }
            }
            let raw = fmt_off;
            let is_word = !matches!(token.token_type, TokenType::IDENTIFIER | TokenType::NUMBER)
                && text.starts_with(|c: char| c.is_ascii_alphabetic())
                && text
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || py_isspace(c));
            let is_word = is_word && !is_name(token.start, text);
            let text = match !raw && is_word && text.contains(py_isspace) {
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
                raw,
                raw_before,
            });
        }
        let sqlfmt = options.style == Style::Sqlfmt;
        let type_tokens = self.dialect.data.parser.flags().type_tokens;
        for at in 0..words.len() {
            if words[at].raw {
                continue;
            }
            let keyword = words[at].keyword.as_str();
            let is_call = words.get(at + 1).is_some_and(|next| next.text == "(");
            // `LEFT(a, 1)`, but not `WHEN NOT MATCHED THEN INSERT (a)`
            if FUNCTIONS.contains(&keyword)
                && is_call
                && (keyword != "INSERT" || words[0].keyword != "MERGE")
            {
                if recase && sqlfmt {
                    words[at].text = Cow::from(keyword.to_ascii_lowercase());
                }
                words[at].keyword.clear();
            } else if KEYWORDS.contains(&keyword) {
                if recase {
                    match options.keyword_case {
                        KeywordCase::Preserve => {}
                        KeywordCase::Upper => words[at].text = Cow::from(keyword.to_owned()),
                        KeywordCase::Lower => {
                            words[at].text = Cow::from(keyword.to_ascii_lowercase())
                        }
                    }
                }
            } else if recase && sqlfmt && !keyword.is_empty() {
                let is_type = options.keyword_case == KeywordCase::Lower
                    && words[at].kind != TokenType::VAR
                    && type_tokens.contains(words[at].kind);
                if is_call || is_type {
                    words[at].text = Cow::from(keyword.to_ascii_lowercase());
                }
            }
        }
        move_comments(&mut words, options.comma);
        let raw_tail = raw_start.map(|rs| sql[rs..].trim_end_matches('\r'));
        Some((words, raw_tail, fmt_off))
    }

    /// Writes what stands between two statements, up to where the next one starts if there is one.
    /// Returns whether a line break ends it.
    fn between(&self, gap: &str, out: &mut String, more: bool) -> bool {
        let Some((comments, lines)) = scan_comments(gap, self.config) else {
            out.push_str(gap);
            return false;
        };
        let two_spaces = self.options.style == Style::Sqlfmt;
        for comment in &comments {
            let at_start = out.is_empty();
            if !at_start {
                let breaks = usize::from(comment.own) + usize::from(comment.blank);
                if breaks == 0 && two_spaces && comment.ends {
                    out.push_str("  ");
                } else {
                    self.separate(out, breaks);
                }
            }
            if (comment.own || at_start) && fmt_directive(comment.text).is_some() {
                out.push_str(comment.indent);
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
            || words[at - 1].raw
            || words[at].raw
            || words[at].raw_before.is_some()
            || comments.last().is_none_or(|last| !last.ends)
            || comments
                .iter()
                .any(|comment| runs(comment) || fmt_directive(comment.text).is_some())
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
fn same_trees((a, a_roots): &Trees, (b, b_roots): &Trees, lowercase_fns: bool) -> bool {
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
        let any_fn = lowercase_fns
            && matches!(
                x.kind,
                Kind::Anonymous | Kind::AnonymousAggFunc | Kind::CombinedAggFunc
            );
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
                (Value::Str(x), Value::Str(y))
                    if any_fn && x.eq_ignore_ascii_case(y) && y == &x.to_ascii_lowercase() => {}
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
    let sqlfmt = options.style == Style::Sqlfmt;
    let type_tokens = dialect.data.parser.flags().type_tokens;
    let same_text = |i: usize, x: &Token, y: &Token| {
        x.text == y.text
            || options.keyword_case != KeywordCase::Preserve && same_keyword(&x.text, &y.text)
            || sqlfmt
                && !matches!(x.token_type, TokenType::IDENTIFIER | TokenType::NUMBER)
                && y.text.eq_ignore_ascii_case(&x.text)
                && (a
                    .get(i + 1)
                    .is_some_and(|next| next.token_type == TokenType::L_PAREN)
                    || options.keyword_case == KeywordCase::Lower
                        && x.token_type != TokenType::VAR
                        && type_tokens.contains(x.token_type))
    };
    a.len() == b.len()
        && a.iter()
            .zip(&b)
            .enumerate()
            .all(|(i, (x, y))| x.token_type == y.token_type && same_text(i, x, y))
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
