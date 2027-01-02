//! Notebooks as consumers: the tables which the SQL and the `spark` calls of an `.ipynb` file name.
//! A notebook is untrusted data: only the source of its code cells is read, and nothing is run.
//!
//! A notebook counts as read completely only if every place in its Python code which may read a
//! table was either read or proved harmless. The places are found in the raw text, so a mistake of
//! the tokenizer below gives a gap too many, never a missing table.

use std::collections::{HashMap, HashSet};
use std::io::{BufReader, Read};
use std::path::Path;
use std::rc::Rc;

use ferrosql::ast::Kind;
use ferrosql::dialects::Dialect;
use ferrosql::parser::ParserOptions;
use serde::de::{Deserializer, Error, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};

use crate::analyze::{self, RawRead};
use crate::mcp::truncate_utf8;
use crate::trace::{MAX_EXPR_BYTES, MAX_FILE_BYTES};

/// Of a notebook file, outputs included.
const MAX_NOTEBOOK_BYTES: u64 = 50 << 20;
const MAX_CELLS: usize = 100_000;
const MAX_GAPS: usize = 32;
const MAX_READS: usize = 10_000;

/// A place in a notebook: what it reads, or why that is not known.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NotebookPlace {
    pub file: String,
    /// The number of the cell, from 1; none if the notebook is not read at all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cell: Option<usize>,
    /// The SQL or the call; of a gap, empty.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub expression: String,
    /// Of a gap, why something may be read which is not seen.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

#[derive(Default)]
pub(crate) struct Notebook {
    pub reads: Vec<(RawRead, NotebookPlace)>,
    pub gaps: Vec<NotebookPlace>,
}

impl Notebook {
    /// What is left of a notebook whose reading failed.
    pub(crate) fn crashed(file: &str) -> Self {
        Notebook {
            reads: Vec::new(),
            gaps: vec![NotebookPlace {
                file: file.to_owned(),
                cell: None,
                expression: String::new(),
                reason: "the notebook is not read: reading it failed".to_owned(),
            }],
        }
    }
}

pub(crate) fn read(file: &str, path: &Path, dialect: &Dialect) -> Notebook {
    let mut scan = Scan {
        file,
        dialect,
        cell: None,
        found: Notebook::default(),
        read: HashSet::new(),
        parsed: HashMap::new(),
        used: HashSet::new(),
    };
    let notebook = match load(path) {
        Ok(notebook) => notebook,
        Err(why) => {
            scan.gap(format!("the notebook is not read: {why}"));
            return scan.found;
        }
    };
    let language = notebook.metadata.and_then(Metadata::language);
    let language = language.as_deref().unwrap_or("python").to_ascii_lowercase();
    let mut python = Vec::new();
    for cell in notebook.cells.iter().flat_map(|cells| &cells.0) {
        scan.cell = Some(cell.number);
        let language = cell.language.as_deref().unwrap_or(&language);
        match split_magic(language, &cell.source) {
            Code::Sql(sql) => scan.sql(sql, sql),
            Code::Python(code) => python.push(Python::new(cell.number, code)),
            Code::Other(language, code) => {
                let lower = code.to_ascii_lowercase();
                if ["spark", "sql", "select"].iter().any(|w| lower.contains(w)) {
                    scan.gap(format!("a {language} cell is not read"));
                }
            }
            Code::Nothing => {}
        }
    }
    scan.python(&mut python);
    scan.found
}

#[derive(Deserialize)]
struct File {
    cells: Option<Cells>,
    metadata: Option<Metadata>,
}

#[derive(Deserialize)]
struct Metadata {
    #[serde(rename = "application/vnd.databricks.v1+notebook")]
    databricks: Option<Language>,
    language_info: Option<Named>,
    kernelspec: Option<Language>,
    vscode: Option<VsCode>,
}

impl Metadata {
    fn language(self) -> Option<String> {
        let databricks = self.databricks.and_then(|l| l.language);
        let info = self.language_info.and_then(|l| l.name);
        databricks
            .or(info)
            .or_else(|| self.kernelspec.and_then(|l| l.language))
    }
}

#[derive(Deserialize)]
struct Language {
    language: Option<String>,
}

#[derive(Deserialize)]
struct Named {
    name: Option<String>,
}

#[derive(Deserialize)]
struct VsCode {
    #[serde(rename = "languageId")]
    language: Option<String>,
}

#[derive(Deserialize)]
struct RawCell {
    cell_type: Option<String>,
    source: Option<Source>,
    metadata: Option<Metadata>,
}

struct Cell {
    number: usize,
    /// Its own language, if it names one.
    language: Option<String>,
    source: String,
}

/// The code cells. Everything else, outputs first, is dropped while the file is read.
struct Cells(Vec<Cell>);

