//! Where `Compact` answers, it answers what the normal way does.

use ferrosql_core::batch::parallel;
use ferrosql_core::compact::Compact;
use ferrosql_core::dialects::Dialect;
use ferrosql_core::log;

const PAIRS: [(&str, &str); 4] = [
    ("duckdb", "databricks"),
    ("databricks", "duckdb"),
    ("duckdb", "duckdb"),
    ("databricks", "databricks"),
];
/// Joined with spaces at random after `SELECT`.
const PIECES: &[&str] = &[
    "a",
    "b",
    "t.c",
    "x.y.z",
    "\"q\"",
    "`q`",
    "1",
    "2.5",
    "'s'",
    "''",
    "'it''s'",
    "'\\'",
    "*",
    "t.*",
    ",",
    ",",
    ",",
    "(",
    ")",
    "(",
    ")",
    "+",
    "-",
    "*",
    "/",
    "=",
    "<>",
    "!=",
    "<",
    ">=",
    "AND",
    "OR",
    "NOT",
    "IS NULL",
    "IS NOT NULL",
    "LIKE 'x%'",
    "NOT LIKE",
    "IN (1, 2)",
    "NOT IN (SELECT a FROM t)",
    "BETWEEN 1 AND 2",
    "NOT BETWEEN",
    "AS",
    "AS x",
    "x",
    "date",
    "DATE '2020-01-01'",
    "year",
    "INTERVAL '1' DAY",
    "INTERVAL 'a' MONTH",
    "count(*)",
    "avg(a)",
    "avg(t.a)",
    "AVG(DISTINCT a)",
    "sum(a + 1)",
    "min(a, b)",
    "coalesce(a, b)",
    "substring(a from 1 for 2)",
    "abs(-1)",
    "sum",
    "extract(year from a)",
    "CAST(a AS INT)",
    "CAST('x' AS DATE)",
    "cast(a as decimal(10, 2))",
    "CASE WHEN a THEN b END",
    "CASE a WHEN 1 THEN 2 ELSE 3 END",
    "EXISTS (SELECT 1 FROM t)",
    "(SELECT a FROM t)",
    "FROM t",
    "FROM t AS u",
    "FROM a.b u, c",
    "JOIN u ON a = b",
    "CROSS JOIN v",
    "LEFT JOIN u ON",
    "left outer join u on a",
    "WHERE",
    "WHERE a = 1",
    "GROUP BY a",
    "GROUP BY 1, b",
    "HAVING",
    "ORDER BY a",
    "ORDER BY 1 DESC, b ASC",
    "LIMIT 1",
    "LIMIT 5 OFFSET 2",
    "DISTINCT",
    "name",
    "value",
    "filter",
    "first",
    "format",
    "left",
    "null",
    "true",
    "all",
    "any",
    "row",
    "-- c\n",
];

/// How many of `sqls` the compact way answers; panics where the answer differs.
fn check(read: &str, write: &str, sqls: &[String]) -> usize {
    let (read, write) = (
        Dialect::get_or_raise(read).unwrap(),
        Dialect::get_or_raise(write).unwrap(),
    );
    let compact = Compact::new(&read, &write).unwrap();
    let found = parallel(sqls, 0, |sql| {
        let short = compact.transpile(sql)?;
        log::take();
        let normal = read
            .parse(sql, Default::default())
            .and_then(|(mut ast, roots)| write.generate_all(&mut ast, &roots, &Default::default()));
        let quiet = log::take().is_empty();
        let same = quiet
            && normal
                .as_ref()
                .is_ok_and(|normal| *normal == [short.clone()]);
        Some(if same {
            None
        } else {
            Some(format!("{sql}\n  {normal:?} {quiet}\n  {short}"))
        })
    });
    let answered = found.iter().flatten().count();
    let wrong: Vec<_> = found.into_iter().flatten().flatten().collect();
    let shown = wrong[..wrong.len().min(25)].join("\n");
    assert!(
        wrong.is_empty(),
        "{} of {answered} wrong\n{shown}",
        wrong.len()
    );
    answered
}

#[test]
fn random_queries_are_written_as_the_normal_way_does() {
    let mut seed = 7_u64;
    let mut pick = |count: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) as usize % count
    };
    let sqls: Vec<String> = (0..300_000)
        .map(|_| {
            let count = 1 + pick(8);
            let mut pieces =
                || -> Vec<&str> { (0..count).map(|_| PIECES[pick(PIECES.len())]).collect() };
            let (before, after) = (pieces().join(" "), pieces().join(" "));
            format!("SELECT a, {before} FROM t {after}")
        })
        .chain(
            (0..100).map(|n| format!("SELECT a FROM t WHERE {}a{}", "(".repeat(n), ")".repeat(n))),
        )
        .collect();
    for (read, write) in PAIRS {
        let answered = check(read, write, &sqls);
        assert!(answered > 100, "{read} {write} {answered}");
    }
}

#[test]
fn other_dialects_and_settings_take_the_normal_way() {
    let get = |name| Dialect::get_or_raise(name).unwrap();
    for name in [
        "bigquery",
        "",
        "duckdb, version=1.0",
        "databricks, normalization_strategy=uppercase",
    ] {
        assert!(
            Compact::new(&get(name), &get("databricks")).is_none(),
            "{name}"
        );
        assert!(Compact::new(&get("duckdb"), &get(name)).is_none(), "{name}");
    }
}

/// `$FERROSQL_CORPUS`: a directory of files of statements ended by NUL.
#[test]
#[ignore = "needs a corpus"]
fn a_corpus_is_written_as_the_normal_way_does() {
    for file in std::fs::read_dir(std::env::var("FERROSQL_CORPUS").unwrap()).unwrap() {
        let path = file.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let sqls: Vec<String> = text.split_terminator('\0').map(str::to_owned).collect();
        for (read, write) in PAIRS {
            let answered = check(read, write, &sqls);
            println!("{path:?} {read}->{write}: {answered} of {}", sqls.len());
        }
    }
}
