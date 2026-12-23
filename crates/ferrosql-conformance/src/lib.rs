//! Scores ferrosql against the cases recorded from sqlglot's own test suite.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// One recorded check: one line of `conformance/cases.jsonl`.
#[derive(Debug, Clone, PartialEq)]
pub struct Case {
    pub id: String,
    pub test: String,
    pub op: String,
    pub input: Value,
    pub read: Option<String>,
    pub write: Option<String>,
    pub opts: Value,
    pub expect: Value,
}

/// Result of running one case through ferrosql.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail(String),
    /// The op is not wired to ferrosql yet. Counted as a fail.
    NotImplemented,
}

#[derive(Debug)]
pub enum Error {
    Io {
        path: PathBuf,
        source: io::Error,
    },
    Json {
        line: usize,
        source: serde_json::Error,
    },
    Field {
        line: usize,
        name: &'static str,
    },
    Usage(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { path, source } => write!(f, "cannot read {}: {source}", path.display()),
            Error::Json { line, source } => write!(f, "line {line}: {source}"),
            Error::Field { line, name } => write!(f, "line {line}: missing or invalid `{name}`"),
            Error::Usage(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            Error::Json { source, .. } => Some(source),
            Error::Field { .. } | Error::Usage(_) => None,
        }
    }
}

impl Case {
    /// Parses one JSON line; `number` is the 1-based line number for error messages.
    pub fn parse(line: &str, number: usize) -> Result<Case, Error> {
        let value: Value = serde_json::from_str(line).map_err(|source| Error::Json {
            line: number,
            source,
        })?;
        let field = |name: &'static str| {
            value
                .get(name)
                .cloned()
                .ok_or(Error::Field { line: number, name })
        };
        let text = |name: &'static str| {
            field(name)?
                .as_str()
                .map(str::to_owned)
                .ok_or(Error::Field { line: number, name })
        };
        let optional = |name: &str| value.get(name).and_then(Value::as_str).map(str::to_owned);
        Ok(Case {
            id: text("id")?,
            test: text("test")?,
            op: text("op")?,
            input: field("input")?,
            read: optional("read"),
            write: optional("write"),
            opts: field("opts")?,
            expect: field("expect")?,
        })
    }
}

/// Loads every case from a JSONL file.
pub fn load(path: &Path) -> Result<Vec<Case>, Error> {
    let text = fs::read_to_string(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })?;
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| Case::parse(line, index + 1))
        .collect()
}

/// Runs one case through ferrosql. Ops without an implementation return `NotImplemented`.
/// Error and warning expectations are not implemented, so that failing to parse never passes.
pub fn run(case: &Case) -> Outcome {
    let wired = matches!(
        case.op.as_str(),
        "validate_identity" | "validate_all" | "validate" | "parse_one" | "transpile"
    );
    let (Some(input), Some(want), true, None) = (
        case.input.as_str(),
        case.expect.get("sql").and_then(Value::as_str),
        wired,
        case.expect.get("warning"),
    ) else {
        return Outcome::NotImplemented;
    };
    let name = |dialect: &Option<String>| {
        let text = dialect.as_deref().unwrap_or("");
        text.split(',').next().unwrap_or(text).to_owned()
    };
    let read = name(&case.read);
    let write = if case.write.is_some() {
        name(&case.write)
    } else if case.op == "parse_one" {
        read.clone()
    } else {
        String::new()
    };
    match std::panic::catch_unwind(|| ferrosql::transpile::transpile(input, &read, &write)) {
        Ok(Ok(out)) if out.join("; ") == want => Outcome::Pass,
        Ok(Ok(out)) => Outcome::Fail(out.join("; ")),
        Ok(Err(error)) => Outcome::Fail(format!("error: {error}")),
        Err(_) => Outcome::Fail("panic".to_owned()),
    }
}