impl<'de> Deserialize<'de> for Cells {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct All;
        impl<'de> Visitor<'de> for All {
            type Value = Cells;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("cells")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Cells, A::Error> {
                let mut found = Vec::new();
                let (mut number, mut code) = (0, 0);
                while let Some(cell) = seq.next_element::<RawCell>()? {
                    number += 1;
                    if number > MAX_CELLS {
                        return Err(A::Error::custom("too many cells"));
                    }
                    if cell.cell_type.as_deref() != Some("code") {
                        continue;
                    }
                    let Some(Source(source)) = cell.source else {
                        return Err(A::Error::custom(format!("cell {number} has no source")));
                    };
                    code += source.len() as u64;
                    if code > MAX_FILE_BYTES {
                        return Err(A::Error::custom("its code is over 1 MiB"));
                    }
                    let language = cell.metadata.and_then(|m| m.vscode?.language);
                    found.push(Cell {
                        number,
                        language: language.map(|l| l.to_ascii_lowercase()),
                        source,
                    });
                }
                Ok(Cells(found))
            }
        }
        deserializer.deserialize_seq(All)
    }
}

/// The source of a cell: a text, or its lines.
struct Source(String);

impl<'de> Deserialize<'de> for Source {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Text;
        impl<'de> Visitor<'de> for Text {
            type Value = Source;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a text or its lines")
            }
            fn visit_str<E: Error>(self, text: &str) -> Result<Source, E> {
                Ok(Source(text.to_owned()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Source, A::Error> {
                let mut text = String::new();
                while let Some(line) = seq.next_element::<String>()? {
                    // over the limit a code cell is refused; a markdown cell may be longer
                    if text.len() as u64 <= MAX_FILE_BYTES {
                        text.push_str(&line);
                    }
                }
                Ok(Source(text))
            }
        }
        deserializer.deserialize_any(Text)
    }
}

fn load(path: &Path) -> Result<File, String> {
    // opening a FIFO blocks until somebody writes to it
    let meta = std::fs::metadata(path).map_err(|e| format!("failed to stat: {e}"))?;
    if !meta.is_file() {
        return Err("not a regular file".to_owned());
    }
    if meta.len() > MAX_NOTEBOOK_BYTES {
        return Err(format!("file exceeds {MAX_NOTEBOOK_BYTES} byte limit"));
    }
    let file = std::fs::File::open(path).map_err(|e| format!("failed to open: {e}"))?;
    let reader = BufReader::new(file.take(MAX_NOTEBOOK_BYTES));
    let notebook: File = serde_json::from_reader(reader).map_err(|e| e.to_string())?;
    match notebook.cells {
        Some(_) => Ok(notebook),
        None => Err("it has no cells".to_owned()),
    }
}

enum Code<'a> {
    Sql(&'a str),
    Python(&'a str),
    Other(String, &'a str),
    Nothing,
}

/// What the magic on the first line of a cell makes of it.
fn split_magic<'a>(language: &str, source: &'a str) -> Code<'a> {
    let source = source.trim_start();
    let (first, rest) = source.split_once('\n').unwrap_or((source, ""));
    let word = first.split_whitespace().next().unwrap_or_default();
    let cell_magic = word.starts_with("%%");
    match word.trim_start_matches('%').to_ascii_lowercase().as_str() {
        _ if !word.starts_with('%') => match language {
            "python" | "python3" | "pyspark" | "ipython" => Code::Python(source),
            "sql" | "sparksql" | "spark-sql" => Code::Sql(source),
            "markdown" | "raw" => Code::Nothing,
            other => Code::Other(other.to_owned(), source),
        },
        // Databricks reads the whole cell as SQL, also what follows `%sql` on its line
        "sql" | "sparksql" | "bigquery" => Code::Sql(match cell_magic {
            true => rest,
            false => &source[word.len()..],
        }),
        "python" | "pyspark" => Code::Python(rest),
        "md" | "markdown" | "html" | "latex" => Code::Nothing,
        other @ ("scala" | "r" | "sh" | "bash" | "writefile") => {
            Code::Other(other.to_owned(), rest)
        }
        "time" | "timeit" | "capture" | "prun" => Code::Python(source),
        other if cell_magic => Code::Other(other.to_owned(), rest),
        // a line magic, which the tokenizer reads past
        _ => Code::Python(source),
    }
}

#[derive(Debug, PartialEq)]
enum Token {
    Name(String),
    /// A string literal, and whether it is built at run time.
    Text(String, bool),
    Punct(&'static str),
    /// The rest of a `%sql` line.
    SqlLine(String),
    /// The end of a statement: a line break outside brackets, or `;`.
    End,
}

const PUNCT: [&str; 24] = [
    "**=", "//=", ">>=", "<<=", "==", "!=", "<=", ">=", ":=", "+=", "-=", "*=", "/=", "%=", "|=",
    "&=", "^=", "@=", "->", "(", ")", "[", "]", "=",
];

/// A Python cell, its tokens, and which of its bytes are read or harmless.
struct Python<'a> {
    cell: usize,
    code: &'a str,
    /// A token and where it starts.
    tokens: Vec<(Token, usize)>,
    /// Byte end offset corresponding to each entry in `tokens`.
    token_ends: Vec<usize>,
    /// For each `(` token, the one which closes it.
    closes: HashMap<usize, usize>,
    lines: Vec<usize>,
    harmless: Vec<bool>,
    /// Comments and strings on one line: nothing in them is assigned.
    inert: Vec<bool>,
    /// A magic runs another notebook, which may assign anything.
    runs: bool,
}

/// The names, strings and punctuation of Python source. It does not have to accept only Python.
impl<'a> Python<'a> {
    fn new(cell: usize, code: &'a str) -> Self {
        let mut python = Python {
            cell,
            code,
            tokens: Vec::new(),
            token_ends: Vec::new(),
            closes: HashMap::new(),
            lines: std::iter::once(0)
                .chain(code.match_indices('\n').map(|(i, _)| i + 1))
                .collect(),
            harmless: vec![false; code.len()],
            inert: vec![false; code.len()],
            runs: false,
        };
        python.tokenize();
        python
    }

