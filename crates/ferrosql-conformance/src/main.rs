//! Prints ferrosql's conformance pass counts and enforces the ratchet in `conformance/passing.txt`.
//! `--core`, or a build with `--no-default-features`, scores the port in ferrosql-core instead,
//! against `conformance/passing_port.txt`.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;

use ferrosql_conformance::{
    Case, Error, Outcome, PORT_OPS, Report, Tally, load_passing, load_pinned, ranked, regressions,
    run_port, save_passing, score_with, updated,
};

const CONFORMANCE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../conformance");

/// What is scored: the runner and the ratchet file it has to keep passing.
type Target = (fn(&Case) -> Outcome, &'static str);

const PORT: Target = (run_port, "passing_port.txt");

/// Listed ids that only some machines record. Absent from a recording they are reported and
/// skipped; recorded and failing they are regressions like any other.
const MACHINE_DEPENDENT: &[&str] =
    &["tests.test_optimizer.TestOptimizer.test_simplify:d105da43643c"];

/// The engine, unless the port is asked for.
#[cfg(feature = "engine")]
fn target(port: bool) -> Target {
    match port {
        true => PORT,
        false => (ferrosql_conformance::run, "passing.txt"),
    }
}

#[cfg(not(feature = "engine"))]
fn target(_port: bool) -> Target {
    PORT
}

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
    let mut blocked = 30;
    let mut core = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--update" => update = true,
            "--core" => core = true,
            "--dialect" => dialect = args.next(),
            "--failures" => failures = args.next().and_then(|n| n.parse().ok()).unwrap_or(20),
            "--blocked" => blocked = args.next().and_then(|n| n.parse().ok()).unwrap_or(blocked),
            other => {
                return Err(Error::Usage(format!(
                    "unknown argument `{other}`; usage: ferrosql-conformance [--core] [--update] [--blocked N] [--dialect NAME [--failures N]]"
                )));
            }
        }
    }

    let port = core || cfg!(not(feature = "engine"));
    let (run, ratchet) = target(port);
    let mut cases = load_pinned(Path::new(CONFORMANCE))?;
    load_executor(&mut cases)?;
    if port {
        // the outcome says so; the message and backtrace would drown the report
        std::panic::set_hook(Box::new(|_| {}));
    }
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
        if port {
            cases.retain(|case| PORT_OPS.contains(&case.op.as_str()));
        }
        print_failures(&cases, failures, blocked, run);
        return Ok(true);
    }
    let report = score_with(&cases, run);
    print_report(&report, cases.len());
    print_blocked(&report.blocked, blocked);

    let passing_path = Path::new(CONFORMANCE).join(ratchet);
    let listed = load_passing(&passing_path)?;
    let (absent, regressed): (Vec<_>, Vec<_>) = regressions(&listed, &report.passing)
        .into_iter()
        .partition(|id| {
            MACHINE_DEPENDENT.contains(&id.as_str()) && !cases.iter().any(|case| &case.id == id)
        });
    for id in &absent {
        println!("\nRatchet: skipped, this machine does not record it: {id}");
    }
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
        save_passing(&passing_path, &updated(&listed, &report.passing))?;
        println!("\nAdded {newly} newly passing id(s) to conformance/{ratchet}");
    } else if newly > 0 {
        println!("\n{newly} passing id(s) not yet listed; run with --update to add them");
    }
    println!(
        "Ratchet: all {} listed id(s) still pass",
        listed.len() - absent.len()
    );
    Ok(true)
}

/// The `execute` cases. `FERROSQL_TPC=1` adds the TPC ones, which are recorded locally, too large
/// to commit and too slow for a debug build.
fn load_executor(cases: &mut Vec<Case>) -> Result<(), Error> {
    let tpc = std::env::var_os("FERROSQL_TPC").map(|_| "executor_tpc.jsonl");
    for name in ["executor.jsonl"].into_iter().chain(tpc) {
        cases.extend(ferrosql_conformance::load(
            &Path::new(CONFORMANCE).join(name),
        )?);
    }
    Ok(())
}

fn print_failures(cases: &[Case], limit: usize, blocked: usize, run: impl Fn(&Case) -> Outcome) {
    let mut passed = 0;
    let mut shown = 0;
    let mut places = BTreeMap::new();
    for case in cases {
        let got = match run(case) {
            Outcome::Pass => {
                passed += 1;
                continue;
            }
            Outcome::Fail(got) => got,
            Outcome::NotPorted(place) => {
                let got = format!("not ported: {place}");
                *places.entry(place).or_default() += 1;
                got
            }
            Outcome::NotImplemented => continue,
        };
        if shown < limit {
            shown += 1;
            println!(
                "{}: {} -> {}\n  in   {}\n  want {}\n  got  {got}",
                case.id,
                case.read.as_deref().unwrap_or(""),
                case.write.as_deref().unwrap_or(""),
                case.input,
                case.expect
            );
        }
    }
    println!("{passed}/{} pass", cases.len());
    print_blocked(&places, blocked);
}

/// The places the port lacks, by the number of cases which stopped there first.
fn print_blocked(places: &BTreeMap<String, usize>, limit: usize) {
    if places.is_empty() {
        return;
    }
    let ranked = ranked(places);
    println!(
        "\nNot ported, by cases blocked ({} places; --blocked N shows more)",
        ranked.len()
    );
    for (place, cases) in ranked.into_iter().take(limit) {
        println!("  {cases:>6}  {place}");
    }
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