/// `tests.dialects.test_athena.TestAthena.test_athena` -> `tests.dialects.test_athena`.
pub fn module_of(test: &str) -> &str {
    test.rsplitn(3, '.').nth(2).unwrap_or(test)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Tally {
    pub pass: usize,
    pub total: usize,
}

impl Tally {
    fn record(&mut self, passed: bool) {
        self.total += 1;
        self.pass += usize::from(passed);
    }

    pub fn percent(self) -> f64 {
        if self.total == 0 {
            return 0.0;
        }
        100.0 * self.pass as f64 / self.total as f64
    }
}

#[derive(Debug, Default)]
pub struct Report {
    /// Ids of every case that passed.
    pub passing: BTreeSet<String>,
    pub by_op: BTreeMap<String, Tally>,
    pub by_module: BTreeMap<String, Tally>,
    pub by_dialect: BTreeMap<String, Tally>,
}

/// Runs every case and tallies the outcomes by op, test module and dialect (the `read` dialect).
pub fn score(cases: &[Case]) -> Report {
    let mut report = Report::default();
    for case in cases {
        let passed = run(case) == Outcome::Pass;
        report
            .by_op
            .entry(case.op.clone())
            .or_default()
            .record(passed);
        report
            .by_module
            .entry(module_of(&case.test).to_owned())
            .or_default()
            .record(passed);
        let dialect = case.read.as_deref().unwrap_or("(none)");
        report
            .by_dialect
            .entry(dialect.to_owned())
            .or_default()
            .record(passed);
        if passed {
            report.passing.insert(case.id.clone());
        }
    }
    report
}

/// Reads `passing.txt` (one id per line). A missing file means no ids are listed yet.
pub fn load_passing(path: &Path) -> Result<BTreeSet<String>, Error> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text
            .lines()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect()),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(source) => Err(Error::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

pub fn save_passing(path: &Path, ids: &BTreeSet<String>) -> Result<(), Error> {
    let mut text = String::new();
    for id in ids {
        text.push_str(id);
        text.push('\n');
    }
    fs::write(path, text).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Listed ids that do not pass now. Includes ids that are no longer in the cases.
pub fn regressions(listed: &BTreeSet<String>, passing: &BTreeSet<String>) -> Vec<String> {
    listed.difference(passing).cloned().collect()
}

/// The listed ids plus every id that passes now. Never removes an id.
pub fn updated(listed: &BTreeSet<String>, passing: &BTreeSet<String>) -> BTreeSet<String> {
    listed.union(passing).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &str = r#"{"id":"tests.a.TestA.test_b:1","test":"tests.a.TestA.test_b","op":"parse_one","input":"SELECT 1","read":null,"write":null,"opts":{},"expect":{"sql":"SELECT 1"}}"#;

    fn ids(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_a_recorded_line() {
        let case = Case::parse(LINE, 1).unwrap();
        assert_eq!(case.id, "tests.a.TestA.test_b:1");
        assert_eq!(case.op, "parse_one");
        assert_eq!(case.read, None);
        assert_eq!(case.expect["sql"], "SELECT 1");
    }

    #[test]
    fn missing_field_names_the_line() {
        let err =
            Case::parse(r#"{"id":"x","test":"t","op":"parse_one","input":""}"#, 7).unwrap_err();
        assert!(err.to_string().contains("line 7"));
        assert!(err.to_string().contains("`opts`"));
    }

    #[test]
    fn unimplemented_ops_are_not_passes() {
        let mut case = Case::parse(LINE, 1).unwrap();
        case.op = "check_file".to_owned();
        assert_eq!(run(&case), Outcome::NotImplemented);
        let report = score(&[case]);
        assert_eq!(report.by_op["check_file"], Tally { pass: 0, total: 1 });
        assert!(report.passing.is_empty());
    }

    #[test]
    fn module_drops_class_and_method() {
        assert_eq!(
            module_of("tests.dialects.test_athena.TestAthena.test_athena"),
            "tests.dialects.test_athena"
        );
    }

    #[test]
    fn ratchet_reports_regressions_and_never_removes() {
        let listed = ids(&["a", "b"]);
        let passing = ids(&["b", "c"]);
        assert_eq!(regressions(&listed, &passing), vec!["a".to_owned()]);
        assert_eq!(updated(&listed, &passing), ids(&["a", "b", "c"]));
    }
}