    fn push_token(&mut self, token: Token, start: usize, end: usize) {
        self.tokens.push((token, start));
        self.token_ends.push(end);
    }

    fn tokenize(&mut self) {
        let code = self.code;
        let mut open: Vec<usize> = Vec::new();
        let mut depth = 0_usize;
        let mut at = 0;
        while let Some(c) = code[at..].chars().next() {
            let rest = &code[at..];
            let start = self
                .tokens
                .last()
                .is_none_or(|(t, _)| matches!(t, Token::End | Token::Punct("=")));
            if c == '\n' {
                if depth == 0 {
                    self.push_token(Token::End, at, at + 1);
                }
                at += 1;
            } else if rest.starts_with("\\\n") {
                at += 2;
            } else if rest.starts_with("\\\r\n") {
                at += 3;
            } else if c.is_whitespace() || c == '\\' {
                at += c.len_utf8();
            } else if c == '#' {
                let end = at + rest.find('\n').unwrap_or(rest.len());
                self.harmless[at..end].fill(true);
                self.inert[at..end].fill(true);
                at = end;
            } else if depth == 0 && start && (c == '%' || c == '!') {
                at = self.magic(at);
            } else if c == '"' || c == '\'' {
                at = self.string(at);
            } else if c.is_alphanumeric() || c == '_' {
                let end = rest
                    .find(|c: char| !c.is_alphanumeric() && c != '_')
                    .unwrap_or(rest.len());
                self.push_token(Token::Name(rest[..end].to_owned()), at, at + end);
                at += end;
            } else if c == ';' {
                self.push_token(Token::End, at, at + 1);
                at += 1;
            } else {
                let punct = PUNCT.iter().find(|p| rest.starts_with(**p)).copied();
                let punct = punct.unwrap_or(match c {
                    '{' => "{",
                    '}' => "}",
                    '.' => ".",
                    ',' => ",",
                    ':' => ":",
                    _ => "?",
                });
                match punct {
                    "(" | "[" | "{" => {
                        depth += 1;
                        open.push(self.tokens.len());
                    }
                    ")" | "]" | "}" => {
                        depth = depth.saturating_sub(1);
                        if let Some(from) = open.pop() {
                            self.closes.insert(from, self.tokens.len());
                        }
                    }
                    _ => {}
                }
                let step = if punct == "?" {
                    c.len_utf8()
                } else {
                    punct.len()
                };
                self.push_token(Token::Punct(punct), at, at + step);
                at += step;
            }
        }
        self.push_token(Token::End, code.len(), code.len());
    }

    /// An IPython magic or shell line at `at`; where to go on.
    fn magic(&mut self, at: usize) -> usize {
        let line = self.code[at..].split('\n').next().unwrap_or_default();
        let end = at + line.len();
        let word = line.split_whitespace().next().unwrap_or_default();
        match word {
            "%sql" => {
                let sql = line[word.len()..].to_owned();
                self.push_token(Token::SqlLine(sql), at, end);
                self.harmless[at..end].fill(true);
                end
            }
            "%run" | "%pip" | "%conda" => {
                self.runs |= word == "%run";
                self.harmless[at..end].fill(true);
                end
            }
            // what a shell runs is not read, so a mention in it stays
            _ if word.starts_with('!') => end,
            // `%time x = ..`: the rest of the line is Python
            _ => at + word.len(),
        }
    }

