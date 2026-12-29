//! `ferrosql check`: [`LineageGraph::check_sql`], which the MCP server's `check` runs, on every
//! statement of files.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use ferrosql::ast::{Ast, Kind, NodeId};
use ferrosql::dialects::Dialect;
use ferrosql::errors::SqlglotError;
use ferrosql::parser::ParserOptions;
use ferrosql::partial_lineage::NamedTables;
use ferrosql::split::statements;

use crate::analyze::{self, LineageGraph};
use crate::meta::printable;
use crate::shapes::{Shape, shapes};
use crate::writes;

/// The errors of `paths`, files or folders of `.sql` files, as `file:line:col: message`.
///
/// Tables and their columns are those of the folder `schema`. Without one, a folder is checked
/// against itself and a file against the current folder.
pub fn check_paths(
    paths: &[PathBuf],
    dialect_name: &str,
    schema: Option<&Path>,
) -> Result<Vec<String>, String> {
    let dialect = Dialect::get_or_raise(dialect_name).map_err(|e| e.to_string())?;
    let mut graphs: HashMap<&Path, LineageGraph> = HashMap::new();
    let mut found = Vec::new();
    for path in paths {
        let folder = path.is_dir();
        let root = match schema {
            Some(schema) => schema,
            None if folder => path,
            None => Path::new("."),
        };
        if !root.is_dir() {
            return Err(format!("not a folder: {}", root.display()));
        }
        if !graphs.contains_key(root) {
            let (graph, _) = analyze::analyze_with_dialect(root, dialect_name)?;
            graphs.insert(root, graph);
        }
        let files = match folder {
            true => analyze::sql_files(path)?,
            false => vec![path.clone()],
        };
        for file in files {
            let bytes = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            // the other files are still checked
            let Ok(text) = String::from_utf8(bytes) else {
                let finding = format!("{}:1:1: the file is not valid UTF-8", file.display());
                found.push(printable(&finding));
                continue;
            };
            let sql = text.strip_prefix('\u{feff}').unwrap_or(&text);
            // the findings come in the order of the file, so lines are counted once
            let (mut seen, mut line, mut column) = (0, 1, 1);
            for (at, message) in check_script(&graphs[root], sql, &dialect, dialect_name) {
                let since = sql.get(seen..at).unwrap_or_default();
                line += since.matches('\n').count();
                column = match since.rsplit_once('\n') {
                    Some((_, rest)) => rest.chars().count() + 1,
                    None => column + since.chars().count(),
                };
                seen = at.max(seen);
                // one line per finding, also where the message quotes the SQL
                let message = message.replace(['\r', '\n'], " ");
                let finding = format!("{}:{line}:{column}: {message}", file.display());
                found.push(printable(&finding));
            }
        }
    }
    Ok(found)
}

/// The byte offset and message of each error in the statements of `sql`.
fn check_script(
    graph: &LineageGraph,
    sql: &str,
    dialect: &Dialect,
    dialect_name: &str,
) -> Vec<(usize, String)> {
    let script = match Script::read(sql, dialect) {
        Ok(Some(script)) => script,
        // blocks, loops and procedures have names of their own, which are not followed
        Ok(None) => return Vec::new(),
        // Athena and DAX cannot be split, and are checked as a whole
        Err(_) => Script {
            pieces: vec![(0, sql.to_owned())],
            ..Script::default()
        },
    };
    let changed = script.shapes.iter().filter(|(_, shape)| shape.changes());
    let local = NamedTables::new(
        changed.map(|(name, shape)| (name, shape.schema(None))),
        dialect,
    );
    let mut errors = Vec::new();
    for (offset, piece) in &script.pieces {
        let used = script.used_at.is_some_and(|at| *offset > at);
        for finding in graph.check_sql_in(piece, dialect, dialect_name, &local, used) {
            let written = piece.get(finding.span.clone()).unwrap_or_default();
            let name = written.trim_matches(['`', '"', '[', ']']).to_lowercase();
            // `__` marks the columns a framework adds to the tables it loads
            if finding.is_error()
                && !name.starts_with("__")
                && !script.variables.contains(&name)
                && !finding.message.starts_with("Unsupported pipe syntax")
            {
                errors.push((offset + finding.span.start, finding.message));
            }
        }
    }
    errors
}

/// What the statements of a file say to each other.
#[derive(Default)]
struct Script {
    /// The offset and text of each statement.
    pieces: Vec<(usize, String)>,
    /// The tables the statements make or change.
    shapes: BTreeMap<String, Shape>,
    /// Session variables, in lower case: they read like columns.
    variables: HashSet<String>,
    /// Where the first `USE` stands.
    used_at: Option<usize>,
}

impl Script {
    /// `None` for a script with procedural code.
    fn read(sql: &str, dialect: &Dialect) -> Result<Option<Self>, SqlglotError> {
        let mut script = Self::default();
        for piece in statements(dialect.clone(), sql.as_bytes(), ParserOptions::default())? {
            let piece = piece.map_err(|e| SqlglotError::Value(e.to_string()))?;
            let tokens = dialect.tokenize(&piece.sql).unwrap_or_default();
            let words: Vec<String> = tokens
                .iter()
                .take(5)
                .map(|t| t.text.to_uppercase())
                .collect();
            if is_procedural(&words) {
                return Ok(None);
            }
            let first = words.first().map(String::as_str);
            let search_path = first == Some("SET") && words.iter().any(|w| w == "SEARCH_PATH");
            if first == Some("USE") || search_path {
                script.used_at.get_or_insert(piece.span.start);
            }
            match &piece.trees {
                Ok((ast, roots)) => {
                    for (name, shape) in shapes(ast, roots) {
                        script.shapes.entry(name).or_default().merge(shape);
                    }
                    script.variables.extend(variables(ast, roots));
                }
                Err(_) => {
                    for name in writes::names_after_table(&piece.sql) {
                        let shape = script.shapes.entry(name).or_default();
                        shape.merge(Shape::unknown());
                    }
                }
            }
            script.pieces.push((piece.span.start, piece.sql));
        }
        Ok(Some(script))
    }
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
