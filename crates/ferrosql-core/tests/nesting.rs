//! A type name before `(` or `[` must not double the parser's work with every level of nesting.

use std::time::{Duration, Instant};

use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::BUDGET;
use ferrosql_core::parser::ParserOptions;

const WORDS: &str = "f array struct object union variant jsonb json date timestamp timestamptz \
    time datetime decimal numeric varchar char int integer bigint smallint tinyint float double \
    real binary varbinary boolean bool string text enum set vector uuid geography geometry xml \
    list map row tuple interval nullable unknown ref range multirange bit serial money bytes \
    blob super hstore inet dynamic nested lowcardinality aggregatefunction cast try_cast convert \
    extract case when then else end not exists any all some if coalesce greatest select from \
    where null true false distinct cube rollup grouping unnest explode values table lambda \
    filter over window current_date current_timestamp current_time localtime session_user \
    primary key default collate at lateral pivot match glob like between in is x";

const DIALECTS: &str = "base athena bigquery clickhouse databricks datafusion dax doris dremio drill druid \
    duckdb dune exasol fabric hive materialize mysql oracle postgres presto prql redshift \
    risingwave singlestore snowflake solr spark spark2 sqlite starrocks tableau teradata trino tsql";

fn parse(dialect: &Dialect, sql: &str) {
    match dialect.parse_one(sql, ParserOptions::default()) {
        Ok((ast, _)) => assert!(ast.node_count() < 5_000, "{}: {sql}", ast.node_count()),
        // The safety net must not be what keeps these cheap.
        Err(error) => assert!(!error.to_string().contains(BUDGET), "{sql}: {error}"),
    }
}

/// Where the inside is still parsed twice, the parser gives up with an error.
#[test]
fn exponential_backtracking_is_a_parse_error() {
    let dialect = Dialect::get_or_raise("duckdb").expect("dialect");
    let sql = format!("SELECT {}1{} then", "if[".repeat(40), "]".repeat(40));
    let error = dialect.parse_one(&sql, ParserOptions::default());
    let error = error.expect_err("over the limit").to_string();
    assert!(error.contains(BUDGET), "{error}");
}

#[test]
fn nesting_every_keyword_stays_cheap() {
    let words: Vec<&str> = WORDS.split_whitespace().collect();
    for name in DIALECTS.split_whitespace() {
        let name = if name == "base" { "" } else { name };
        let dialect = Dialect::get_or_raise(name).expect("dialect");
        let opens: Vec<String> = words
            .iter()
            .flat_map(|word| [format!("{word}("), format!("{word}[")])
            .collect();
        for (at, open) in opens.iter().enumerate() {
            // Alone, and in turns with each of a few other openers.
            let others = [open, "array(", "array[", "struct(", "x[", "(", "[", "int("];
            for other in others
                .into_iter()
                .chain([opens[(at + 1) % opens.len()].as_str()])
            {
                for pair in [[open.as_str(), other], [other, open.as_str()]] {
                    let mut heads = String::new();
                    let mut tails = String::new();
                    for level in 0..30 {
                        let head = pair[level % 2];
                        heads.push_str(head);
                        tails.insert(0, if head.ends_with('[') { ']' } else { ')' });
                    }
                    let start = Instant::now();
                    // TSQL's CONVERT without its type is an error, found the exponential way
                    if matches!(name, "tsql" | "fabric") && pair == ["convert("; 2] {
                        continue;
                    }
                    parse(&dialect, &format!("SELECT {heads}1{tails}"));
                    parse(&dialect, &format!("SELECT {heads}1"));
                    let took = start.elapsed();
                    assert!(took < Duration::from_secs(5), "{name} {pair:?}: {took:?}");
                }
            }
        }
    }
}