    /// The string at `at`; where to go on.
    fn string(&mut self, at: usize) -> usize {
        let code = self.code;
        let prefix = match self.tokens.last() {
            Some((Token::Name(name), from))
                if name.len() <= 2
                    && name.chars().all(|c| "rRbBuUfF".contains(c))
                    && from + name.len() == at =>
            {
                let prefix = name.to_ascii_lowercase();
                self.tokens.pop();
                self.token_ends.pop();
                prefix
            }
            _ => String::new(),
        };
        let literal = literal(&code[at..], &prefix);
        let end = at + literal.length;
        let one_line = !code[at..end].contains('\n');
        // a string over several lines is trusted only where one starts: a docstring or a value
        let starts = self
            .tokens
            .last()
            .is_none_or(|(t, _)| matches!(t, Token::End | Token::Punct("=")));
        if literal.closed && !prefix.contains('f') {
            if one_line || starts {
                self.harmless[at..end].fill(true);
            }
            if one_line {
                self.inert[at..end].fill(true);
            }
        }
        let built = literal.fields || !literal.closed;
        self.push_token(Token::Text(literal.text, built), at, end);
        end
    }

    fn line_start(&self, at: usize) -> usize {
        self.lines[self.lines.partition_point(|&start| start <= at) - 1]
    }

    /// The line at `at`, cut.
    fn line(&self, at: usize) -> &str {
        let start = self.line_start(at);
        let (cut, _) = truncate_utf8(&self.code[start..], MAX_EXPR_BYTES);
        cut.split('\n').next().unwrap_or_default().trim()
    }

    fn token(&self, i: usize) -> Option<&Token> {
        self.tokens.get(i).map(|(t, _)| t)
    }

    fn is(&self, i: usize, punct: &'static str) -> bool {
        self.token(i) == Some(&Token::Punct(punct))
    }

    fn name(&self, i: usize) -> Option<&str> {
        match self.token(i) {
            Some(Token::Name(name)) => Some(name),
            _ => None,
        }
    }

    /// Token `i` is read or proved harmless.
    fn cover(&mut self, i: usize) {
        if let (Some(&(_, start)), Some(&end)) = (self.tokens.get(i), self.token_ends.get(i)) {
            let end = end.min(self.harmless.len());
            if start < end {
                self.harmless[start..end].fill(true);
            }
        }
    }

