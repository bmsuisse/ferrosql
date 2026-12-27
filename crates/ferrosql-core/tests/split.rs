//! `split::statements` gives what parsing the whole script gives.

use ferrosql_sql::parser::Parser;
use std::io::BufReader;

use ferrosql_core::ast::{Ast, NodeId};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::split::{Statement, statements};

const PARTS: &[&str] = &[
    "SELECT 1",
    "SELECT ';' AS a, \"b;c\" FROM t -- d;e\n",
    "SELECT /* ; /* nested ; */ */ 2",
    "INSERT INTO t VALUES ('é; ü', 'a''; b')",
    "-- leading ;\nSELECT 3",
    "SELECT 4 /* before */",
    "",
    "/* only */",
    "BEGIN",
    "END",
    "COMMIT",
    "SET a = 'x;y'",
    "SHOW TABLES",
    "CREATE TABLE t (a INT, b STRING COMMENT ';')",
    "CREATE FUNCTION f(x INT) RETURNS INT RETURN x + 1",
    "SELECT\n  a,\r\n  b\nFROM t\nGROUP\nBY a",
    "SELECT /*+ BROADCAST(t) */ * FROM t",
    "SELECT $$ ; $$",
    "OPTIMIZE t",
    "IF x THEN SELECT 1",
    "EXPLAIN SELECT 1",
];

const BLOCKS: &[&str] = &[
    "CREATE PROCEDURE p() LANGUAGE SQL AS BEGIN SELECT 1; SELECT 'END;'; END",
    "WHILE x > 0 DO SELECT 1; END WHILE",
    "CREATE PROCEDURE p() AS BEGIN IF 1 THEN SELECT 1; END IF; END",
    "CREATE TRIGGER t AFTER INSERT ON a BEGIN SELECT 1; SELECT 2; END",
];

/// The tree, comments included, and the SQL of each statement.
fn shown(dialect: &Dialect, ast: &mut Ast, statements: &[Option<NodeId>]) -> Vec<(String, String)> {
    let one = |&statement: &Option<NodeId>| {
        let Some(id) = statement else {
            return Default::default();
        };
        let tree = ast.repr(id);
        let sql = dialect.generate(ast, id, Default::default());
        (tree, sql.unwrap_or_else(|error| error.to_string()))
    };
    statements.iter().map(one).collect()
}

fn pieces(dialect: &Dialect, sql: &str, threads: usize, buffer: usize) -> Vec<Statement> {
    let reader = BufReader::with_capacity(buffer, sql.as_bytes());
    let found = statements(dialect.clone(), reader, Default::default()).unwrap();
    found.threads(threads).map(Result::unwrap).collect()
}

fn agrees(dialect: &Dialect, sql: &str, threads: usize, buffer: usize) {
    let found = pieces(dialect, sql, threads, buffer);
    let (mut at, mut lines) = (0, 1);
    for piece in &found {
        assert_eq!(&sql[piece.span.clone()], piece.sql);
        let between = &sql[at..piece.span.start];
        lines += between.replace("\r\n", "\n").matches(['\n', '\r']).count();
        at = piece.span.start;
        assert_eq!(piece.line, lines, "{sql:?}");
    }
    let Ok((mut ast, whole)) = dialect.parse(sql, Default::default()) else {
        assert!(
            found.iter().any(|piece| piece.trees.is_err()),
            "WHOLEFAILS {:?}",
            dialect.parse(sql, Default::default()).err().map(|e| e
                .to_string()
                .chars()
                .take(90)
                .collect::<String>())
        );
        return;
    };
    let mut split = Vec::new();
    for piece in found {
        match piece.trees {
            Ok((mut ast, statements)) => split.extend(shown(dialect, &mut ast, &statements)),
            Err(error) => panic!("{sql:?}: {error}"),
        }
    }
    // A T-SQL script which is read as before as a whole has pieces read each on their own
    // (docs/fixes.md)
    let strict = Parser::new(dialect.clone(), Default::default()).unwrap();
    if dialect.is_tsql() && strict.parse(dialect.tokenize(sql).unwrap(), sql).is_err() {
        return;
    }
    let all = shown(dialect, &mut ast, &whole);
    for (a, b) in split.iter().zip(&all) {
        assert!(a == b, "DIFF {:?} vs {:?}", a, b);
    }
    assert!(
        split.len() == all.len(),
        "LEN {} {}",
        split.len(),
        all.len()
    );
}

