//! A script, statement by statement: `cargo run -p ferrosql --example statements [file [dialect]]`.

use std::error::Error;
use std::fs::File;
use std::io::{BufRead, BufReader};

use ferrosql::dialects::Dialect;
use ferrosql::split::statements;

const SCRIPT: &str = "-- setup\nCREATE TABLE t (a STRING);\nINSERT INTO t VALUES ('a;b'); /* ; */\nSELECT (;\nSELECT a FROM t";

fn run(reader: impl BufRead, dialect: &str) -> Result<Vec<(usize, bool)>, Box<dyn Error>> {
    let dialect = Dialect::get_or_raise(dialect)?;
    let mut found = Vec::new();
    // `threads(0)` parses on every core
    for statement in statements(dialect, reader, Default::default())?.threads(0) {
        let statement = statement?;
        let (span, line) = (&statement.span, statement.line);
        match &statement.trees {
            Ok(_) => println!("line {line}, bytes {span:?}: {}", statement.sql),
            Err(error) => println!("line {line}: {error}"),
        }
        found.push((line, statement.trees.is_ok()));
    }
    Ok(found)
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    if let Some(path) = args.next() {
        let dialect = args.next().unwrap_or_default();
        run(BufReader::new(File::open(path)?), &dialect)?;
        return Ok(());
    }
    let found = run(SCRIPT.as_bytes(), "databricks")?;
    assert_eq!(found, [(2, true), (3, true), (4, false), (5, true)]);
    Ok(())
}