    /// Where the places of the text are which may read a table and are neither read nor harmless.
    fn unresolved(&self) -> Vec<(usize, &str)> {
        let code = self.code;
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let skip = |c: char| c.is_whitespace() || c == '\\';
        let mut found = Vec::new();
        let mut at = 0;
        while let Some(start) = code[at..].find(word).map(|i| at + i) {
            let end = code[start..]
                .find(|c| !word(c))
                .map_or(code.len(), |i| start + i);
            at = end;
            let after = code[end..].trim_start_matches(skip);
            let before = code[..start].trim_end_matches(skip);
            let called = after.starts_with('(');
            // `import dlt as d`, `from x import sql as q`
            let renamed = (after.strip_prefix("as")).is_some_and(|r| r.starts_with(skip));
            let mention = match &code[start..end] {
                "spark" | "DeltaTable" | "saveAsTable" | "insertInto" | "writeTo" | "toTable" => {
                    true
                }
                "sql" => called || renamed,
                "table" => called && before.ends_with('.'),
                "dlt" => {
                    let method = after.strip_prefix('.').map(|m| m.trim_start_matches(skip));
                    method.is_some_and(|m| m.starts_with("read"))
                        || renamed
                        || before.ends_with("from")
                }
                "exec" | "eval" => called && !before.ends_with('.'),
                _ => false,
            };
            if mention && !self.harmless[start] {
                found.push((start, &code[start..end]));
            }
        }
        found
    }
}

struct Literal {
    text: String,
    length: usize,
    /// An f-string with a field.
    fields: bool,
    closed: bool,
}

/// The string literal at the start of `code`.
fn literal(code: &str, prefix: &str) -> Literal {
    let quote = &code[..1];
    let triple = code[1..].starts_with(quote) && code[2..].starts_with(quote);
    let width = if triple { 3 } else { 1 };
    let end = &code[..width];
    let raw = prefix.contains('r');
    let format = prefix.contains('f');
    let mut text = String::new();
    let mut depth = 0_usize;
    let mut fields = false;
    let mut at = width;
    let mut closed = false;
    while let Some(c) = code[at..].chars().next() {
        if depth == 0 && code[at..].starts_with(end) {
            at += width;
            closed = true;
            break;
        }
        if c == '\n' && !triple && depth == 0 {
            break;
        }
        let next = code[at + c.len_utf8()..].chars().next();
        at += c.len_utf8();
        match c {
            // a string in a field may hold quotes and braces
            '"' | '\'' if depth > 0 => at += literal(&code[at - 1..], "").length - 1,
            '\\' => {
                let Some(next) = next else { break };
                at += next.len_utf8();
                match next {
                    _ if raw => text.extend(['\\', next]),
                    'n' => text.push('\n'),
                    't' => text.push('\t'),
                    '\n' => {}
                    '\\' | '\'' | '"' => text.push(next),
                    _ => text.extend(['\\', next]),
                }
            }
            '{' | '}' if format && depth == 0 && next == Some(c) => {
                at += 1;
                text.push(c);
            }
            '{' if format => {
                depth += 1;
                fields = true;
            }
            '}' if format => depth = depth.saturating_sub(1),
            _ => text.push(c),
        }
    }
    Literal {
        text,
        length: at,
        fields,
        closed,
    }
}

/// What one SQL text reads, and why that may not be all.
#[derive(Default)]
struct Parsed {
    reads: Vec<RawRead>,
    gaps: Vec<String>,
}

fn parse(sql: &str, dialect: &Dialect) -> Parsed {
    let mut found = Parsed::default();
    if sql.trim().is_empty() {
        return found;
    }
    let (ast, statements) = match dialect.parse(sql, ParserOptions::default()) {
        Ok(parsed) => analyze::with_selects(parsed, dialect),
        Err(e) => {
            let first = crate::meta::strip_ansi(&e.to_string());
            let first = first.lines().next().unwrap_or_default();
            found
                .gaps
                .push(format!("SQL which is not parsed: {}", cut(first)));
            return found;
        }
    };
    if sql.contains("${") {
        found
            .gaps
            .push("the SQL takes text from a variable".to_owned());
    }
    let has_dynamic_part = |node| {
        ["this", "db", "catalog"].iter().any(|part| {
            ast.child(node, part)
                .is_some_and(|c| ast.is_any(c, &[Kind::Placeholder, Kind::Parameter]))
        })
    };
    let mut dynamic_table = false;
    let mut named = false;
    let mut opaque = false;
    let mut reads = Vec::new();
    for &statement in statements.iter().flatten() {
        named |= analyze::reads_by_string(&ast, statement);
        if ast.is(statement, Kind::Command) {
            let words = [
                ast.text(statement, "this"),
                ast.text(statement, "expression"),
            ];
            opaque |= words
                .iter()
                .flat_map(|w| w.split_whitespace())
                .any(|w| w.eq_ignore_ascii_case("from") || w.eq_ignore_ascii_case("join"));
        }
        let mut created = ast
            .is(statement, Kind::Create)
            .then(|| ast.child(statement, "this"))
            .flatten();
        if let Some(schema) = created.filter(|&c| ast.is(c, Kind::Schema)) {
            created = ast.child(schema, "this");
        }
        for node in ast.walk(statement, true) {
            if Some(node) == created || !ast.is(node, Kind::Table) {
                continue;
            }
            if has_dynamic_part(node) {
                dynamic_table = true;
                continue;
            }
            if !ast.name(node).is_empty() {
                let read = analyze::raw_read(&ast, node);
                if !read.cte {
                    reads.push(read);
                }
            }
        }
    }
    if named {
        found
            .gaps
            .push("SQL reads a table which a string names".to_owned());
    }
    if dynamic_table {
        found
            .gaps
            .push("SQL reads a table from a placeholder".to_owned());
    }
    if opaque {
        found.gaps.push("a statement is not understood".to_owned());
    }
    found.reads = reads;
    found
}

/// Catalog, schema, table and cell.
type Listed = (Option<String>, Option<String>, String, Option<usize>);

struct Scan<'a> {
    file: &'a str,
    dialect: &'a Dialect,
    cell: Option<usize>,
    found: Notebook,
    /// The names and cells already listed.
    read: HashSet<Listed>,
    /// What the text of a variable reads, parsed once, and the cells which have it.
    parsed: HashMap<String, Rc<Parsed>>,
    used: HashSet<(Option<usize>, String)>,
}

