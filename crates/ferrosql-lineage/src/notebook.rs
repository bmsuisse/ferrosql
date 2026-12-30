//! Notebooks as consumers: the tables which the SQL and the `spark` calls of an `.ipynb` file name.
//! A notebook is untrusted data: only the source of its code cells is read, and nothing is run.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use ferrosql::ast::Kind;
use ferrosql::dialects::Dialect;
use ferrosql::parser::ParserOptions;
use serde::Serialize;
use serde_json::Value;

use crate::analyze::{self, RawRead};
use crate::mcp::truncate_utf8;
use crate::meta;
use crate::trace::{MAX_EXPR_BYTES, MAX_FILE_BYTES};

const MAX_GAPS: usize = 32;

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
    };
    let cells = meta::read_capped(path, MAX_FILE_BYTES).and_then(|text| {
        let text = text.ok_or("missing file")?;
        code_cells(&text)
    });
    let cells = match cells {
        Ok(cells) => cells,
        Err(why) => {
            scan.gap(format!("the notebook is not read: {why}"));
            return scan.found;
        }
    };
    let mut python = Vec::new();
    for (cell, language, source) in &cells {
        let cell = *cell;
        scan.cell = Some(cell);
        match split_magic(language, source) {
            Code::Sql(sql) => scan.sql(sql),
            Code::SqlLine(sql, rest) => {
                // Databricks reads the whole cell as SQL, Jupyter only the line
                let whole = format!("{sql}\n{rest}");
                match dialect.parse(&whole, ParserOptions::default()) {
                    Ok(_) if !rest.contains("spark.") => scan.sql(&whole),
                    _ => {
                        scan.sql(sql);
                        python.push((cell, tokens(rest)));
                    }
                }
            }
            Code::Python(code) => python.push((cell, tokens(code))),
            Code::Other(language, code) => {
                let lower = code.to_ascii_lowercase();
                if ["spark", "sql", "select"].iter().any(|w| lower.contains(w)) {
                    scan.gap(format!("a {language} cell is not read"));
                }
            }
            Code::Nothing => {}
        }
    }
    scan.python(&python);
    scan.found
}

/// The number, language and source of each code cell.
fn code_cells(text: &str) -> Result<Vec<(usize, String, String)>, String> {
    let notebook: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    let cells = notebook["cells"].as_array().ok_or("it has no cells")?;
    let metadata = &notebook["metadata"];
    let language = [
        "/application~1vnd.databricks.v1+notebook/language",
        "/language_info/name",
        "/kernelspec/language",
    ]
    .iter()
    .find_map(|at| metadata.pointer(at)?.as_str())
    .unwrap_or("python");
    let mut found = Vec::new();
    for (i, cell) in cells.iter().enumerate() {
        if cell["cell_type"] != "code" {
            continue;
        }
        let source = match &cell["source"] {
            Value::String(source) => source.clone(),
            Value::Array(lines) => lines.iter().filter_map(Value::as_str).collect(),
            _ => return Err(format!("cell {} has no source", i + 1)),
        };
        let own = cell.pointer("/metadata/vscode/languageId");
        let language = own.and_then(Value::as_str).unwrap_or(language);
        found.push((i + 1, language.to_ascii_lowercase(), source));
    }
    Ok(found)
}

