//! `ferrosql check`: [`LineageGraph::check_sql`], which the MCP server's `check` runs, on every
//! statement of files.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use ferrosql::ast::{Ast, Kind, NodeId};
use ferrosql::check::{DiagnosticKind, check};
use ferrosql::dialects::Dialect;
use ferrosql::errors::SqlglotError;
use ferrosql::parser::ParserOptions;
use ferrosql::split::statements;

use crate::analyze::{self, Known, LineageGraph, last_part, query_root};
use crate::meta::printable;
use crate::shapes::{Shape, shapes};
use crate::writes::{self, Effect, table_name};

/// Larger files take seconds and gigabytes to parse.
const MAX_FILE_BYTES: u64 = 10 << 20;

/// The errors of `paths`, files or folders of `.sql` files, as `file:line:col: message`.
///
/// What ferrosql cannot read is reported, and with `names` unknown tables and columns, which may
/// be wrong about rare statements. Tables and their columns are those of the folder `schema`. Without one, a folder is checked
/// against itself and a file against the current folder. A name is only reported where it is
/// certain, so in doubt nothing is.
pub fn check_paths(
    paths: &[PathBuf],
    dialect_name: &str,
    schema: Option<&Path>,
    names: bool,
) -> Result<Vec<String>, String> {
    let stdin = std::io::stdin();
    let mut locked = stdin.lock();
    check_paths_with_stdin(paths, dialect_name, schema, names, &mut locked)
}

fn check_paths_with_stdin<R: Read>(
    paths: &[PathBuf],
    dialect_name: &str,
    schema: Option<&Path>,
    names: bool,
    stdin: &mut R,
) -> Result<Vec<String>, String> {
    let dialect = Dialect::get_or_raise(dialect_name).map_err(|e| e.to_string())?;
    let mut graphs: HashMap<&Path, LineageGraph> = HashMap::new();
    let mut found = Vec::new();
    for path in paths {
        let is_stdin = path == Path::new("-");
        let folder = !is_stdin && path.is_dir();
        let root = match schema {
            Some(schema) => schema,
            None if folder => path,
            None => Path::new("."),
        };
        if !root.is_dir() {
            return Err(format!("not a folder: {}", root.display()));
        }
        if names && !graphs.contains_key(root) {
            let (graph, _) = analyze::analyze_capped(root, dialect_name, MAX_FILE_BYTES)?;
            graphs.insert(root, graph);
        }
        if is_stdin {
            let mut bytes = Vec::new();
            stdin
                .take(MAX_FILE_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| format!("<stdin>: {e}"))?;
            if bytes.len() as u64 > MAX_FILE_BYTES {
                eprintln!("notice: <stdin>: over 10 MiB, not checked");
                continue;
            }
            check_bytes("<stdin>", bytes, graphs.get(root), &dialect, &mut found);
            continue;
        }
        let files = match folder {
            true => analyze::sql_files(path)?,
            false => vec![path.clone()],
        };
        for file in files {
            if std::fs::metadata(&file).is_ok_and(|m| m.len() > MAX_FILE_BYTES) {
                let file = file.display().to_string();
                eprintln!("notice: {}: over 10 MiB, not checked", printable(&file));
                continue;
            }
            let bytes = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            check_bytes(
                &file.display().to_string(),
                bytes,
                graphs.get(root),
                &dialect,
                &mut found,
            );
        }
    }
    Ok(found)
}

fn check_bytes(
    label: &str,
    bytes: Vec<u8>,
    graph: Option<&LineageGraph>,
    dialect: &Dialect,
    found: &mut Vec<String>,
) {
    // the other files are still checked
    let Ok(text) = String::from_utf8(bytes) else {
        let finding = format!("{label}:1:1: the file is not valid UTF-8");
        found.push(printable(&finding));
        return;
    };
    let sql = text.strip_prefix('\u{feff}').unwrap_or(&text);
    // the findings come in the order of the file, so lines are counted once
    let (mut seen, mut line, mut column) = (0, 1, 1);
    for (at, message) in check_script(graph, sql, dialect) {
        let since = sql.get(seen..at).unwrap_or_default();
        line += since.matches('\n').count();
        column = match since.rsplit_once('\n') {
            Some((_, rest)) => rest.chars().count() + 1,
            None => column + since.chars().count(),
        };
        seen = at.max(seen);
        // one line per finding, also where the message quotes the SQL
        let message = message.replace(['\r', '\n'], " ");
        let finding = format!("{label}:{line}:{column}: {message}");
        found.push(printable(&finding));
    }
}

