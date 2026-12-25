//! Differences found on other engines' test suites; every expected string is sqlglot's output.

use ferrosql_core::dialects::Dialect;
use ferrosql_core::generator::GeneratorOptions;
use ferrosql_core::parser::ParserOptions;

#[track_caller]
fn check(sql: &str, read: &str, write: &str, expected: &str) {
    let (read, write) = (
        Dialect::get_or_raise(read).unwrap(),
        Dialect::get_or_raise(write).unwrap(),
    );
    let (mut ast, root) = read.parse_one(sql, ParserOptions::default()).unwrap();
    let got = write.generate(&mut ast, root, GeneratorOptions::default());
    assert_eq!(got.unwrap(), expected);
}

#[test]
fn inline_udf_is_dropped_outside_trino() {
    let sql = "WITH FUNCTION a() RETURNS int RETURN 1 SELECT a()";
    check(sql, "trino", "postgres", "SELECT A()");
}

#[test]
fn partition_by_range_in_the_base_generator() {
    check(
        "ALTER TABLE t PARTITION BY RANGE (b) (PARTITION p VALUES LESS THAN (5))",
        "mysql",
        "postgres",
        "ALTER TABLE t PARTITION BY RANGE (b) (PARTITION(p TO ))",
    );
}

#[test]
fn stuff_in_duckdb() {
    check(
        "SELECT INSERT(x, 2, 3, y)",
        "mysql",
        "duckdb",
        "SELECT SUBSTRING(x, 1, 2 - 1) || y || SUBSTRING(x, 2 + 3)",
    );
    check(
        "SELECT INSERT(x'aa', 1, 1, x'bb')",
        "mysql",
        "duckdb",
        "SELECT SUBSTRING(UNHEX('aa'), 1, 1 - 1) || UNHEX('bb') || SUBSTRING(UNHEX('aa'), 1 + 1)",
    );
}

#[test]
fn interval_of_an_exponent_number() {
    let sql = "SELECT INTERVAL 1.5e3 SECOND";
    check(sql, "mysql", "mysql", "SELECT INTERVAL '1.5E+3' SECOND");
}

#[test]
fn round_generates_its_decimals_once() {
    let sql = "SELECT ROUND(x, a % 2)";
    check(sql, "hive", "postgres", "SELECT ROUND(x, a % NULLIF(2, 0))");
    check(
        "SELECT ROUND(x, a % NULLIF(2, 0))",
        "hive",
        "postgres",
        "SELECT ROUND(x, a % NULLIF(NULLIF(2, 0), 0))",
    );
}

#[test]
fn starrocks_primary_key_without_properties_is_kept_unlike_sqlglot() {
    let sql = "CREATE TABLE t (id INT) PRIMARY KEY (id)";
    check(
        sql,
        "starrocks",
        "starrocks",
        "CREATE TABLE t (id INT) PRIMARY KEY (id)",
    );
}

#[test]
fn hive_using_jar_without_a_path() {
    let sql = "CREATE TEMPORARY FUNCTION a.b AS 'c' USING JAR";
    check(sql, "hive", "hive", sql);
}

#[test]
fn repeated_update_clause_keeps_its_first_position() {
    check(
        "UPDATE t FROM (SELECT b) AS s SET a = 1 FROM c",
        "",
        "",
        "UPDATE t SET a = 1 FROM c",
    );
}
