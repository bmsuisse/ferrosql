use std::sync::Arc;

use super::Plain;
use crate::dialect_tokenizers::tokenizer_config;
use crate::tokenizer_core::TokenizerCore;

const DIALECTS: &[&str] = &[
    "",
    "athena",
    "bigquery",
    "clickhouse",
    "databricks",
    "doris",
    "dremio",
    "drill",
    "druid",
    "duckdb",
    "dune",
    "exasol",
    "fabric",
    "hive",
    "materialize",
    "mysql",
    "oracle",
    "postgres",
    "presto",
    "prql",
    "redshift",
    "risingwave",
    "singlestore",
    "snowflake",
    "solr",
    "spark",
    "spark2",
    "sqlite",
    "starrocks",
    "tableau",
    "teradata",
    "trino",
    "tsql",
];
/// Glued together at random, with and without spaces.
const PIECES: &[&str] = &[
    "a",
    "_b1",
    "x",
    "N",
    "e",
    "r",
    "select",
    "Group",
    "by",
    "order",
    "partition",
    "not",
    "null",
    "for",
    "command",
    "SHOW",
    "1",
    "0",
    "0x1F",
    "12.5",
    "7.",
    ".5",
    "1e5",
    "1e-5",
    "1_000",
    "10L",
    "1.5D",
    "1BD",
    "2Y",
    "'s'",
    "'it''s'",
    "''",
    "'''q'''",
    "'b\\'c'",
    "'a\nb'",
    "\"id\"",
    "\"i\"\"d\"",
    "`t`",
    "[1]",
    "$1",
    "$$x$$",
    "@v",
    ":p",
    "?",
    "#c",
    "#c\n",
    "-- d\n",
    "-",
    "/* e */",
    "/",
    "*",
    "/*+ h */",
    "+",
    "(+)",
    "(",
    ")",
    ",",
    ".",
    ";",
    "=",
    "<",
    ">",
    "!",
    "|",
    "&",
    "::",
    "->",
    "->>",
    "#>>",
    "<=>",
    "?::",
    "{{",
    "}}",
    "{% z %}",
    "\n",
    "\r\n",
    "\r",
    "\t",
    "\u{b}",
    " ",
    "  ",
    "é",
    "ß",
    "\\",
    "^",
    "~",
    "%",
    "a_rather_long_identifier_name",
    "CHARACTER VARYING",
    "is  not",
    "begin",
    "end",
    "u&'x'",
];

fn check(sqls: &[String]) {
    for dialect in DIALECTS {
        let Some(config) = tokenizer_config(dialect) else {
            continue;
        };
        let mut core = TokenizerCore::_init_core(&config);
        let mut slow = core.clone();
        Arc::make_mut(&mut slow.tables).plain = Plain::default();
        for sql in sqls {
            assert_eq!(core.tokenize(sql), slow.tokenize(sql), "{dialect}: {sql:?}");
            assert_eq!(core.tokens(), slow.tokens(), "{dialect}: {sql:?}");
            if let Ok(expected) = slow.tokenize(sql) {
                let spans = core
                    .tokenize_spans(sql)
                    .unwrap_or_else(|e| panic!("{dialect}: {sql:?}: {e}"));
                assert_eq!(spans.into_tokens(sql), expected, "{dialect} spans: {sql:?}");
            }
        }
    }
}

#[test]
fn equals_the_full_scan() {
    let mut seed = 42_u64;
    let mut pick = |count: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) as usize % count
    };
    let mut sqls: Vec<String> = (0..4000)
        .map(|_| {
            let glue = if pick(2) == 0 { " " } else { "" };
            let pieces: Vec<&str> = (0..pick(14)).map(|_| PIECES[pick(PIECES.len())]).collect();
            pieces.join(glue)
        })
        .collect();
    sqls.extend([
        "END WHILE; -- t;\n/* only */; -- t\n;\n".to_owned(),
        "SELECT a FROM t GROUP -- c\n BY a ORDER -- d\n BY a".to_owned(),
        "SELECT a, COUNT(*) FROM t GROUP BY a ORDER BY a DESC".to_owned(),
        "SELECT a, ROW_NUMBER() OVER (PARTITION BY b ORDER BY c) FROM t".to_owned(),
        "SELECT a FROM t WHERE x <=> 1 AND y = 10L AND z = 1_000 AND w = 1.5e-3".to_owned(),
        "/* c */ SELECT 1".to_owned(),
        "SELECT 1 /* c */".to_owned(),
        "SELECT 1 /* a */ /* b */".to_owned(),
        "/* only */".to_owned(),
        "/**/ SELECT 1".to_owned(),
        "/*/".to_owned(),
        "/* unterminated".to_owned(),
        "/* a /* b */ c */ SELECT 1".to_owned(),
        "/*/**/ SELECT 1".to_owned(),
        "SELECT /*+ hint */ 1".to_owned(),
        "SELECT /* line1\nline2 */ 1".to_owned(),
        "SELECT /* café */ 1".to_owned(),
        "SELECT (/* c */ SELECT (/* c */ 1))".to_owned(),
        "SELECT a /* c */ FROM t GROUP /* d */ BY a".to_owned(),
        "SELECT a FROM t GROUP\n  BY a ORDER\tBY a".to_owned(),
        "SELECT a FROM t PRIMARY KEY FOREIGN KEY DOUBLE PRECISION GROUPING SETS (a)".to_owned(),
    ]);
    check(&sqls);
}

/// `$FERROSQL_CORPUS`: a directory of files of statements ended by NUL.
#[test]
#[ignore = "needs a corpus"]
fn equals_the_full_scan_on_a_corpus() {
    for file in std::fs::read_dir(std::env::var("FERROSQL_CORPUS").unwrap()).unwrap() {
        let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
        check(
            &text
                .split_terminator('\0')
                .map(str::to_owned)
                .collect::<Vec<_>>(),
        );
    }
}
