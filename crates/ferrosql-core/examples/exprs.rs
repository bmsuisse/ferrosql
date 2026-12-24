//! Replays expression cases from stdin, one result per line: `tools/gen_expr_cases.py`.

#[path = "../tests/expr_replay/mod.rs"]
mod expr_replay;

use std::io::{self, BufRead, Write};

fn main() -> io::Result<()> {
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        writeln!(out, "{}", expr_replay::replay(&line?))?;
    }
    Ok(())
}