/// The byte offset and message of each error in the statements of `sql`. Without a `graph`, names
/// are not looked up.
fn check_script(
    graph: Option<&LineageGraph>,
    sql: &str,
    dialect: &Dialect,
) -> Vec<(usize, String)> {
    let batched = ["tsql", "fabric"].contains(&dialect.data.name) && sql.lines().any(is_go);
    let sql = match batched {
        true => Cow::Owned(without_go(sql)),
        false => Cow::Borrowed(sql),
    };
    let Some(mut script) = Script::read(&sql, dialect) else {
        // blocks, loops and procedures cannot be split
        return Vec::new();
    };
    script.names &= !batched && !has_code_cell(&sql);
    let mut errors = Vec::new();
    for (offset, piece, proven) in &script.pieces {
        let findings = match graph {
            Some(graph) => graph.check_sql_in(piece, dialect, &script.local),
            None => check(piece, dialect, &[], |_, _, _| None),
        };
        for finding in findings {
            if finding.kind == DiagnosticKind::SyntaxError {
                let message = format!("ferrosql cannot read this: {}", finding.message);
                errors.push((offset + finding.span.start, message));
                continue;
            }
            let written = piece.get(finding.span.clone()).unwrap_or_default();
            let name = written.trim_matches(['`', '"', '[', ']']).to_lowercase();
            // `__` marks the columns a framework adds to the tables it loads
            let is_framework_col =
                finding.kind == DiagnosticKind::UnknownColumn && name.starts_with("__");
            if graph.is_some()
                && finding.is_error()
                && script.names
                && *proven
                && !is_framework_col
                && !script.variables.contains(&name)
            {
                errors.push((offset + finding.span.start, finding.message));
            }
        }
    }
    errors
}

/// A notebook cell which is commented out and may run code: `-- MAGIC %python`, `%run`.
fn has_code_cell(sql: &str) -> bool {
    sql.lines().any(|line| {
        let cell = line.trim_start().strip_prefix("-- MAGIC %");
        cell.is_some_and(|cell| !cell.starts_with("md"))
    })
}

/// Whether the tables are still those declared after the statement: a `CALL`, an `ATTACH` or
/// whatever else is not understood may bring any.
fn is_contained(ast: &Ast, stmt: NodeId, dialect: &Dialect) -> bool {
    if ast.is(stmt, Kind::Alter) {
        return true;
    }
    if ast.is(stmt, Kind::Create) {
        return match ast.text(stmt, "kind").to_ascii_uppercase().as_str() {
            "CATALOG" | "DATABASE" => false,
            // Snowflake makes a new schema the current one
            "SCHEMA" => dialect.data.name != "snowflake" && ast.child(stmt, "clone").is_none(),
            _ => true,
        };
    }
    matches!(writes::effect(ast, stmt), Effect::None | Effect::Writes(_))
}

/// T-SQL's batch separator, which may give a count.
fn is_go(line: &str) -> bool {
    let mut words = line.split_whitespace();
    words.next().is_some_and(|w| w.eq_ignore_ascii_case("go"))
        && words.all(|w| w.chars().all(|c| c.is_ascii_digit()))
}

/// `sql` with `;` in the place of each `GO`, and nothing else moved.
fn without_go(sql: &str) -> String {
    sql.split_inclusive('\n')
        .map(|line| match is_go(line) {
            true => {
                let end = line.trim_end_matches(['\r', '\n']).len();
                format!(";{}{}", " ".repeat(end.saturating_sub(1)), &line[end..])
            }
            false => line.to_owned(),
        })
        .collect()
}

/// What the statements of a file say to each other.
struct Script {
    /// The offset and text of each statement, and whether its names are ones to report.
    pieces: Vec<(usize, String, bool)>,
    /// The tables the statements make or change.
    local: Known,
    /// Session variables, in lower case: they read like columns.
    variables: HashSet<String>,
    /// Whether every statement was read and none changes what names mean.
    names: bool,
}

impl Script {
    /// `None` for a script with procedural code.
    fn read(sql: &str, dialect: &Dialect) -> Option<Self> {
        let mut script = Self {
            pieces: Vec::new(),
            local: Known::default(),
            variables: HashSet::new(),
            names: true,
        };
        let mut found: BTreeMap<String, Shape> = BTreeMap::new();
        // the tables read so far
        let mut read = HashSet::new();
        for (offset, piece, trees) in split(sql, dialect) {
            let tokens = dialect.tokenize(&piece).unwrap_or_default();
            let words: Vec<String> = tokens
                .iter()
                .take(5)
                .map(|t| t.text.to_uppercase())
                .collect();
            if is_procedural(&words) {
                return None;
            }
            let first = words.first().map(String::as_str);
            let search_path = tokens
                .iter()
                .any(|t| t.text.eq_ignore_ascii_case("search_path"));
            // after `USE` or a new search path, a name means a table somewhere else
            script.names &= first != Some("USE") && !search_path;
            let mut proven = false;
            match trees {
                Some((ast, roots)) => {
                    for (name, mut shape) in shapes(&ast, &roots) {
                        // what was read before the script declares it is another table
                        if shape.declares() && read.contains(last_part(&name)) {
                            shape.merge(Shape::unknown());
                        }
                        found.entry(name).or_default().merge(shape);
                    }
                    script.variables.extend(variables(&ast, &roots));
                    for &root in roots.iter().flatten() {
                        script.names &= is_contained(&ast, root, dialect);
                        let query = query_root(&ast, root);
                        let tables: Vec<String> = ast
                            .walk(root, true)
                            .filter_map(|n| table_name(&ast, n))
                            .collect();
                        proven = query.is_some() && is_listed(&ast, root) && !tables.is_empty();
                        if query.is_some() {
                            read.extend(tables.iter().map(|name| last_part(name).to_owned()));
                        }
                        // what another kind of statement names may exist
                        if !ast.is_any(root, &[Kind::Select, Kind::SetOperation]) {
                            tables.iter().for_each(|name| script.local.add(name, None));
                        }
                    }
                }
                None => script.names = false,
            }
            script.pieces.push((offset, piece, proven));
        }
        for (name, shape) in found {
            let schema = shape.changes().then(|| shape.schema(None));
            script.local.add(&name, schema);
        }
        Some(script)
    }
}