impl Scan<'_> {
    fn place(&self, expression: &str, reason: String) -> NotebookPlace {
        NotebookPlace {
            file: self.file.to_owned(),
            cell: self.cell,
            expression: cut(expression),
            reason,
        }
    }

    /// A few places say enough, and a notebook can have as many as it has lines.
    fn gap(&mut self, reason: String) {
        if self.found.gaps.len() < MAX_GAPS {
            let gap = self.place("", reason);
            if !self.found.gaps.contains(&gap) {
                self.found.gaps.push(gap);
            }
        }
    }

    /// The tables SQL names are read by the notebook.
    fn sql(&mut self, sql: &str, expression: &str) {
        let parsed = parse(sql, self.dialect);
        self.record(&parsed, expression);
    }

    fn record(&mut self, parsed: &Parsed, expression: &str) {
        for reason in &parsed.gaps {
            self.gap(reason.clone());
        }
        for read in &parsed.reads {
            if self.found.reads.len() >= MAX_READS {
                return self.gap("more tables are read than are listed".to_owned());
            }
            let name = (read.catalog.clone(), read.db.clone(), read.table.clone());
            if self.read.insert((name.0, name.1, name.2, self.cell)) {
                let place = self.place(expression.trim(), String::new());
                self.found.reads.push((read.clone(), place));
            }
        }
    }

    /// The `spark` calls of the Python cells.
    fn python(&mut self, cells: &mut [Python]) {
        let variables = variables(cells);
        for python in cells {
            self.cell = Some(python.cell);
            for i in 0..python.tokens.len() {
                match python.token(i) {
                    Some(Token::SqlLine(sql)) => self.sql(sql, sql),
                    Some(Token::Name(name)) if name == "spark" => {
                        self.spark(python, i, &variables);
                    }
                    Some(Token::Name(name)) if name == "DeltaTable" => {
                        if python.is(i + 1, ".")
                            && python.is(i + 3, "(")
                            && python.name(i + 4) == Some("spark")
                            && python.is(i + 5, ",")
                        {
                            if python.name(i + 2) == Some("forName") {
                                python.cover(i);
                                python.cover(i + 4);
                                self.argument(python, i + 6, false, &variables);
                            } else if python.name(i + 2) == Some("isDeltaTable") {
                                // Existence check only: reads no table data or columns.
                                python.cover(i);
                                python.cover(i + 4);
                            }
                        }
                    }
                    Some(Token::Name(name)) if name == "from" || name == "import" => {
                        imports(python, i);
                    }
                    _ => {}
                }
            }
            let mut reported_lines: HashSet<usize> = HashSet::new();
            for (at, word) in python.unresolved() {
                if self.found.gaps.len() >= MAX_GAPS {
                    break;
                }
                if !reported_lines.insert(python.line_start(at)) {
                    continue;
                }
                let line = cut(python.line(at));
                self.gap(format!("`{word}` which is not followed: {line}"));
            }
        }
    }

    /// `spark.sql(..)`, `spark.table(..)` and `spark.read...table(..)`; `i` is `spark`.
    fn spark(&mut self, python: &mut Python, i: usize, variables: &Variables) {
        let starts = i == 0 || python.token(i - 1) == Some(&Token::End);
        if starts && python.is(i + 1, "=") {
            // `spark = SparkSession.builder..` makes the session
            let rest = &python.tokens[i + 2..];
            let mut value = rest.iter().take_while(|(t, _)| *t != Token::End);
            if value.any(|(t, _)| matches!(t, Token::Name(n) if n.ends_with("Session"))) {
                python.cover(i);
            }
            return;
        }
        let mut at = i + 1;
        let mut reader = false;
        while python.is(at, ".") {
            let Some(method) = python.name(at + 1) else {
                return;
            };
            at += 2;
            let sql = match method {
                "sql" if !reader => true,
                "table" => false,
                "read" | "readStream" if !reader => {
                    reader = true;
                    continue;
                }
                // these read no table
                "conf" | "createDataFrame" | "range" | "udf" | "stop" | "version"
                | "emptyDataFrame"
                    if !reader =>
                {
                    return python.cover(i);
                }
                "sparkContext"
                    if python.is(at, ".") && python.name(at + 1) == Some("setLogLevel") =>
                {
                    return python.cover(i);
                }
                // past `.format(..)` and `.option(..)`
                _ if reader => {
                    while python.is(at, "(") {
                        let Some(&close) = python.closes.get(&at) else {
                            return;
                        };
                        at = close + 1;
                    }
                    continue;
                }
                _ => return,
            };
            python.cover(i);
            python.cover(at - 1);
            if python.is(at, "(") {
                self.argument(python, at + 1, sql, variables);
            } else {
                let what = if sql { "spark.sql" } else { "spark.table" };
                self.gap(format!("{what} is passed on, so what it reads is not seen"));
            }
            return;
        }
    }

    /// The argument at `at`: SQL, or the name of a table.
    fn argument(&mut self, python: &mut Python, mut at: usize, sql: bool, variables: &Variables) {
        let ends = |python: &Python, at| python.is(at, ")") || python.is(at, ",");
        // `sqlQuery=..`
        if python.name(at).is_some() && python.is(at + 1, "=") {
            at += 2;
        }
        let first = at;
        let mut text = None;
        while let Some(Token::Text(part, formatted)) = python.token(at) {
            let (whole, built) = text.get_or_insert_with(|| (String::new(), false));
            whole.push_str(part);
            *built |= formatted;
            at += 1;
        }
        let line = python.tokens.get(first).map_or(0, |&(_, at)| at);
        let what = if sql { "spark.sql" } else { "a table name" };
        let mut variable = None;
        let text: Option<&str> = match &text {
            // PySpark 3.4+ parameterized `spark.sql("... WHERE id = {id}", id=val)`:
            // parse the static SQL literal and report gaps only for dynamic table placeholders.
            Some((text, false)) if ends(python, at) && (sql || !python.is(at, ",")) => Some(text),
            None if ends(python, at + 1) => python.name(at).and_then(|name| {
                variable = Some(name.to_owned());
                variables.get(name)?.as_deref()
            }),
            _ => None,
        };
        let Some(text) = text else {
            let line = cut(python.line(line));
            return self.gap(format!("{what} which is built at run time: {line}"));
        };
        if !sql {
            let parsed = parse(&format!("SELECT * FROM {text}"), self.dialect);
            if parsed.reads.len() != 1 {
                let line = cut(python.line(line));
                return self.gap(format!("a table name which is not understood: {line}"));
            }
            self.record(&parsed, python.line(line));
        } else if let Some(name) = variable {
            if !self.used.insert((self.cell, name.clone())) {
                return;
            }
            let dialect = self.dialect;
            let parsed = self.parsed.entry(name);
            let parsed = Rc::clone(parsed.or_insert_with(|| Rc::new(parse(text, dialect))));
            self.record(&parsed, text);
        } else {
            self.sql(text, text);
        }
        // the literals which are read
        for i in first..at {
            python.cover(i);
        }
    }
}