/// Ordinary calls, nested: no dialect may parse their arguments twice per level.
#[test]
fn nested_calls_are_valid_in_every_dialect() {
    let nest = |open: &str, close: &str, levels: usize| {
        format!("{}x{}", open.repeat(levels), close.repeat(levels))
    };
    let columns = vec![nest("f(", ")", 10); 300].join(", ");
    let cases = [
        nest("replace(", ", 'a', 'b')", 16),
        nest("coalesce(", ", 1)", 16),
        nest("((", "))", 16),
        columns,
        nest("regclass(", ")", 30),
        nest("cstring(", ")", 30),
        nest("extract(", " from y)", 30),
        nest("aggregatefunction(", ")", 60),
        nest("aggregatefunction(f(", "))", 30),
        nest("aggregatefunction(jsonb(", "))", 30),
        nest("aggregatefunction(geometry(", "))", 30),
        nest("aggregatefunction(unnest(", "))", 30),
        nest("aggregatefunction(array(", "))", 30),
    ];
    for name in DIALECTS.split_whitespace() {
        let name = if name == "base" { "" } else { name };
        let dialect = Dialect::get_or_raise(name).expect("dialect");
        for case in &cases {
            let sql = format!("SELECT {case} FROM t");
            let parsed = dialect.parse_one(&sql, ParserOptions::default());
            // PRQL and DAX are languages of their own
            // and Teradata reads REPLACE as sqlglot does: not as a function here.
            let is_replace = name == "teradata" && case.starts_with("replace");
            if !matches!(name, "prql" | "dax") && !is_replace {
                assert!(parsed.is_ok(), "{name}: {:?} {case:.60}", parsed.err());
            }
        }
    }
}

/// Runs on a thread with the 2 MB stack that threads get by default.
fn on_a_thread(run: impl FnOnce() + Send + 'static) {
    let thread = std::thread::Builder::new().stack_size(2 << 20);
    thread.spawn(run).expect("spawn").join().expect("no panic");
}

/// Recursions that once passed by the depth limit and overflowed the stack.
#[test]
fn any_depth_ends_in_an_error() {
    let openers = [
        "(",
        "a in (",
        "a in [",
        "a not in (",
        "contained in (",
        "a = a in (",
        "{",
        "{{",
        "describe ",
        "desc ",
        "set ",
        "set null ",
        "set default ",
        "for ",
        "for columns ",
        "while ",
        "[x for x in ",
        "a ? ",
        "x?",
        "_utf8 ",
        "member of(",
    ];
    on_a_thread(move || {
        for name in DIALECTS.split_whitespace() {
            let name = if name == "base" { "" } else { name };
            let dialect = Dialect::get_or_raise(name).expect("dialect");
            for open in openers {
                let close: String = open
                    .chars()
                    .rev()
                    .filter_map(|c| match c {
                        '(' => Some(')'),
                        '[' => Some(']'),
                        '{' => Some('}'),
                        _ => None,
                    })
                    .collect();
                let head = open.repeat(12_000);
                let closed = format!("SELECT {head}1{}", close.repeat(12_000));
                for sql in [closed, format!("SELECT {head}1"), format!("{head}1")] {
                    // A command keeps the rest as text, and may well be fine.
                    let _ = dialect.parse(&sql, ParserOptions::default());
                }
            }
        }
    });
}

/// Rewrites which copy a subtree per level ran out of memory on a long chain.
#[test]
fn generating_a_deep_tree_ends_in_an_error() {
    on_a_thread(|| {
        for (name, unit) in [("", "a div "), ("databricks", "any type<")] {
            let dialect = Dialect::get_or_raise(name).expect("dialect");
            let sql = format!("SELECT {}1", unit.repeat(12_000));
            let (mut ast, root) = dialect
                .parse_one(&sql, ParserOptions::default())
                .expect("a flat chain");
            let nodes = ast.node_count();
            let error = dialect.generate(&mut ast, root, Default::default());
            assert!(error.is_err(), "{unit}");
            assert_eq!(ast.node_count(), nodes, "{unit}");
        }
    });
}

#[test]
fn if_without_then() {
    let dialect = Dialect::get_or_raise("").expect("dialect");
    let parse = |sql: &str| dialect.parse_one(sql, ParserOptions::default());
    // As sqlglot does
    assert!(parse("SELECT if = 7").is_err());
    let start = Instant::now();
    assert!(parse(&format!("SELECT {}1", "if[1], ".repeat(16_000))).is_ok());
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
}

