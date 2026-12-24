//! Scores ferrosql against the cases recorded from sqlglot's own test suite.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

mod ops;
use sha2::{Digest, Sha256};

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
    /// Serialized input expression, when the test passed a tree that `input` cannot express.
    pub input_tree: Option<Value>,
    /// Process state the test had patched, which running the case needs too.
    pub env: Option<String>,
}

/// Result of running one case through ferrosql.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail(String),
    /// The port stopped at this place of sqlglot, which it does not have yet. Counted as a fail.
    NotPorted(String),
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
    Duplicate {
        line: usize,
        id: String,
    },
    /// A conformance file differs from what `manifest.json` pins.
    Manifest(String),
    Usage(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { path, source } => write!(f, "cannot read {}: {source}", path.display()),
            Error::Json { line, source } => write!(f, "line {line}: {source}"),
            Error::Field { line, name } => write!(f, "line {line}: missing or invalid `{name}`"),
            Error::Duplicate { line, id } => write!(f, "line {line}: duplicate id `{id}`"),
            Error::Manifest(message) => write!(f, "manifest.json: {message}"),
            Error::Usage(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            Error::Json { source, .. } => Some(source),
            Error::Field { .. }
            | Error::Duplicate { .. }
            | Error::Manifest(_)
            | Error::Usage(_) => None,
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
        // Absent and `null` mean none; any other non-string is a broken case.
        let optional = |name: &'static str| match value.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(found)) => Ok(Some(found.clone())),
            Some(_) => Err(Error::Field { line: number, name }),
        };
        Ok(Case {
            id: text("id")?,
            test: text("test")?,
            op: text("op")?,
            input: field("input")?,
            read: optional("read")?,
            write: optional("write")?,
            opts: field("opts")?,
            expect: field("expect")?,
            input_tree: value.get("input_tree").cloned(),
            env: optional("env")?,
        })
    }
}