/// Scripts of up to six parts, from a fixed pseudo-random sequence.
fn scripts() -> impl Iterator<Item = String> {
    let mut seed = 1_u64;
    let mut random = move |below: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed >> 33) as usize % below
    };
    let joins = [
        ";",
        ";\n",
        "; ",
        "; -- t;\n",
        ";\n-- next\n",
        " /* c */ ;\n\n",
        ";;",
        "; /* a */ -- b\n",
        "; -- t\n;\n",
    ];
    (0..4000).map(move |_| {
        let mut sql = String::new();
        for _ in 0..=random(6) {
            let part = match random(12) {
                0 => BLOCKS[random(BLOCKS.len())],
                _ => PARTS[random(PARTS.len())],
            };
            sql.push_str(part);
            sql.push_str(joins[random(joins.len())]);
        }
        sql
    })
}

#[test]
fn pieces_are_what_the_whole_script_parses_to() {
    let names = [
        "databricks",
        "duckdb",
        "",
        "tsql",
        "sqlite",
        "snowflake",
        "bigquery",
        "trino",
        "mysql",
        "postgres",
    ];
    for name in names {
        let dialect = Dialect::get_or_raise(name).unwrap();
        for sql in scripts() {
            if dialect
                .tokenize(&sql)
                .is_ok_and(|tokens| !tokens.is_empty())
            {
                agrees(&dialect, &sql, 1, 7);
            }
        }
    }
}

/// Scripts of many windows, so that pieces are cut where the input is.
#[test]
fn long_scripts_cross_windows() {
    for name in ["databricks", "duckdb"] {
        let dialect = Dialect::get_or_raise(name).unwrap();
        let plain: Vec<_> = PARTS
            .iter()
            .filter(|part| !part.starts_with("IF "))
            .collect();
        let joins = [";", "; -- t;\n", ";\n-- next\n", "; /* a */ -- b\n"];
        let mut sql = String::new();
        for at in 0..20_000 {
            sql.push_str(plain[at * 7 % plain.len()]);
            sql.push_str(joins[at % joins.len()]);
        }
        sql.push_str(&format!("SELECT '{}';\nSELECT 1", "é;".repeat(200_000)));
        for threads in [1, 4] {
            agrees(&dialect, &sql, threads, 4093);
        }
        sql.push_str(";\n");
        sql.push_str(BLOCKS[0]);
        sql.push_str(&";\nSELECT 5".repeat(20_000));
        agrees(&dialect, &sql, 4, 4093);
    }
}

#[test]
fn errors_stay_with_their_statement() {
    let dialect = Dialect::get_or_raise("duckdb").unwrap();
    let sql = "SELECT 1;\nSELECT (;\nSELECT 2;\nSELECT 'open;\nSELECT 3";
    let found = pieces(&dialect, sql, 1, 3);
    let outcome: Vec<_> = found.iter().map(|p| (p.line, p.trees.is_ok())).collect();
    assert_eq!(outcome, [(1, true), (2, false), (3, true), (4, false)]);
    let message = found[1].trees.as_ref().err().unwrap().to_string();
    assert!(message.contains("Line 2, Col: 8"), "{message}");

    // Far into the script, past many windows
    let sql = format!("{}SELECT (", "SELECT 'é';\r\n".repeat(30_000));
    let last = pieces(&dialect, &sql, 2, 4093).pop().unwrap();
    let message = last.trees.err().unwrap().to_string();
    assert!(message.contains("Line 30001, Col: 8"), "{message}");
    assert_eq!(last.line, 30001);
}
