//! The formatter's layout, and what it must leave alone. `tests/python/test_format.py` runs it over
//! sqlglot's fixtures.

use ferrosql::dialects::Dialect;
use ferrosql::format::{Comma, Formatted, KeywordCase, Options, Reason, format_sql};

fn run(sql: &str, dialect: &str, options: Options) -> Formatted {
    let dialect = Dialect::get_or_raise(dialect).unwrap();
    let found = format_sql(sql, &dialect, &options).unwrap();
    let again = format_sql(&found.sql, &dialect, &options).unwrap();
    assert_eq!(again.sql, found.sql, "not stable");
    found
}

/// Formats in Databricks at a width of 40.
#[track_caller]
fn check(sql: &str, expected: &str) {
    let options = Options {
        width: 40,
        ..Options::default()
    };
    let found = run(sql, "databricks", options);
    assert_eq!(found.sql, expected);
    assert_eq!(found.unchanged, []);
}

#[test]
fn clauses_and_lists() {
    check("select  a,b\nfrom t", "select a, b from t");
    check(
        "with x as (select 1 as a), y as (select aaaaaaaaaaaa, bbbbbbbbbbbbbb from x) select * from y",
        "with
  x as (select 1 as a),
  y as (
    select aaaaaaaaaaaa, bbbbbbbbbbbbbb
    from x
  )
select *
from y",
    );
    check(
        "select a from t left join u on t.id=u.id and t.day=u.day where a between 1 and 2 or b union all select 1",
        "select a
from t
left join u
  on t.id = u.id
  and t.day = u.day
where a between 1 and 2 or b
union all
select 1",
    );
    check(
        "select case when aaaaaaaa then 1 when bbbbbbbb then 2 else 3 end, sum(x) over (partition by a, b order by c)",
        "select
  case
    when aaaaaaaa then 1
    when bbbbbbbb then 2
    else 3
  end,
  sum(x) over (
    partition by a, b
    order by c
  )",
    );
}

#[test]
fn statements_other_than_queries() {
    check(
        "create or replace table t (a int not null, m map<string,array<int>>) using delta comment 'x'",
        "create or replace table t (
  a int not null,
  m map<string, array<int>>
)
using delta
comment 'x'",
    );
    check(
        "merge into t using s on t.id=s.id when matched then update set a=s.a, bbbbbbbbbb=s.b",
        "merge into t
using s on t.id = s.id
when matched then update set
  a = s.a,
  bbbbbbbbbb = s.b",
    );
}

#[test]
fn spaces_around_operators() {
    check("select a-1, -1, a*-1", "select a - 1, -1, a * -1");
    check("select count(*), t.*", "select count(*), t.*");
    check("select a:b.c::int, m['k']", "select a:b.c::int, m['k']");
    // A space before the parenthesis is a call of something else in some dialects
    check("select f (a), g(b)", "select f (a), g(b)");
    check("select 1L, `a b`, 'c  d'", "select 1L, `a b`, 'c  d'");
}

#[test]
fn comments_stay_where_they_are() {
    check(
        "-- first\n\n\n/* second */\nselect /*+ BROADCAST(t) */ a -- one\n , -- two\n b /* three */, c\n-- four\nfrom t; -- five\n\n-- six\n",
        "-- first

/* second */
select /*+ BROADCAST(t) */
  a, -- one
  -- two
  b /* three */,
  c
-- four
from t; -- five

-- six
",
    );
    check("select 1\n-- COMMAND\n;", "select 1\n-- COMMAND\n;");
    let leading = Options {
        comma: Comma::Leading,
        ..Options::default()
    };
    let found = run("select a, -- one\n  b", "duckdb", leading);
    assert_eq!(found.sql, "select\n  a -- one\n  , b");
}

#[test]
fn a_hint_is_not_read_as_names_of_the_query() {
    let narrow = Options {
        width: 1,
        ..Options::default()
    };
    let sql = "with m as (select a from x), n as (select /*+ BROADCAST(m), MERGE(m, n) */ a from m) select a from n";
    let found = run(sql, "databricks", narrow);
    assert_eq!(found.unchanged, []);
    assert!(
        found
            .sql
            .contains("select /*+ BROADCAST(m), MERGE(m, n) */ a\n")
    );
}

#[test]
fn an_executable_comment_does_not_move() {
    let found = run("select a /*!80000 + 1 */\n, b", "mysql", Options::default());
    assert_eq!(found.sql, "select\n  a /*!80000 + 1 */\n  ,\n  b");
}

#[test]
fn keyword_case_leaves_names() {
    let upper = Options {
        keyword_case: KeywordCase::Upper,
        ..Options::default()
    };
    let sql = "select date, t.from, left(a, 1), nvl(b, 0) as `end`, cast(c as int) from t where not d is null";
    assert_eq!(
        run(sql, "databricks", upper).sql,
        "SELECT date, t.from, left(a, 1), nvl(b, 0) AS `end`, cast(c AS int)
FROM t
WHERE NOT d IS NULL"
    );
}

#[test]
fn line_breaks_and_marks_of_the_file_stay() {
    let found = run(
        "\u{feff}select a -- x\r\n, b\r\n",
        "duckdb",
        Options::default(),
    );
    assert_eq!(found.sql, "\u{feff}select\r\n  a, -- x\r\n  b\r\n");
    // Postgres joins these only over a line break
    let found = run("select 'a'\n'b'", "postgres", Options::default());
    assert_eq!(found.sql, "select\n  'a'\n  'b'");
    let sql = "select $$ a\n   b  $$";
    assert_eq!(run(sql, "duckdb", Options::default()).sql, sql);
}

#[test]
fn what_is_not_safe_stays() {
    let reason = |sql: &str, dialect: &str| {
        let found = run(sql, dialect, Options::default());
        assert_eq!(found.sql, sql);
        found.unchanged[0].reason
    };
    assert_eq!(reason("select   (", "databricks"), Reason::Parse);
    assert_eq!(reason("select   'a", "databricks"), Reason::Parse);
    assert_eq!(reason("select   a /* b", "databricks"), Reason::Parse);
    assert_eq!(reason("vacuum   t", "databricks"), Reason::Command);
    assert_eq!(reason("select   1\nGO", "tsql"), Reason::Block);

    let found = run(
        "select  1;\nselect  (;\nselect  2",
        "databricks",
        Options::default(),
    );
    assert_eq!(found.sql, "select 1;\nselect  (;\nselect 2");
    assert_eq!((found.statements, found.unchanged[0].line), (3, 2));
    let error = found.unchanged[0].error.as_deref().unwrap_or_default();
    assert!(error.starts_with("col 9: "), "{error}");
}

#[test]
fn hostile_input_is_bounded() {
    let nested = |open: &str, close: &str, depth| {
        format!("select {}1{}", open.repeat(depth), close.repeat(depth))
    };
    let narrow = Options {
        width: 0,
        indent: u8::MAX,
        ..Options::default()
    };
    for sql in [
        nested("(", ")", 200),
        nested("(", ")", 20_000),
        nested("case when a then ", " end", 100),
        "select ".to_owned() + &"(".repeat(20_000),
        "select ".to_owned() + &"array<".repeat(20_000),
        "select a from t ".to_owned() + &"left ".repeat(20_000),
        "select 1 ".to_owned() + &"/*".repeat(20_000),
        "select a".to_owned() + &", -- b\na".repeat(5_000),
        ";".repeat(5_000),
    ] {
        let found = run(&sql, "databricks", narrow);
        assert!(found.sql.len() < 200 * sql.len(), "{}", found.sql.len());
    }
}