enum Code<'a> {
    Sql(&'a str),
    /// `%sql ..` and the lines after it.
    SqlLine(&'a str, &'a str),
    Python(&'a str),
    Other(String, &'a str),
    Nothing,
}

/// What the magic on the first line of a cell makes of it.
fn split_magic<'a>(language: &str, source: &'a str) -> Code<'a> {
    let source = source.trim_start();
    let (first, rest) = source.split_once('\n').unwrap_or((source, ""));
    let (word, argument) = first
        .trim_end()
        .split_once(char::is_whitespace)
        .unwrap_or((first.trim_end(), ""));
    let cell_magic = word.starts_with("%%");
    match word.trim_start_matches('%').to_ascii_lowercase().as_str() {
        _ if !word.starts_with('%') => match language {
            "python" | "python3" | "pyspark" | "ipython" => Code::Python(source),
            "sql" | "sparksql" | "spark-sql" => Code::Sql(source),
            "markdown" | "raw" => Code::Nothing,
            other => Code::Other(other.to_owned(), source),
        },
        "sparksql" | "bigquery" => Code::Sql(rest),
        "sql" if cell_magic || argument.is_empty() => Code::Sql(rest),
        "sql" => Code::SqlLine(argument, rest),
        "python" | "pyspark" => Code::Python(rest),
        "md" | "markdown" | "html" | "latex" => Code::Nothing,
        other @ ("scala" | "r" | "sh" | "bash" | "writefile") => {
            Code::Other(other.to_owned(), rest)
        }
        "time" | "timeit" | "capture" | "prun" => Code::Python(rest),
        other if cell_magic => Code::Other(other.to_owned(), rest),
        // a line magic before Python
        _ => Code::Python(rest),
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

/// The names, strings and punctuation of Python source, without comments; a token and where its
/// line starts. It does not have to accept only Python.
fn tokens(code: &str) -> Vec<(Token, &str)> {
    let mut found: Vec<(Token, &str)> = Vec::new();
    let mut depth = 0_usize;
    let mut at = 0;
    // the line at `from`, found once: a line may be as long as the notebook
    let line = |from: usize| code[from..].split('\n').next().unwrap_or_default().trim();
    let mut shown = line(0);
    while let Some(c) = code[at..].chars().next() {
        let rest = &code[at..];
        let start = found
            .last()
            .is_none_or(|(t, _)| matches!(t, Token::End | Token::Punct("=")));
        if c == '\n' {
            if depth == 0 {
                found.push((Token::End, shown));
            }
            at += 1;
            shown = line(at);
        } else if c.is_whitespace() || c == '\\' {
            at += c.len_utf8();
        } else if c == '#' || depth == 0 && start && (c == '%' || c == '!') {
            let end = rest.find('\n').unwrap_or(rest.len());
            if let Some(sql) = rest[..end].strip_prefix("%sql ") {
                found.push((Token::SqlLine(sql.to_owned()), shown));
            }
            at += end;
        } else if c == '"' || c == '\'' {
            let prefix = match found.last() {
                Some((Token::Name(name), _))
                    if name.len() <= 2
                        && name.chars().all(|c| "rRbBuUfF".contains(c))
                        && code[..at].ends_with(name.as_str()) =>
                {
                    found.pop().map(|(t, _)| match t {
                        Token::Name(name) => name.to_ascii_lowercase(),
                        _ => String::new(),
                    })
                }
                _ => None,
            }
            .unwrap_or_default();
            let (text, length, formatted) = literal(rest, &prefix);
            found.push((Token::Text(text, formatted), shown));
            at += length;
        } else if c.is_alphanumeric() || c == '_' {
            let end = rest
                .find(|c: char| !c.is_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            found.push((Token::Name(rest[..end].to_owned()), shown));
            at += end;
        } else if c == ';' {
            found.push((Token::End, shown));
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
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth = depth.saturating_sub(1),
                _ => {}
            }
            found.push((Token::Punct(punct), shown));
            at += if punct == "?" {
                c.len_utf8()
            } else {
                punct.len()
            };
        }
    }
    found.push((Token::End, ""));
    found
}

/// The string literal at the start of `code`: its value, its length, and whether it is built at
/// run time (an f-string with a field, or one which does not end).
fn literal(code: &str, prefix: &str) -> (String, usize, bool) {
    let quote = &code[..1];
    let triple = code.starts_with(&quote.repeat(3));
    let width = if triple { 3 } else { 1 };
    let raw = prefix.contains('r');
    let format = prefix.contains('f');
    let mut text = String::new();
    let mut fields = 0_usize;
    let mut formatted = false;
    let mut chars = code.char_indices().skip(width).peekable();
    while let Some((at, c)) = chars.next() {
        if fields == 0 && code[at..].starts_with(&quote.repeat(width)) {
            return (text, at + width, formatted);
        }
        match c {
            '\n' if !triple && fields == 0 => return (text, at, true),
            '\\' => match chars.next() {
                Some((_, next)) if raw => text.extend(['\\', next]),
                Some((_, 'n')) => text.push('\n'),
                Some((_, 't')) => text.push('\t'),
                Some((_, '\n')) => {}
                Some((_, next @ ('\\' | '\'' | '"'))) => text.push(next),
                Some((_, next)) => text.extend(['\\', next]),
                None => break,
            },
            '{' | '}' if format && fields == 0 && chars.peek().is_some_and(|n| n.1 == c) => {
                chars.next();
                text.push(c);
            }
            '{' if format => {
                fields += 1;
                formatted = true;
            }
            '}' if format => fields = fields.saturating_sub(1),
            _ => text.push(c),
        }
    }
    (text, code.len(), true)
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

    fn gap(&mut self, reason: String) {
        let gap = self.place("", reason);
        // a few places say enough, and a notebook can have as many as it has lines
        if self.found.gaps.len() < MAX_GAPS && !self.found.gaps.contains(&gap) {
            self.found.gaps.push(gap);
        }
    }

    /// The tables SQL names are read by the notebook.
    fn sql(&mut self, sql: &str) {
        if sql.trim().is_empty() {
            return;
        }
        let parsed = self.dialect.parse(sql, ParserOptions::default());
        let (ast, statements) = match parsed {
            Ok(parsed) => analyze::with_selects(parsed, self.dialect),
            Err(e) => {
                let first = e.to_string();
                let first = first.lines().next().unwrap_or_default();
                return self.gap(format!("SQL which is not parsed: {}", cut(first)));
            }
        };
        if sql.contains("${") {
            self.gap("the SQL takes text from a variable".to_owned());
        }
        for &statement in statements.iter().flatten() {
            if analyze::reads_by_string(&ast, statement) {
                self.gap("SQL reads a table which a string names".to_owned());
            }
            if ast.is(statement, Kind::Command) {
                let words = format!("{} ", sql.to_ascii_lowercase());
                let mut words = words.split_whitespace();
                if words.any(|w| w == "from" || w == "join") {
                    self.gap("a statement is not understood".to_owned());
                }
            }
        }
        for read in analyze::mentioned_tables(&ast, &statements) {
            if !read.cte {
                self.add(read, sql.trim());
            }
        }
    }

    fn add(&mut self, read: RawRead, expression: &str) {
        let name = (read.catalog.clone(), read.db.clone(), read.table.clone());
        if self.read.insert((name.0, name.1, name.2, self.cell)) {
            let place = self.place(expression, String::new());
            self.found.reads.push((read, place));
        }
    }

    /// The `spark` calls of the Python cells.
    fn python(&mut self, cells: &[(usize, Vec<(Token, &str)>)]) {
        let variables = variables(cells);
        for (cell, tokens) in cells {
            self.cell = Some(*cell);
            for (i, (token, line)) in tokens.iter().enumerate() {
                match token {
                    Token::SqlLine(sql) => self.sql(sql),
                    Token::Name(name) if name == "spark" => {
                        self.call(tokens, i + 1, line, &variables);
                    }
                    Token::Name(name) if name == "forName" => {
                        let at = tokens.get(i + 1..i + 4);
                        if let Some([(open, _), (session, _), (comma, _)]) = at
                            && *open == Token::Punct("(")
                            && *session == Token::Name("spark".to_owned())
                            && *comma == Token::Punct(",")
                        {
                            self.argument(tokens, i + 4, line, false, &variables);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// `spark.sql(..)`, `spark.table(..)` and `spark.read...table(..)`; `at` follows `spark`.
    fn call(&mut self, tokens: &[(Token, &str)], mut at: usize, line: &str, variables: &Variables) {
        let token = |at: usize| tokens.get(at).map(|(t, _)| t);
        let is = |at: usize, punct| token(at) == Some(&Token::Punct(punct));
        let mut reader = false;
        while is(at, ".") {
            let Some(Token::Name(method)) = token(at + 1) else {
                return;
            };
            at += 2;
            let sql = match method.as_str() {
                "sql" if !reader => true,
                "table" => false,
                "read" | "readStream" => {
                    reader = true;
                    continue;
                }
                _ if reader => {
                    // past the arguments of `.format(..)` or `.option(..)`
                    let mut depth = 0_usize;
                    while is(at, "(") || depth > 0 {
                        depth += usize::from(is(at, "("));
                        depth -= usize::from(is(at, ")"));
                        at += 1;
                        if at >= tokens.len() {
                            return;
                        }
                    }
                    continue;
                }
                _ => return,
            };
            if is(at, "(") {
                self.argument(tokens, at + 1, line, sql, variables);
            } else {
                let what = if sql { "spark.sql" } else { "spark.table" };
                self.gap(format!("{what} is passed on, so what it reads is not seen"));
            }
            return;
        }
    }

    /// The argument at `at`: SQL, or the name of a table.
    fn argument(
        &mut self,
        tokens: &[(Token, &str)],
        mut at: usize,
        line: &str,
        sql: bool,
        variables: &Variables,
    ) {
        let token = |at: usize| tokens.get(at).map(|(t, _)| t);
        let ends = |at: usize| matches!(token(at), Some(Token::Punct(")" | ",")));
        // `sqlQuery=..`
        if matches!(token(at), Some(Token::Name(_))) && token(at + 1) == Some(&Token::Punct("=")) {
            at += 2;
        }
        let mut text = None;
        while let Some(Token::Text(part, formatted)) = token(at) {
            let (whole, built) = text.get_or_insert_with(|| (String::new(), false));
            whole.push_str(part);
            *built |= formatted;
            at += 1;
        }
        let text = match (text, token(at)) {
            // `spark.sql("..{t}..", t=df)` is filled in at run time
            (Some((text, false)), _)
                if ends(at) && !(token(at) == Some(&Token::Punct(",")) && text.contains('{')) =>
            {
                Some(text)
            }
            (None, Some(Token::Name(name))) if ends(at + 1) => {
                variables.get(name.as_str()).cloned().flatten()
            }
            _ => None,
        };
        let what = if sql { "spark.sql" } else { "a table name" };
        let Some(text) = text else {
            return self.gap(format!("{what} which is built at run time: {}", cut(line)));
        };
        if sql {
            return self.sql(&text);
        }
        let parsed = self
            .dialect
            .parse(&format!("SELECT * FROM {text}"), ParserOptions::default());
        let tables = parsed
            .ok()
            .map(|(ast, statements)| analyze::mentioned_tables(&ast, &statements));
        match tables {
            Some(tables) if tables.len() == 1 => {
                for read in tables {
                    self.add(read, line);
                }
            }
            _ => self.gap(format!(
                "a table name which is not understood: {}",
                cut(line)
            )),
        }
    }
}

fn cut(text: &str) -> String {
    truncate_utf8(text, MAX_EXPR_BYTES).0.to_owned()
}

/// A variable of the notebook, and its text if it is assigned one string literal and nothing else.
type Variables = HashMap<String, Option<String>>;

fn variables(cells: &[(usize, Vec<(Token, &str)>)]) -> Variables {
    let mut found = Variables::new();
    for (_, tokens) in cells {
        for statement in tokens.split(|(t, _)| *t == Token::End) {
            bindings(statement, &mut found);
        }
    }
    found
}

/// Adds the names which `statement` binds. A name bound twice, or to what is no literal, has none.
fn bindings(statement: &[(Token, &str)], found: &mut Variables) {
    let is = |i: usize, punct| {
        statement
            .get(i)
            .is_some_and(|(t, _)| *t == Token::Punct(punct))
    };
    let mut bind = |name: &str, value: Option<String>| {
        found
            .entry(name.to_owned())
            .and_modify(|v| *v = None)
            .or_insert(value);
    };
    let mut depth = 0_usize;
    // the `=` of the statement, outside brackets
    let mut assigned = None;
    // the last `:` before it, which ends `if ..:` and `else:`, or starts a type
    let mut colon = None;
    let mut last = None;
    for (i, (token, _)) in statement.iter().enumerate() {
        match token {
            Token::Punct("(" | "[" | "{") => depth += 1,
            Token::Punct(")" | "]" | "}") => depth = depth.saturating_sub(1),
            Token::Punct("=") if depth == 0 => (assigned, colon) = (Some(i), last),
            Token::Punct(":") if depth == 0 => last = Some(i),
            _ => {}
        }
    }
    // `name = "..."`, also in brackets or with a type
    let literal = assigned.and_then(|at| {
        let typed = is(1, ":") && at == 3;
        if at != 1 && !typed {
            return None;
        }
        let mut value = &statement[at + 1..];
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
    });
    // `name: str = ..` binds `name`, not the type
    let annotated = colon == Some(1)
        && !matches!(
            &statement[0].0,
            Token::Name(first) if matches!(first.as_str(), "else" | "try" | "finally" | "except")
        );
    // the words whose following names are bound: `for x in`, `as x`, `def f(x)`, `lambda x:`
    let mut binding: Option<&str> = None;
    let mut depth = 0_usize;
    for (i, (token, _)) in statement.iter().enumerate() {
        let attribute = i > 0 && is(i - 1, ".");
        let member = is(i + 1, ".") || is(i + 1, "(") || is(i + 1, "[");
        match token {
            Token::Punct("(" | "[" | "{") => depth += 1,
            Token::Punct(")" | "]" | "}") => depth = depth.saturating_sub(1),
            Token::Punct(":") if binding == Some("lambda") => binding = None,
            Token::Name(word) if matches!(word.as_str(), "for" | "def" | "lambda") => {
                binding = Some(word.as_str());
            }
            Token::Name(word) if matches!(word.as_str(), "global" | "del" | "import") => {
                binding = Some("import");
            }
            Token::Name(word) if word == "in" && binding == Some("for") => binding = None,
            Token::Name(word) if !attribute => {
                let after_as = i > 0 && statement[i - 1].0 == Token::Name("as".to_owned());
                let augmented = matches!(
                    statement.get(i + 1),
                    Some((Token::Punct(p), _))
                        if p.len() > 1 && p.ends_with('=') && !matches!(*p, "==" | "!=" | "<=" | ">=")
                );
                let left = assigned.is_some_and(|at| i < at) && depth == 0 && !member;
                let target = left
                    && if annotated {
                        i == 0
                    } else {
                        colon.is_none_or(|colon| i > colon)
                    };
                if binding.is_some() || after_as || augmented || target {
                    bind(word, literal.clone().filter(|_| i == 0 && target));
                }
            }
            _ => {}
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
                    k = 'x'\nprint(k, a, sep='')\nl = m = 'x'\nif a == 'x': n = 'x'\no = 'x'\nelse: o = 'y'";
        let cells = [(1, tokens(code))];
        let found = variables(&cells);
        let text = |name: &str| found.get(name).cloned().flatten();
        assert_eq!(text("a").as_deref(), Some("x"));
        assert_eq!(text("b").as_deref(), Some("xy"));
        assert_eq!(text("c").as_deref(), Some("z"));
        assert_eq!(text("k").as_deref(), Some("x"));
        for name in ["d", "e", "f", "h", "i", "j", "l", "m", "n", "o"] {
            assert_eq!(text(name), None, "{name}");
        }
    }
}