/// A statement and its trees, if it can be read.
type Piece = (usize, String, Option<(Ast, Vec<Option<NodeId>>)>);

fn split(sql: &str, dialect: &Dialect) -> Vec<Piece> {
    let split = statements(dialect.clone(), sql.as_bytes(), ParserOptions::default());
    let split: Result<Vec<Piece>, SqlglotError> = split.and_then(|found| {
        found
            .map(|piece| {
                let piece = piece.map_err(|e| SqlglotError::Value(e.to_string()))?;
                Ok((piece.span.start, piece.sql, piece.trees.ok()))
            })
            .collect()
    });
    // Athena and DAX cannot be split, and are checked as a whole
    split.unwrap_or_else(|_| {
        let trees = dialect.parse(sql, ParserOptions::default()).ok();
        vec![(0, sql.to_owned(), trees)]
    })
}

/// The kinds of statement whose names are proven: a query, `INSERT`, and a table or view.
fn is_listed(ast: &Ast, stmt: NodeId) -> bool {
    let kind = ast.text(stmt, "kind");
    ast.is_any(
        stmt,
        &[
            Kind::Select,
            Kind::SetOperation,
            Kind::Subquery,
            Kind::Insert,
        ],
    ) || ast.is(stmt, Kind::Create)
        && ["TABLE", "VIEW"]
            .iter()
            .any(|k| kind.eq_ignore_ascii_case(k))
}

/// Whether a statement which starts with `words` is part of a block, a loop or a procedure.
fn is_procedural(words: &[String]) -> bool {
    let word = |at: usize| words.get(at).map_or("", String::as_str);
    let transaction = [
        "",
        ";",
        "TRANSACTION",
        "TRAN",
        "WORK",
        "DEFERRED",
        "IMMEDIATE",
        "EXCLUSIVE",
        "ISOLATION",
        "READ",
        "DISTRIBUTED",
    ];
    match word(0) {
        "BEGIN" => !transaction.contains(&word(1)),
        "IF" | "FOR" | "WHILE" | "LOOP" | "REPEAT" => true,
        "CREATE" => words.iter().any(|w| w == "PROCEDURE" || w == "PROC"),
        _ => word(1) == ":",
    }
}

/// The names `DECLARE` and `SET VARIABLE` give.
fn variables(ast: &Ast, roots: &[Option<NodeId>]) -> Vec<String> {
    let mut names = Vec::new();
    for &stmt in roots.iter().flatten() {
        if ast.is(stmt, Kind::Command) && ast.text(stmt, "this").eq_ignore_ascii_case("DECLARE") {
            names.extend(writes::words(ast.text(stmt, "expression")));
        }
        for node in ast.walk(stmt, true) {
            let declares = ast.is(node, Kind::DeclareItem)
                || ast.is(node, Kind::SetItem) && ast.text(node, "kind").starts_with("VAR");
            if declares {
                let found = ast.walk(node, true);
                let found = found.filter(|&n| ast.is_any(n, &[Kind::Identifier, Kind::Var]));
                names.extend(found.map(|n| ast.name(n).to_lowercase()));
            }
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn check_stdin_valid_invalid_utf8_and_names() {
        let mut ok = Cursor::new(b"SELECT 1");
        assert!(
            check_paths_with_stdin(&[PathBuf::from("-")], "databricks", None, false, &mut ok)
                .unwrap()
                .is_empty()
        );

        let mut bad = Cursor::new(b"SELECT ((( FROM t");
        let found =
            check_paths_with_stdin(&[PathBuf::from("-")], "databricks", None, false, &mut bad)
                .unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0].starts_with("<stdin>:1:"), "{found:?}");

        let mut invalid_utf8 = Cursor::new(b"SELECT '\xe4'");
        let found = check_paths_with_stdin(
            &[PathBuf::from("-")],
            "databricks",
            None,
            false,
            &mut invalid_utf8,
        )
        .unwrap();
        assert_eq!(found, ["<stdin>:1:1: the file is not valid UTF-8"]);

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ferrosql-check-stdin-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ddl.sql"), "CREATE TABLE t (a INT);").unwrap();
        let mut unknown = Cursor::new(b"SELECT missing_col FROM t");
        let found = check_paths_with_stdin(
            &[PathBuf::from("-")],
            "databricks",
            Some(&dir),
            true,
            &mut unknown,
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(found.len(), 1);
        assert!(found[0].starts_with("<stdin>:1:"), "{found:?}");
        assert!(found[0].contains("missing_col"), "{found:?}");
    }
}