fn read(path: &Path) -> Result<String, Error> {
    fs::read_to_string(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Loads every case from a JSONL file.
pub fn load(path: &Path) -> Result<Vec<Case>, Error> {
    parse_cases(&read(path)?)
}

fn parse_cases(text: &str) -> Result<Vec<Case>, Error> {
    let mut seen = HashSet::new();
    let mut cases = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let case = Case::parse(line, index + 1)?;
        if !seen.insert(case.id.clone()) {
            return Err(Error::Duplicate {
                line: index + 1,
                id: case.id,
            });
        }
        cases.push(case);
    }
    Ok(cases)
}

fn sha256(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Loads the cases from a conformance directory, checking `cases.jsonl` and
/// `uncaptured.json` against the counts and hashes pinned in `manifest.json`.
pub fn load_pinned(dir: &Path) -> Result<Vec<Case>, Error> {
    let manifest: Value = serde_json::from_str(&read(&dir.join("manifest.json"))?)
        .map_err(|err| Error::Manifest(err.to_string()))?;
    let pinned = |name: &str, text: &str| {
        let key = format!("{name}_sha256");
        if manifest[&key].as_str() == Some(sha256(text).as_str()) {
            Ok(())
        } else {
            Err(Error::Manifest(format!("`{key}` does not match the file")))
        }
    };
    let text = read(&dir.join("cases.jsonl"))?;
    pinned("cases", &text)?;
    pinned("uncaptured", &read(&dir.join("uncaptured.json"))?)?;
    let cases = parse_cases(&text)?;
    if manifest["cases"].as_u64() != u64::try_from(cases.len()).ok() {
        return Err(Error::Manifest(format!(
            "`cases` does not match the {} cases in the file",
            cases.len()
        )));
    }
    Ok(cases)
}

/// The ops the port in `ferrosql-core` is scored on.
pub const PORT_OPS: [&str; 19] = [
    "lineage",
    "annotate_types",
    "schema",
    "tokenize",
    "serde",
    "jsonpath",
    "parse_one",
    "validate_identity",
    "validate_all",
    "transpile",
    "check_file",
    "diff",
    "generate",
    "parse",
    "validate",
    "validate_transpile",
    "assert_duckdb_sql",
    "anonymize",
    "anonymize_render",
];

/// Runs one case through the port in `ferrosql-core` alone.
pub fn run_port(case: &Case) -> Outcome {
    match case.op.as_str() {
        "tokenize" => ops::tokens::run(case),
        "serde" => ops::serde::run(case),
        "jsonpath" => ops::analysis::run(case),
        "check_file" => ops::port_optimizer::run(case),
        "annotate_types" => ops::annotate::run(case),
        "schema" => ops::schema::run(case),
        "lineage" => ops::lineage::run(case),
        "diff" => ops::diff::run(case),
        "execute" => ops::executor::run(case),
        "generate" | "parse" | "validate" | "validate_transpile" | "assert_duckdb_sql"
        | "anonymize" | "anonymize_render" => ops::leaf::run(case),
        "parse_one" | "validate_identity" | "validate_all" | "transpile" => ops::core::run(case),
        _ => Outcome::NotImplemented,
    }
}

/// Runs one case through ferrosql. Ops without an implementation return `NotImplemented`.
/// Error and warning expectations are not implemented, so that failing to parse never passes.
#[cfg(feature = "engine")]
pub fn run(case: &Case) -> Outcome {
    match case.op.as_str() {
        "tokenize" => return ops::tokens::run(case),
        "check_file" | "annotate_types" => return ops::optimizer::run(case),
        "serde" => return ops::serde::run(case),
        "jsonpath" | "lineage" | "schema" => return ops::analysis::run(case),
        "diff" => return ops::diff::run(case),
        _ => {}
    }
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
    /// For each place the port lacks, the cases that stopped there first.
    pub blocked: BTreeMap<String, usize>,
}

/// Runs every case and tallies the outcomes by op, test module and dialect (the `read` dialect).
#[cfg(feature = "engine")]
pub fn score(cases: &[Case]) -> Report {
    score_with(cases, run)
}

/// As [`score`], through another runner.
pub fn score_with(cases: &[Case], run: impl Fn(&Case) -> Outcome) -> Report {
    let mut report = Report::default();
    for case in cases {
        let outcome = run(case);
        let passed = outcome == Outcome::Pass;
        if let Outcome::NotPorted(place) = outcome {
            *report.blocked.entry(place).or_default() += 1;
        }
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

/// `blocked` with the most cases first, ties by name.
pub fn ranked(blocked: &BTreeMap<String, usize>) -> Vec<(&str, usize)> {
    let mut ranked: Vec<_> = blocked.iter().map(|(at, n)| (at.as_str(), *n)).collect();
    ranked.sort_by_key(|&(_, cases)| std::cmp::Reverse(cases));
    ranked
}

/// Reads `passing.txt` (one id per line). A missing file is an error: it would
/// switch the ratchet off.
pub fn load_passing(path: &Path) -> Result<BTreeSet<String>, Error> {
    Ok(read(path)?
        .lines()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect())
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

    #[cfg(feature = "engine")]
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
    fn non_string_dialect_is_rejected() {
        let line = LINE.replace(r#""read":null"#, r#""read":1"#);
        let err = Case::parse(&line, 1).unwrap_err();
        assert!(err.to_string().contains("`read`"));
    }

    #[test]
    fn duplicate_ids_are_rejected() {
        let err = parse_cases(&format!("{LINE}\n{LINE}\n")).unwrap_err();
        assert!(err.to_string().contains("line 2: duplicate id"));
    }

    #[test]
    fn a_missing_ratchet_file_is_an_error() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("no-such-passing.txt");
        assert!(matches!(load_passing(&path), Err(Error::Io { .. })));
    }

    // `cases.jsonl` is not committed, so this pins a directory of its own.
    #[test]
    fn a_pinned_directory_rejects_any_change() {
        let dir = std::env::temp_dir().join(format!("ferrosql-pinned-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, text: &str| fs::write(dir.join(name), text).unwrap();
        let manifest = |count: usize| {
            format!(
                r#"{{"cases":{count},"cases_sha256":"{}","uncaptured_sha256":"{}"}}"#,
                sha256(LINE),
                sha256("{}")
            )
        };
        write("cases.jsonl", LINE);
        write("uncaptured.json", "{}");
        write("manifest.json", &manifest(1));
        assert_eq!(load_pinned(&dir).unwrap().len(), 1);
        write("manifest.json", &manifest(2));
        assert!(
            load_pinned(&dir)
                .unwrap_err()
                .to_string()
                .contains("`cases`")
        );
        write("manifest.json", &manifest(1));
        write("cases.jsonl", "");
        let err = load_pinned(&dir).unwrap_err().to_string();
        assert!(err.contains("`cases_sha256`"));
        fs::remove_dir_all(&dir).unwrap();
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
