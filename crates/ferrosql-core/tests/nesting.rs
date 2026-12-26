//! A type name before `(` or `[` must not double the parser's work with every level of nesting.

use std::time::{Duration, Instant};

use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::BUDGET;
use ferrosql_core::parser::ParserOptions;

const WORDS: &str = "array struct object union variant jsonb json date timestamp timestamptz \
    time datetime decimal numeric varchar char int integer bigint smallint tinyint float double \
    real binary varbinary boolean bool string text enum set vector uuid geography geometry xml \
    list map row tuple interval nullable unknown ref range multirange bit serial money bytes \
    blob super hstore inet dynamic nested lowcardinality aggregatefunction cast try_cast convert \
    extract case when then else end not exists any all some if coalesce greatest select from \
    where null true false distinct cube rollup grouping unnest explode values table lambda \
    filter over window current_date current_timestamp current_time localtime session_user \
    primary key default collate at lateral pivot match glob like between in is x";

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
    for name in ["databricks", "duckdb", "postgres", ""] {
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
                    parse(&dialect, &format!("SELECT {heads}1{tails}"));
                    parse(&dialect, &format!("SELECT {heads}1"));
                    let took = start.elapsed();
                    assert!(took < Duration::from_secs(5), "{name} {pair:?}: {took:?}");
                }
            }
        }
    }
}
