//! `Transpiler::reusing` answers exactly what a plain `Transpiler` does.

use ferrosql_core::batch::{Transpiler, parallel};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::generator::GeneratorOptions;

const SQLS: &[&str] = &[
    "SELECT a, 'x' AS b FROM t WHERE c = 'abc' AND d > 100 AND e < 2.5 LIMIT 10",
    "SELECT DATE_FORMAT(a, 'yyyy-MM-dd'), a + INTERVAL '7' DAY FROM t ORDER BY 2, 3",
    "SELECT CAST(a AS DECIMAL(10, 2)), x[3], SUBSTRING(a, 2, 4), LEFT(b, 12) FROM t",
    "SELECT * FROM t WHERE a IN ('p', 'q', 'p', 'r') OR a = 'p' OR b IN (5, 6, 5)",
    "SELECT IF(a = 'x', 'x', 'y'), COALESCE(a, 'x'), NULLIF(b, 22), 22 % 7 FROM t -- don't 'x'",
    "SELECT CASE WHEN a LIKE 'ab%' THEN 'é' WHEN b = 'über' THEN 'c' ELSE 'd' END, 'e' 'f' FROM t",
    "INSERT INTO t VALUES (15, 'a', 2.25), (16, 'b', 3.25), (15, 'a', 2.25)",
    "SET x = 'abc'; SELECT /* 'k' 55 */ JSON_EXTRACT(a, '$.b[3]'), a:b.c FROM t",
    "SELECT 'it''s', x'AB12', 1e5, 0x1F, .5, 5., t1.c2, \"it's\", :1, $2 FROM t",
    "SELECT DATEADD(DAY, 3, a), DATE_TRUNC('month', a), a AT TIME ZONE 'UTC', REPEAT('a', 3) FROM t",
];
const WRITES: &[&str] = &[
    "duckdb",
    "databricks",
    "postgres",
    "tsql",
    "snowflake",
    "bigquery",
];
const TEXTS: &[&str] = &[
    "a",
    "b",
    "abc",
    "Abc D",
    "day",
    "MONTH",
    "UTC",
    "2024-01-31",
    "%Y-%m-%d",
    "yyyy-MM-dd",
    "1",
    "0",
    "10",
    "a%",
    "x.y",
    "12:30:00",
    "",
    "it''s",
    "g",
    "i",
    "a\nb",
    "é",
    "7 days",
    " pad ",
    "a--b",
    "/x/",
    "no",
    "true",
    "null",
    "NaN",
    "a long literal that goes past inline storage",
];
const NUMBERS: &[&str] = &[
    "0",
    "1",
    "2",
    "3",
    "7",
    "9",
    "10",
    "12",
    "100",
    "255",
    "1024",
    "2024",
    "99999",
    "3000000000",
    "123456789012345678",
    "0.5",
    "1.0",
    "1.50",
    "2.25",
    "100.0",
    "007",
];

/// `sql` with every literal, or what looks like one, replaced at random.
fn vary(sql: &str, seed: &mut u64) -> String {
    let mut pick = |from: &[&'static str]| {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        from[(*seed >> 20) as usize % from.len()]
    };
    let mut out = String::new();
    let mut chars = sql.chars().peekable();
    let mut before = ' ';
    while let Some(c) = chars.next() {
        if c == '\'' {
            let text: String = chars.by_ref().take_while(|&c| c != '\'').collect();
            let text = if pick(&["keep", "", ""]).is_empty() {
                pick(TEXTS)
            } else {
                &text
            };
            out.extend(["'", text, "'"]);
        } else if c.is_ascii_digit() && !before.is_alphanumeric() && before != '_' {
            let mut text = String::from(c);
            while let Some(digit) = chars.next_if(|c| c.is_ascii_digit() || *c == '.') {
                text.push(digit);
            }
            out.push_str(if pick(&["keep", "", ""]).is_empty() {
                pick(NUMBERS)
            } else {
                &text
            });
        } else {
            out.push(c);
        }
        before = c;
    }
    out
}

fn transpiler(read: &str, write: &str, pretty: bool) -> Transpiler {
    let mut options = GeneratorOptions::default();
    options.pretty = pretty;
    let (read, write) = (
        Dialect::get_or_raise(read).unwrap(),
        Dialect::get_or_raise(write).unwrap(),
    );
    Transpiler::new(read, write, Default::default(), options, 0).unwrap()
}

fn differences(read: &str, sqls: &[String], variants: usize) -> Vec<String> {
    let mut found = Vec::new();
    for write in WRITES.iter().copied().chain([read]) {
        for pretty in [false, true] {
            let plain = transpiler(read, write, pretty);
            let reusing = transpiler(read, write, pretty).reusing(1 << 20);
            let one = |(at, sql): &(usize, &String)| {
                let mut seed = 0x9E37_79B9 + *at as u64;
                let mut wrong = Vec::new();
                for variant in 0..variants {
                    let sql = match variant {
                        0 => (*sql).clone(),
                        _ => vary(sql, &mut seed),
                    };
                    let (expected, got) = (plain.transpile(&sql), reusing.transpile(&sql));
                    if format!("{expected:?}") != format!("{got:?}") {
                        wrong.push(format!(
                            "{read}->{write} {pretty} {sql}\n  {expected:?}\n  {got:?}"
                        ));
                    }
                }
                wrong
            };
            let numbered: Vec<_> = sqls.iter().enumerate().collect();
            found.extend(parallel(&numbered, 0, one).into_iter().flatten());
        }
    }
    found
}

#[test]
fn equals_a_plain_run_whatever_the_literals() {
    let sqls: Vec<String> = SQLS.iter().map(|sql| (*sql).to_owned()).collect();
    for read in ["", "duckdb", "databricks", "tsql", "bigquery", "mysql"] {
        assert_eq!(differences(read, &sqls, 60), [""; 0]);
    }
}

/// `$FERROSQL_CORPUS`: a directory of `<dialect>.txt`, statements ended by NUL.
#[test]
#[ignore = "needs a corpus"]
fn equals_a_plain_run_on_a_corpus() {
    let mut wrong = 0;
    for file in std::fs::read_dir(std::env::var("FERROSQL_CORPUS").unwrap()).unwrap() {
        let path = file.unwrap().path();
        let read = path.file_stem().unwrap().to_str().unwrap().to_owned();
        let text = std::fs::read_to_string(&path).unwrap();
        let sqls: Vec<String> = text.split_terminator('\0').map(str::to_owned).collect();
        let found = differences(if read == "base" { "" } else { &read }, &sqls, 8);
        println!(
            "{read}: {} statements, {} differences",
            sqls.len(),
            found.len()
        );
        for difference in found.iter().take(15) {
            println!("{difference}");
        }
        wrong += found.len();
    }
    assert_eq!(wrong, 0);
}