/// An import names no table, unless it gives a name of a reader to something else.
fn imports(python: &mut Python, i: usize) {
    if !(i == 0 || python.token(i - 1) == Some(&Token::End)) {
        return;
    }
    let rest = python.tokens[i..].iter();
    let end = i + rest.take_while(|(t, _)| *t != Token::End).count();
    let named = |at: usize| {
        python
            .name(at)
            .is_some_and(|n| matches!(n, "spark" | "sql" | "table" | "DeltaTable" | "dlt"))
    };
    // `from dlt import read` calls it `read`
    let renames = (i..end).any(|at| match python.name(at) {
        Some("as") => named(at - 1) || named(at + 1),
        Some("from") => python.name(at + 1) == Some("dlt"),
        _ => false,
    });
    if !renames {
        for at in i..end {
            python.cover(at);
        }
    }
}

fn cut(text: &str) -> String {
    truncate_utf8(text, MAX_EXPR_BYTES).0.to_owned()
}

/// A variable of the notebook, and its text if it is assigned one string literal and nothing else
/// could have assigned it.
type Variables = HashMap<String, Option<String>>;

fn variables(cells: &[Python]) -> Variables {
    let mut found = Variables::new();
    let mut anything = false;
    for python in cells {
        anything |= python.runs;
        let mut from = 0;
        for (i, (token, _)) in python.tokens.iter().enumerate() {
            match token {
                Token::End => {
                    bindings(python, from, i, &mut found);
                    from = i + 1;
                }
                Token::Name(name) => {
                    anything |= matches!(
                        name.as_str(),
                        "exec" | "eval" | "globals" | "locals" | "vars" | "setattr"
                    );
                }
                _ => {}
            }
        }
    }
    if anything {
        found.clear();
        return found;
    }
    // What the tokenizer may have missed: each `name =` of the raw text
    let mut assigned: HashMap<&str, usize> = HashMap::new();
    for python in cells {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        for (at, _) in python.code.match_indices('=') {
            if python.inert[at] || python.code[at + 1..].starts_with('=') {
                continue;
            }
            let before = &python.code[..at];
            let before = before.strip_suffix(':').unwrap_or(before);
            if before.ends_with(['=', '!', '<', '>']) {
                continue;
            }
            let before = before.trim_end();
            let start = before.trim_end_matches(word).len();
            *assigned.entry(&before[start..]).or_default() += 1;
        }
    }
    for (name, value) in &mut found {
        if assigned.get(name.as_str()).is_some_and(|&n| n > 1) {
            *value = None;
        }
    }
    found
}

