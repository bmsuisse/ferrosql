//! Prints ferrosql's conformance pass counts and enforces the ratchet in `conformance/passing.txt`.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;

use ferrosql_conformance::{
    Case, Error, Outcome, Report, Tally, load_passing, load_pinned, regressions, run, save_passing,
    score, updated,
};

const CONFORMANCE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../conformance");
const PASSING: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../conformance/passing.txt");
const PASSING_LABEL: &str = "conformance/passing.txt";

fn main() -> ExitCode {
    match cli() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(err) => {
            eprintln!("ferrosql-conformance: {err}");
            ExitCode::from(2)
        }
    }
}

/// Returns `Ok(false)` when a listed id no longer passes.
fn cli() -> Result<bool, Error> {
    let mut update = false;
    let mut dialect = None;
    let mut failures = 0;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--update" => update = true,
            "--dialect" => dialect = args.next(),
            "--failures" => failures = args.next().and_then(|n| n.parse().ok()).unwrap_or(20),
            other => {
                return Err(Error::Usage(format!(
                    "unknown argument `{other}`; usage: ferrosql-conformance [--update] [--dialect NAME [--failures N]]"
                )));
            }
        }
    }

    let mut cases = load_pinned(Path::new(CONFORMANCE))?;
    if let Some(name) = &dialect {
        // A focused view for one dialect: no ratchet.
        cases.retain(|case| [&case.read, &case.write].contains(&&Some(name.clone())));
        print_failures(&cases, failures);
        return Ok(true);
    }
    let report = score(&cases);
    print_report(&report, cases.len());

    let passing_path = Path::new(PASSING);
    let listed = load_passing(passing_path)?;
    let regressed = regressions(&listed, &report.passing);
    if !regressed.is_empty() {
        println!(
            "\nRatchet: {} listed id(s) no longer pass:",
            regressed.len()
        );
        for id in &regressed {
            println!("  {id}");
        }
        return Ok(false);
    }

    let newly = report.passing.difference(&listed).count();
    if update {
        save_passing(passing_path, &updated(&listed, &report.passing))?;
        println!("\nAdded {newly} newly passing id(s) to {PASSING_LABEL}");
    } else if newly > 0 {
        println!("\n{newly} passing id(s) not yet listed; run with --update to add them");
    }
    println!("Ratchet: all {} listed id(s) still pass", listed.len());
    Ok(true)
}

fn print_failures(cases: &[Case], limit: usize) {
    let mut passed = 0;
    let mut shown = 0;
    for case in cases {
        match run(case) {
            Outcome::Pass => passed += 1,
            Outcome::Fail(got) if shown < limit => {
                shown += 1;
                println!(
                    "{} -> {}\n  in   {}\n  want {}\n  got  {got}",
                    case.read.as_deref().unwrap_or(""),
                    case.write.as_deref().unwrap_or(""),
                    case.input,
                    case.expect
                );
            }
            Outcome::Fail(_) | Outcome::NotImplemented => {}
        }
    }
    println!("{passed}/{} pass", cases.len());
}

fn print_report(report: &Report, total: usize) {
    let passed = report.passing.len();
    let overall = Tally {
        pass: passed,
        total,
    };
    println!(
        "ferrosql conformance: {passed}/{total} pass ({:.2}%)",
        overall.percent()
    );
    print_table("By op", &report.by_op);
    print_table("By test module", &report.by_module);
    print_table("By dialect (read)", &report.by_dialect);
}

fn print_table(title: &str, rows: &BTreeMap<String, Tally>) {
    println!("\n{title}");
    let width = rows.keys().map(String::len).max().unwrap_or(0).max(8);
    for (name, tally) in rows {
        println!(
            "  {name:<width$}  {:>7}/{:<7} {:>7.2}%",
            tally.pass,
            tally.total,
            tally.percent()
        );
    }
}
