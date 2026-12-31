//! Where a statement's tokens go: groups of tokens that stay on one line if they fit, and otherwise
//! break at all of their own break points. No recursion, and linear in the tokens.

use std::borrow::Cow;

use super::print::print;
use super::{Comma, Options, Style};
use crate::tokens::TokenType;

#[derive(Clone, Copy, Debug)]
pub(super) struct Comment<'a> {
    pub text: &'a str,
    pub indent: &'a str,
    /// It starts its line.
    pub own: bool,
    /// Nothing follows it on its line.
    pub ends: bool,
    /// A blank line precedes it.
    pub blank: bool,
}

/// A token as it is written, with what stands before it.
#[derive(Debug)]
pub(super) struct Word<'a> {
    pub kind: TokenType,
    pub text: Cow<'a, str>,
    /// Uppercase if the token is a keyword here; empty for names, literals and symbols.
    pub keyword: String,
    pub comments: Vec<Comment<'a>>,
    /// Something separates it from the token before.
    pub gap: bool,
    pub newline: bool,
    /// Inside a `-- fmt: off` .. `-- fmt: on` region.
    pub raw: bool,
    /// Verbatim source slice ending at `-- fmt: on` just before this word.
    pub raw_before: Option<&'a str>,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Op<'a> {
    Nothing,
    Text(&'a str),
    Comment(Comment<'a>),
    Raw(&'a str),
    Space,
    /// A line break in a broken group, else a space.
    Line,
    /// A line break in a broken group, else nothing.
    Break,
    /// A line break always.
    Newline,
    Open,
    Close,
    Indent,
    Dedent,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ClauseStyle {
    /// Items separated by commas, on their own lines when broken.
    List,
    /// The same, separated by `AND` and `OR`.
    Condition,
    /// A list that continues the clause before it: the `SET` of `WHEN MATCHED THEN UPDATE SET`.
    Continued,
    Join,
    On,
    When,
    /// The first words of a statement or parenthesis that are no clause of a query.
    Start,
    Plain,
}

struct Clause {
    style: ClauseStyle,
    /// The op that indents the body, and the one that breaks before it.
    indent: Option<usize>,
    line: Option<usize>,
    /// Break points at this level. Without one the body stays behind the keyword.
    breaks: usize,
    is_with: bool,
    has_open: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Query,
    /// `CREATE`, up to its query.
    Create,
    Merge,
    /// Any other statement: only a `SELECT` in it is laid out.
    Other,
    Case,
    /// Arguments, an expression, a list of columns.
    Items,
}

struct Frame {
    /// What opened it; empty for a statement and for `CASE`.
    open: &'static str,
    mode: Mode,
    first: usize,
    has_comma: bool,
    clause: Option<Clause>,
    /// `BETWEEN`s whose `AND` is still to come.
    between: usize,
    /// Wrap the body inside an inner fill group so lists/window specs stay on one line if they fit.
    fill: bool,
    filled: bool,
}

struct Builder<'a> {
    words: &'a [Word<'a>],
    options: &'a Options,
    /// Keep the spaces of the source instead of adding or removing any.
    verbatim: bool,
    ops: Vec<Op<'a>>,
    frames: Vec<Frame>,
    /// Whether a query starts at each word.
    query: Vec<bool>,
    /// Whether the bracket at each word has a comma of its own.
    commas: Vec<bool>,
    /// The `JOIN` of the join that was started last.
    join: usize,
}

const QUERY: &[&str] = &["SELECT", "WITH", "FROM", "VALUES"];
const WINDOW: &[&str] = &[
    "PARTITION BY",
    "ORDER BY",
    "CLUSTER BY",
    "DISTRIBUTE BY",
    "SORT BY",
    "WHERE",
];
const JOINS: &[&str] = &[
    "NATURAL",
    "LEFT",
    "RIGHT",
    "FULL",
    "INNER",
    "OUTER",
    "CROSS",
    "SEMI",
    "ANTI",
    "ASOF",
    "POSITIONAL",
    "GLOBAL",
    "ANY",
];
/// Parts of a `CREATE` after the columns.
const CREATE: &[&str] = &[
    "USING",
    "PARTITIONED BY",
    "CLUSTER BY",
    "COMMENT",
    "TBLPROPERTIES",
    "LOCATION",
    "OPTIONS",
    "RETURNS",
    "LANGUAGE",
    "RETURN",
];
/// Keywords that are never the name of a function, so a parenthesis after them stands apart.
const APART: &[&str] = &[
    "AND",
    "AS",
    "BY",
    "ELSE",
    "EXCEPT",
    "FROM",
    "GROUP BY",
    "HAVING",
    "IN",
    "INTERSECT",
    "JOIN",
    "NOT",
    "ON",
    "OR",
    "ORDER BY",
    "OVER",
    "PARTITION BY",
    "SELECT",
    "THEN",
    "UNION",
    "WHEN",
    "WHERE",
];
const TYPES: &[&str] = &["ARRAY", "MAP", "STRUCT"];

impl Word<'_> {
    fn is(&self, text: &str) -> bool {
        self.text == text
    }

    fn opens(&self) -> bool {
        matches!(&*self.text, "(" | "[" | "{")
    }

    fn closes(&self) -> bool {
        matches!(&*self.text, ")" | "]" | "}")
    }

    /// Made of operator characters only.
    fn is_symbol(&self) -> bool {
        self.text
            .bytes()
            .all(|b| b.is_ascii_punctuation() && !b"()[]{}'\"`,;_".contains(&b))
    }

    /// `=`, `<` and other operators that always have two operands.
    fn is_comparison(&self) -> bool {
        matches!(
            &*self.text,
            "=" | "==" | "<" | ">" | "<=" | ">=" | "<>" | "!=" | "<=>" | "||" | "=>" | ":="
        )
    }

    /// Operators which may also be a sign or a wildcard.
    fn is_arithmetic(&self) -> bool {
        matches!(
            &*self.text,
            "+" | "-" | "*" | "/" | "%" | "//" | "&" | "|" | "^"
        )
    }

    /// Whether an expression may end here, so that a `-` after it has two operands.
    fn is_operand(&self) -> bool {
        self.closes()
            || matches!(self.keyword.as_str(), "END" | "NULL" | "TRUE" | "FALSE")
            || !self.is_symbol()
                && !self.opens()
                && !self.is(",")
                && (self.keyword.is_empty() || self.kind == TokenType::VAR)
    }
}

/// The statement laid out. `newline` is the line break to write.
pub(super) fn layout(
    words: &[Word<'_>],
    raw_tail: Option<&str>,
    options: &Options,
    verbatim: bool,
    newline: &str,
) -> String {
    let mut builder = Builder {
        words,
        options,
        verbatim,
        ops: Vec::with_capacity(words.len() * 3),
        frames: Vec::new(),
        query: vec![false; words.len() + 1],
        commas: vec![false; words.len()],
        join: 0,
    };
    builder.scan();
    builder.build(raw_tail);
    print(&builder.ops, options, newline)
}

impl<'a> Builder<'a> {
    fn keyword(&self, at: usize) -> &'a str {
        self.words.get(at).map_or("", |word| &word.keyword)
    }

    fn scan(&mut self) {
        let mut open = Vec::new();
        for (at, word) in self.words.iter().enumerate() {
            if word.opens() {
                open.push(at);
            } else if word.closes() {
                open.pop();
            } else if word.is(",")
                && let Some(&bracket) = open.last()
            {
                self.commas[bracket] = true;
            }
        }
        for (at, word) in self.words.iter().enumerate().rev() {
            self.query[at] =
                QUERY.contains(&word.keyword.as_str()) || word.is("(") && self.query[at + 1];
        }
    }

    fn build(&mut self, raw_tail: Option<&'a str>) {
        let mode = match self.keyword(0) {
            "CREATE" => Mode::Create,
            "MERGE" => Mode::Merge,
            "INSERT" | "UPDATE" | "DELETE" => Mode::Query,
            _ if self.query[0] => Mode::Query,
            _ => Mode::Other,
        };
        self.push_frame("", mode, 0, false, false);
        self.ops.push(Op::Open);
        for at in 0..self.words.len() {
            self.word(at);
        }
        if let Some(tail) = raw_tail {
            self.ops.push(Op::Raw(tail));
        }
        while !self.frames.is_empty() {
            self.close_clause();
            if let Some(frame) = self.frames.pop()
                && frame.filled
            {
                self.ops.push(Op::Close);
            }
            self.ops.push(Op::Close);
        }
    }

    fn push_frame(
        &mut self,
        open: &'static str,
        mode: Mode,
        first: usize,
        has_comma: bool,
        fill: bool,
    ) {
        self.frames.push(Frame {
            open,
            mode,
            first,
            has_comma,
            clause: None,
            between: 0,
            fill,
            filled: false,
        });
    }

    fn close_clause(&mut self) {
        let Some(clause) = self.frames.last_mut().and_then(|frame| frame.clause.take()) else {
            return;
        };
        let keep_break = self.options.style == Style::Sqlfmt
            && matches!(
                clause.style,
                ClauseStyle::List | ClauseStyle::Condition | ClauseStyle::Continued
            );
        if let Some(indent) = clause.indent {
            if clause.breaks > 0 || keep_break {
                self.ops.push(Op::Dedent);
            } else {
                self.ops[indent] = Op::Nothing;
                if let Some(line) = clause.line {
                    self.ops[line] = Op::Space;
                }
            }
        }
        if clause.has_open {
            self.ops.push(Op::Close);
        }
    }

    fn word(&mut self, at: usize) {
        let words = self.words;
        let word = &words[at];
        if self.closes_frame(at) {
            self.close(at);
            return;
        }
        let Some(frame) = self.frames.last() else {
            return;
        };
        if word.keyword == "END" && frame.mode == Mode::Case {
            self.close_clause();
            self.comments(at, false, &[]);
            if word.raw {
                self.ops.extend([Op::Dedent, Op::Close]);
            } else {
                let text = Op::Text(&word.text);
                self.ops.extend([Op::Dedent, Op::Line, text, Op::Close]);
            }
            self.frames.pop();
            return;
        }
        if word.is(";") && self.frames.len() == 1 {
            self.close_clause();
            self.comments(at, false, &[]);
            if !word.raw {
                self.ops.push(Op::Text(&word.text));
            }
            return;
        }
        match self.clause_start(at) {
            Some(style) => self.start_clause(at, style),
            None => self.item(at),
        }
        let word_opens = word.opens() || self.opens_type(at);
        if word.keyword == "CASE" {
            self.push_frame("", Mode::Case, at + 1, false, false);
            if word.raw {
                self.ops.extend([Op::Open, Op::Indent]);
            } else if let Some(last) = self.ops.pop() {
                self.ops.extend([Op::Open, last, Op::Indent]);
            }
        } else if word_opens {
            let open = match &*word.text {
                "(" => "(",
                "[" => "[",
                "{" => "{",
                _ => "<",
            };
            let is_query = open == "(" && self.query[at + 1];
            let mode = if is_query
                || open == "("
                    && (WINDOW.contains(&self.keyword(at + 1))
                        || at > 0 && self.keyword(at - 1) == "OVER")
            {
                Mode::Query
            } else {
                Mode::Items
            };
            let parent_create = self
                .frames
                .last()
                .is_some_and(|frame| frame.mode == Mode::Create);
            let fill = self.options.style == Style::Sqlfmt
                && open == "("
                && !is_query
                && (mode == Mode::Query || !parent_create);
            self.push_frame(open, mode, at + 1, self.commas[at], fill);
            if word.raw {
                self.ops.push(Op::Open);
            } else if let Some(last) = self.ops.pop() {
                self.ops.extend([Op::Open, last]);
            }
        }
    }

    /// Whether the `<` here opens the parameters of a type.
    fn opens_type(&self, at: usize) -> bool {
        at > 0 && self.words[at].is("<") && TYPES.contains(&self.keyword(at - 1))
    }

    fn closes_frame(&self, at: usize) -> bool {
        let open = match &*self.words[at].text {
            ")" => "(",
            "]" => "[",
            "}" => "{",
            ">" => return self.frames.last().is_some_and(|frame| frame.open == "<"),
            _ => return false,
        };
        self.frames.iter().rev().any(|frame| frame.open == open)
    }

    fn close(&mut self, at: usize) {
        let words = self.words;
        let word = &words[at];
        let open = match &*word.text {
            ")" => "(",
            "]" => "[",
            "}" => "{",
            _ => "<",
        };
        self.close_clause();
        while self.frames.last().is_some_and(|frame| frame.open != open) {
            if let Some(frame) = self.frames.pop()
                && frame.filled
            {
                self.ops.push(Op::Close);
            }
            self.ops.push(Op::Close);
            self.close_clause();
        }
        let (empty, filled) = self
            .frames
            .last()
            .map_or((true, false), |frame| (frame.first == at, frame.filled));
        if filled {
            self.ops.push(Op::Close);
        }
        if !empty {
            self.comments(at, false, &[]);
            if word.raw {
                self.ops.push(Op::Dedent);
            } else {
                self.ops.extend([Op::Dedent, Op::Break]);
            }
        } else if !word.comments.is_empty() {
            if word.raw {
                self.comments(at, true, &[]);
            } else {
                self.comments(at, true, &[Op::Indent, Op::Break]);
                self.ops.extend([Op::Dedent, Op::Break]);
            }
        }
        if !word.raw {
            self.ops.push(Op::Text(&word.text));
        }
        self.ops.push(Op::Close);
        self.frames.pop();
    }

    /// The kind of clause that starts at this word, if one does.
    fn clause_start(&mut self, at: usize) -> Option<ClauseStyle> {
        let keyword = self.keyword(at);
        let previous = if at > 0 { self.keyword(at - 1) } else { "" };
        let next = self.keyword(at + 1);
        let frame = self.frames.last_mut()?;
        let first = frame.first == at;
        let current = frame.clause.as_ref().map(|clause| clause.style);
        let plain_start = (first && !matches!(frame.mode, Mode::Items | Mode::Case))
            .then_some(ClauseStyle::Start);
        let query = match frame.mode {
            Mode::Items => return None,
            Mode::Case => {
                return match keyword {
                    "WHEN" => Some(ClauseStyle::When),
                    "ELSE" => Some(ClauseStyle::Plain),
                    _ => None,
                };
            }
            Mode::Query => true,
            Mode::Create | Mode::Merge | Mode::Other => {
                if keyword == "SELECT" || previous == "AS" && QUERY.contains(&keyword) {
                    frame.mode = Mode::Query;
                    true
                } else {
                    false
                }
            }
        };
        if !query {
            return match (frame.mode, keyword) {
                (Mode::Merge, "USING") => Some(ClauseStyle::Join),
                (Mode::Merge, "ON") if current == Some(ClauseStyle::Join) => Some(ClauseStyle::On),
                (Mode::Merge, "WHEN") => Some(ClauseStyle::Plain),
                (Mode::Merge, "SET") => Some(ClauseStyle::Continued),
                (Mode::Create, _) if CREATE.contains(&keyword) => Some(ClauseStyle::Plain),
                _ => plain_start,
            };
        }
        let found = match keyword {
            "SELECT" => Some(ClauseStyle::List),
            "WITH" => {
                let named = self.keyword(at + 2) == "AS"
                    || self.words.get(at + 2).is_some_and(|word| word.is("("));
                (next == "RECURSIVE" || named).then_some(ClauseStyle::List)
            }
            "FROM" => (!matches!(previous, "DISTINCT" | "DELETE")).then_some(ClauseStyle::List),
            "VALUES" => (first || current == Some(ClauseStyle::Start)).then_some(ClauseStyle::List),
            "SET" => (self.keyword(0) == "UPDATE").then_some(ClauseStyle::List),
            "WHERE" | "HAVING" | "QUALIFY" | "PREWHERE" => Some(ClauseStyle::Condition),
            "GROUP BY" | "ORDER BY" | "PARTITION BY" | "CLUSTER BY" | "DISTRIBUTE BY"
            | "SORT BY" | "RETURNING" | "WINDOW" => Some(ClauseStyle::List),
            "ROWS" | "RANGE" => (frame.open == "(" && current == Some(ClauseStyle::List))
                .then_some(ClauseStyle::Plain),
            "LIMIT" | "FETCH" => Some(ClauseStyle::Plain),
            // `LIMIT 1 OFFSET 2` and `WITH OFFSET`
            "OFFSET" => (previous != "WITH" && current != Some(ClauseStyle::Plain))
                .then_some(ClauseStyle::Plain),
            "UNION" | "EXCEPT" | "INTERSECT" | "MINUS" => {
                // Not `* EXCEPT (a)`
                let follows = QUERY.contains(&next)
                    || matches!(next, "ALL" | "DISTINCT" | "BY")
                    || self.query[at + 1];
                follows.then_some(ClauseStyle::Plain)
            }
            "LATERAL" => (next == "VIEW").then_some(ClauseStyle::Join),
            "ON" if next == "CONFLICT" => Some(ClauseStyle::Plain),
            "ON" => matches!(current, Some(ClauseStyle::Join | ClauseStyle::On))
                .then_some(ClauseStyle::On),
            "JOIN" | "STRAIGHT_JOIN" => (self.join != at).then_some(ClauseStyle::Join),
            _ if JOINS.contains(&keyword) && at > self.join => {
                let end = (at + 1..self.words.len().min(at + 6))
                    .find(|&end| !JOINS.contains(&self.keyword(end)));
                let end = end.filter(|&end| matches!(self.keyword(end), "JOIN" | "APPLY"));
                end.map(|end| {
                    self.join = end;
                    ClauseStyle::Join
                })
            }
            _ => None,
        };
        found.or(plain_start)
    }

    fn open_fill(&mut self, at: usize) {
        if let Some(frame) = self.frames.last_mut()
            && frame.fill
            && !frame.filled
            && frame.first == at
        {
            self.ops.push(Op::Open);
            frame.filled = true;
        }
    }

    fn start_clause(&mut self, at: usize, style: ClauseStyle) {
        let words = self.words;
        let word = &words[at];
        let sqlfmt = self.options.style == Style::Sqlfmt;
        let (first, bracket, in_case, after_with) =
            self.frames
                .last()
                .map_or((true, false, false, false), |frame| {
                    (
                        frame.first == at,
                        !frame.open.is_empty(),
                        frame.mode == Mode::Case,
                        frame.clause.as_ref().is_some_and(|clause| clause.is_with),
                    )
                });
        self.close_clause();
        let is_set_op = matches!(
            word.keyword.as_str(),
            "UNION" | "EXCEPT" | "INTERSECT" | "MINUS"
        );
        let has_open = !(sqlfmt && in_case) && !(word.raw && style == ClauseStyle::On);
        let mut clause = Clause {
            style,
            indent: None,
            line: None,
            breaks: 0,
            is_with: word.keyword == "WITH",
            has_open,
        };
        let before: &[Op<'_>] = if word.raw {
            if first && bracket { &[Op::Indent] } else { &[] }
        } else {
            match style {
                ClauseStyle::On => {
                    clause.breaks = 1;
                    &[Op::Open, Op::Indent, Op::Line]
                }
                ClauseStyle::Continued => &[Op::Space],
                _ if first && bracket => &[Op::Indent, Op::Break],
                _ if at == 0 => &[],
                _ if sqlfmt && (is_set_op || after_with) => &[Op::Newline],
                _ => &[Op::Line],
            }
        };
        self.comments(at, first && bracket, before);
        self.open_fill(at);
        if style == ClauseStyle::On && !word.raw {
            // Any will do: with a break the indentation stays
            clause.indent = Some(0);
        } else if has_open {
            self.ops.push(Op::Open);
        }
        if !word.raw {
            self.ops.push(Op::Text(&word.text));
        }
        if let Some(frame) = self.frames.last_mut() {
            frame.between = 0;
            frame.clause = Some(clause);
        }
    }

    /// `DISTINCT` and the like, which stay on the line of their `SELECT`.
    fn is_head(&self, at: usize) -> bool {
        let previous = |back: usize| at.checked_sub(back).map_or("", |at| self.keyword(at));
        let word = &self.words[at];
        matches!(word.keyword.as_str(), "DISTINCT" | "ALL")
            || word.kind == TokenType::HINT
            || word.keyword == "ON" && previous(1) == "DISTINCT"
            || word.is("(") && previous(1) == "ON" && previous(2) == "DISTINCT"
    }

    /// A word within a clause or a bracket.
    fn item(&mut self, at: usize) {
        let words = self.words;
        let word = &words[at];
        let sqlfmt = self.options.style == Style::Sqlfmt;
        let head = self.is_head(at);
        let space = self.space(at);
        let Some(frame) = self.frames.last_mut() else {
            return;
        };
        let after_comma = at > frame.first && words[at - 1].is(",");
        let leading = self.options.comma == Comma::Leading;
        let style = frame.clause.as_ref().map(|clause| clause.style);
        let after_with = frame.clause.as_ref().is_some_and(|clause| clause.is_with);
        let mut starts_body = false;
        let mut separates = false;
        let bracket_first = at == frame.first && !frame.open.is_empty();
        let mut before: &[Op<'_>] = if space { &[Op::Space] } else { &[] };
        if bracket_first {
            starts_body = true;
            before = &[Op::Indent, Op::Break];
        } else if let Some(clause) = &frame.clause
            && matches!(
                clause.style,
                ClauseStyle::List | ClauseStyle::Condition | ClauseStyle::Continued
            )
            && clause.indent.is_none()
            && !head
        {
            starts_body = true;
            before = &[Op::Indent, Op::Line];
        } else if sqlfmt
            && after_with
            && word.is("(")
            && at > 0
            && words[at - 1].is(")")
            && self.query[at + 1]
        {
            separates = true;
            before = &[Op::Newline];
        } else if word.is(",") {
            frame.between = 0;
            separates = leading;
            before = if leading { &[Op::Break] } else { &[] };
        } else if after_comma {
            separates = !leading;
            before = if leading { &[Op::Space] } else { &[Op::Line] };
        } else {
            match word.keyword.as_str() {
                "BETWEEN" => frame.between += 1,
                "AND" if frame.between > 0 => frame.between -= 1,
                "AND" | "OR" => {
                    separates = match style {
                        // Not `CREATE OR REPLACE`
                        Some(ClauseStyle::Start) => !frame.open.is_empty(),
                        Some(style) => {
                            matches!(
                                style,
                                ClauseStyle::Condition | ClauseStyle::On | ClauseStyle::When
                            )
                        }
                        None => frame.mode == Mode::Items && !frame.has_comma,
                    };
                }
                "THEN" => separates = style == Some(ClauseStyle::When),
                _ => {}
            }
            if separates {
                before = &[Op::Line];
            }
            // Postgres joins two strings only if they are on different lines
            if word.kind == TokenType::STRING
                && word.newline
                && at > 0
                && words[at - 1].text.ends_with('\'')
            {
                separates = true;
                before = &[Op::Newline];
            }
        }
        let forced = word
            .comments
            .iter()
            .any(|comment| comment.own || comment.ends)
            || word.raw
            || word.raw_before.is_some();
        if let Some(clause) = &mut frame.clause {
            clause.breaks += usize::from(separates || forced);
        }
        let push_indent = !word.raw
            && !starts_body
            && !head
            && !(sqlfmt && style == Some(ClauseStyle::When))
            && frame
                .clause
                .as_ref()
                .is_some_and(|clause| clause.indent.is_none());
        if push_indent && let Some(clause) = &mut frame.clause {
            clause.indent = Some(self.ops.len());
            self.ops.push(Op::Indent);
        }
        let before: &[Op<'_>] = if word.raw {
            if bracket_first { &[Op::Indent] } else { &[] }
        } else {
            before
        };
        let start = self.comments(at, starts_body || after_comma, before);
        if starts_body
            && !word.raw
            && let Some(clause) = self.frames.last_mut().and_then(|f| f.clause.as_mut())
        {
            (clause.indent, clause.line) = (Some(start), Some(start + 1));
        }
        self.open_fill(at);
        if !word.raw {
            self.ops.push(Op::Text(&word.text));
        }
    }

    /// Writes the comments before a word around the ops `before` it: those that end the line of the
    /// word before go first. Returns where `before` starts.
    fn comments(&mut self, at: usize, to_next: bool, before: &[Op<'a>]) -> usize {
        let words = self.words;
        let word = &words[at];
        let comments = &word.comments;
        let trailing = |comment: &&Comment<'_>| !comment.own && (comment.ends || !to_next);
        let count = comments.iter().take_while(trailing).count();
        self.ops
            .extend(comments[..count].iter().copied().map(Op::Comment));
        if let Some(raw) = word.raw_before {
            self.ops.push(Op::Raw(raw));
        }
        let start = self.ops.len();
        self.ops.extend(before);
        self.ops
            .extend(comments[count..].iter().copied().map(Op::Comment));
        let inline = before.is_empty() || count < comments.len();
        if !word.raw && inline && !comments.is_empty() && !matches!(&*word.text, "," | ";") {
            self.ops.push(Op::Space);
        }
        start
    }

    /// Whether a space goes before this word when both are on one line.
    fn space(&self, at: usize) -> bool {
        let words = self.words;
        let word = &words[at];
        let Some(before) = at.checked_sub(1).map(|at| &words[at]) else {
            return false;
        };
        if self.verbatim {
            return word.gap;
        }
        let frame = self.frames.last();
        let in_type = frame.is_some_and(|frame| frame.open == "<");
        if word.is(",") || word.is(";") || self.opens_type(at) {
            return false;
        }
        if before.is(",") {
            return true;
        }
        if before.is(".") || word.is(".") {
            return word.gap;
        }
        // `ARRAY<INT>(1)`
        if before.is(">") && word.opens() {
            return word.gap;
        }
        if word.is_comparison() {
            return word.gap || !before.is_symbol();
        }
        if word.is_arithmetic() {
            // `a = -1` and `a * -1`
            let sign = matches!(&*before.text, "*" | "/" | "%") && self.has_two_operands(at - 1);
            if before.is_comparison() || sign {
                return true;
            }
            if before.is_operand() {
                return word.gap || self.has_two_operands(at);
            }
            return word.gap || word.is("*") && !before.keyword.is_empty();
        }
        if before.is_comparison() {
            return word.gap || !word.is_symbol();
        }
        if before.is_arithmetic() {
            return word.gap || !word.is_symbol() && self.has_two_operands(at - 1);
        }
        if before.is(":") {
            return word.gap || in_type || frame.is_some_and(|frame| frame.open == "{");
        }
        if word.is("(") {
            return word.gap || APART.contains(&before.keyword.as_str());
        }
        if before.closes() && !word.is_symbol() && !word.opens() {
            return true;
        }
        word.gap
    }

    /// Whether the operator here stands between two operands. `a -1` stays as it is: `a` may be a
    /// keyword which is not known here.
    fn has_two_operands(&self, at: usize) -> bool {
        let operand = at > 0 && self.words[at - 1].is_operand();
        let spaced_after = self.words.get(at + 1).is_some_and(|word| word.gap);
        operand && (spaced_after || !self.words[at].gap)
    }
}