/// Adds what the statement in `from..to` does to the names in it: the one plain `name = "text"`
/// gives a text, and every other use which might assign takes it away.
fn bindings(python: &Python, from: usize, to: usize, found: &mut Variables) {
    let word = |i: usize| python.name(i).unwrap_or_default();
    let starts_with = word(from);
    let defines = matches!(starts_with, "def" | "class" | "case" | "async");
    let loops = (from..to).any(|i| matches!(word(i), "for" | "lambda"));
    // the last `=` outside brackets, and whether a `(` around each token is of a call
    let mut assigned = None;
    let mut brackets: Vec<bool> = Vec::new();
    let mut calls = Vec::with_capacity(to - from);
    let mut in_call = 0_usize;
    for i in from..to {
        calls.push(in_call > 0);
        if python.is(i, "(") || python.is(i, "[") || python.is(i, "{") {
            let keyword = matches!(
                word(i.wrapping_sub(1)),
                "as" | "del"
                    | "for"
                    | "in"
                    | "with"
                    | "return"
                    | "and"
                    | "or"
                    | "not"
                    | "if"
                    | "elif"
                    | "while"
                    | "yield"
                    | "await"
                    | "assert"
                    | "lambda"
                    | "case"
                    | "match"
            );
            let call = python.is(i, "(")
                && i > from
                && (python.name(i - 1).is_some() && !keyword
                    || python.is(i - 1, ")")
                    || python.is(i - 1, "]"));
            brackets.push(call);
            in_call += usize::from(call);
        } else if python.is(i, ")") || python.is(i, "]") || python.is(i, "}") {
            in_call -= usize::from(brackets.pop().unwrap_or(false));
        } else if python.is(i, "=") && brackets.is_empty() {
            assigned = Some(i);
        }
    }
    // `name = "text"`, also in brackets or with a type
    let literal = assigned.and_then(|at| {
        let typed = python.is(from + 1, ":") && at == from + 3;
        if at != from + 1 && !typed {
            return None;
        }
        let mut value = &python.tokens[at + 1..to];
        while let [(Token::Punct("("), _), inner @ .., (Token::Punct(")"), _)] = value {
            value = inner;
        }
        let parts = value.iter().map(|(t, _)| match t {
            Token::Text(part, false) => Some(part.as_str()),
            _ => None,
        });
        parts
            .collect::<Option<String>>()
            .filter(|_| !value.is_empty())
            // trimmed here, once, not for every cell which reads it
            .map(|text| text.trim().to_owned())
    });
    for i in from..to {
        let Some(name) = python.name(i) else {
            continue;
        };
        let first = i == from;
        if first && let Some(value) = &literal {
            found
                .entry(name.to_owned())
                .and_modify(|v| *v = None)
                .or_insert_with(|| Some(value.clone()));
            continue;
        }
        let compares = |i: usize| ["==", "!=", "<=", ">="].iter().any(|p| python.is(i, p));
        let attribute = !first && python.is(i - 1, ".") || python.is(i + 1, ".");
        let argument = calls[i - from]
            && !defines
            && !python.is(i + 1, ":=")
            && (!loops || python.is(i - 1, "(") && python.is(i + 1, ")"));
        let value = assigned.is_some_and(|at| i > at) && !loops && !python.is(i + 1, ":=");
        let compared = !first && compares(i - 1) || compares(i + 1);
        if !(attribute || argument || value || compared) {
            found.insert(name.to_owned(), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables_are_trusted_only_if_bound_once() {
        let code = "a = 'x'\nb = ('x' \"y\")\nc: str = '''z'''\nd = 'x'\nd += 'y'\n\
                    e = 'x'\nfor e in q: pass\nf = 'x'\ndef g(f): pass\nh = f'{a}'\ni, j = 'x'\n\
                    k = 'x'\nprint(k, a + c, sep='')\nl = m = 'x'\nif a == 'x': n = 'x'\no = 'x'\n\
                    else: o = 'y'\np = 'x'\n(p) = 'y'\nr = 'x'\nwith s as (r): pass\n\
                    t = 'x'\nif (t := u()): pass\nv = 'x'\ndel v\nw = 'x'\nglobal w\n\
                    y = 'x'\nimport y\nz = 'x'\n[spark.table(z) for z in q]";
        let cells = [Python::new(1, code)];
        let found = variables(&cells);
        let text = |name: &str| found.get(name).cloned().flatten();
        assert_eq!(text("a").as_deref(), Some("x"));
        assert_eq!(text("b").as_deref(), Some("xy"));
        assert_eq!(text("c").as_deref(), Some("z"));
        assert_eq!(text("k").as_deref(), Some("x"));
        for name in [
            "d", "e", "f", "h", "i", "j", "l", "m", "n", "o", "p", "r", "t", "v", "w", "y", "z",
        ] {
            assert_eq!(text(name), None, "{name}");
        }
    }
}