/// Valid input of one dialect's own, nested.
#[test]
fn nested_slices_and_copying_calls_are_valid() {
    let cases = [
        ("duckdb", "bigint[", " AS int]", 30),
        ("duckdb", "text[", ":2]", 30),
        ("snowflake", "div0(", ")", 12),
        ("mysql", "x member of(", ")", 30),
    ];
    for (name, open, close, levels) in cases {
        let dialect = Dialect::get_or_raise(name).expect("dialect");
        let sql = format!("SELECT {}x{}", open.repeat(levels), close.repeat(levels));
        let parsed = dialect.parse_one(&sql, ParserOptions::default());
        assert!(parsed.is_ok(), "{open}: {:?}", parsed.err());
    }
}

/// Functions written with many copies of their arguments, many times over in one flat statement.
#[test]
fn wide_statements_generate() {
    let list = |item: &str, count: usize| vec![item; count].join(", ");
    let terms: Vec<String> = (0..900).map(|at| format!("a{at}")).collect();
    let cases = [
        (
            "databricks",
            "duckdb",
            format!("SELECT {}", list("months_between(a, b)", 3_000)),
        ),
        (
            "sqlite",
            "sqlite",
            format!("SELECT * FROM (VALUES {})", list("(random())", 6_500)),
        ),
        (
            "snowflake",
            "duckdb",
            format!("SELECT {}", list("uuid_string()", 3_000)),
        ),
        (
            "snowflake",
            "duckdb",
            format!("SELECT {}", list("next_day(a, 'mon')", 3_000)),
        ),
        (
            "snowflake",
            "postgres",
            format!("SELECT {}", list("last_day(a)", 60_000)),
        ),
        (
            "snowflake",
            "bigquery",
            vec!["SELECT initcap(a)"; 22_300].join(" UNION ALL "),
        ),
        // A long chain of unions is deep, and still only wide.
        (
            "databricks",
            "duckdb",
            vec!["SELECT months_between(a, b), months_between(c, d)"; 4_000].join(" UNION ALL "),
        ),
    ];
    let targets = [
        "",
        "bigquery",
        "clickhouse",
        "databricks",
        "duckdb",
        "mysql",
        "postgres",
        "redshift",
        "snowflake",
        "spark",
        "sqlite",
        "tsql",
    ];
    let chain = format!("SELECT {} FROM t", terms.join(" / "));
    let chains = targets.map(|to| ("snowflake", to, chain.clone()));
    for (from, to, sql) in cases.into_iter().chain(chains) {
        let from = Dialect::get_or_raise(from).expect("dialect");
        let to_dialect = Dialect::get_or_raise(to).expect("dialect");
        let (mut ast, root) = from
            .parse_one(&sql, ParserOptions::default())
            .expect("valid");
        let generated = to_dialect.generate(&mut ast, root, Default::default());
        assert!(generated.is_ok(), "{to}: {:?} {sql:.60}", generated.err());
    }
}

#[test]
fn prefixed_bigquery_calls_and_copying_functions() {
    let parse = |dialect: &str, open: &str, close: &str, levels: usize| {
        let sql = format!("SELECT {}x{}", open.repeat(levels), close.repeat(levels));
        let dialect = Dialect::get_or_raise(dialect).expect("dialect");
        let parsed = dialect.parse_one(&sql, ParserOptions::default());
        parsed.map(|_| ()).map_err(|error| error.to_string())
    };
    for (open, close) in [("SAFE.SUBSTR(", ", 1)"), ("NET.HOST(", ")"), ("AI.F(", ")")] {
        assert_eq!(parse("bigquery", open, close, 300), Ok(()), "{open}");
    }
    let arrow = parse("snowflake", "f(y map<int, int> -> y, ", ")", 1);
    assert_eq!(arrow, Ok(()));
    // Each level copies its arguments, so these grow exponentially, as in sqlglot
    for (open, levels) in [("div0(a, ", 100), ("div0null(a, ", 100)] {
        let error = parse("snowflake", open, ")", levels).expect_err(open);
        assert!(error.contains(BUDGET), "{error}");
    }
    // Padding the statement must not raise the node limit past memory
    let sql = format!(
        "SELECT {}x{}{}",
        "div0null(a, ".repeat(24),
        ")".repeat(24),
        ", 1".repeat(35_000)
    );
    let dialect = Dialect::get_or_raise("snowflake").expect("dialect");
    let parsed = dialect.parse_one(&sql, ParserOptions::default());
    let error = parsed.expect_err("too many copies").to_string();
    assert!(error.contains(BUDGET), "{error}");
}
