//! Prints ferrosql's conformance pass counts and enforces the ratchet in `conformance/passing.txt`.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;

use ferrosql_conformance::{
    Case, Error, Outcome, Report, Tally, load_passing, load_pinned, regressions, run, run_core,
    save_passing, score, score_with, updated,
};

const CONFORMANCE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../conformance");
const PASSING: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../conformance/passing.txt");
const CORE_OPS: [&str; 4] = [
    "parse_one",
    "validate_identity",
    "validate_all",
    "transpile",
];
const PASSING_LABEL: &str = "conformance/passing.txt";

fn main() -> ExitCode {
    // parsing recurses once per nesting level
    let worker = std::thread::Builder::new().stack_size(256 << 20).spawn(cli);
    let Ok(Ok(result)) = worker.map(|worker| worker.join()) else {
        eprintln!("ferrosql-conformance: the run did not finish");
        return ExitCode::from(2);
    };
    match result {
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
    let mut core = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--update" => update = true,
            "--core" => core = true,
            "--dialect" => dialect = args.next(),
            "--failures" => failures = args.next().and_then(|n| n.parse().ok()).unwrap_or(20),
            other => {
                return Err(Error::Usage(format!(
                    "unknown argument `{other}`; usage: ferrosql-conformance [--update | --core] [--dialect NAME [--failures N]]"
                )));
            }
        }
    }

    let mut cases = load_pinned(Path::new(CONFORMANCE))?;
    if let Some(name) = &dialect {
        // A focused view for one dialect: no ratchet.
        // `base` is the dialect the cases record as none, `all` every case
        cases.retain(|case| match name.as_str() {
            "all" => true,
            "base" => case.read.as_deref().unwrap_or("").is_empty(),
            name => [&case.read, &case.write]
                .iter()
                .any(|d| d.as_deref() == Some(name)),
        });
        if core {
            std::panic::set_hook(Box::new(|_| {}));
            cases.retain(|case| CORE_OPS.contains(&case.op.as_str()));
        }
        match core {
            true => print_failures(&cases, failures, run_core),
            false => print_failures(&cases, failures, run),
        }
        return Ok(true);
    }
    if core {
        // The port in ferrosql-core has no ratchet yet.
        std::panic::set_hook(Box::new(|_| {}));
        cases.retain(|case| CORE_OPS.contains(&case.op.as_str()));
        print_report(&score_with(&cases, run_core), cases.len());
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

fn print_failures(cases: &[Case], limit: usize, run: impl Fn(&Case) -> Outcome) {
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
