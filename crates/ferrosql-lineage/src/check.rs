//! `ferrosql check`: [`LineageGraph::check_sql`], which the MCP server's `check` runs, on every
//! statement of files.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ferrosql::dialects::Dialect;
use ferrosql::errors::SqlglotError;
use ferrosql::parser::ParserOptions;
use ferrosql::split::statements;

use crate::analyze::{self, LineageGraph};
use crate::meta::printable;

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
            let text =
                std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            let sql = text.strip_prefix('\u{feff}').unwrap_or(&text);
            for (at, message) in check_script(&graphs[root], sql, &dialect, dialect_name) {
                let before = &sql[..at];
                let line = before.matches('\n').count() + 1;
                let start = before.rfind('\n').map_or(0, |newline| newline + 1);
                let column = before[start..].chars().count() + 1;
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
    // what one statement creates, the next ones may read
    let mut created = Vec::new();
    let pieces = split(sql, dialect, &mut created)
        // Athena and DAX cannot be split, and are checked as a whole
        .unwrap_or_else(|_| vec![(0, sql.to_owned())]);
    pieces
        .iter()
        .flat_map(|(offset, piece)| {
            let found = graph.check_sql_beside(piece, dialect, dialect_name, &created);
            found
                .into_iter()
                .filter(|finding| finding.is_error())
                .map(move |finding| (offset + finding.span.start, finding.message))
        })
        .collect()
}

/// The offset and text of each statement, and into `created` the tables they create.
fn split(
    sql: &str,
    dialect: &Dialect,
    created: &mut Vec<String>,
) -> Result<Vec<(usize, String)>, SqlglotError> {
    statements(dialect.clone(), sql.as_bytes(), ParserOptions::default())?
        .map(|piece| {
            let piece = piece.map_err(|e| SqlglotError::Value(e.to_string()))?;
            if let Ok((ast, roots)) = &piece.trees {
                created.extend(analyze::created_names(ast, roots));
            }
            Ok((piece.span.start, piece.sql))
        })
        .collect()
}
