//! The formatter's layout, and what it must leave alone. `tests/python/test_format.py` runs it over
//! sqlglot's fixtures.

use ferrosql::dialects::Dialect;
use ferrosql::format::{Comma, Formatted, KeywordCase, Options, Reason, Style, format_sql};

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

#[test]
fn sqlfmt_case_setops_and_ctes() {
    let opts = Options::sqlfmt();
    // 1. Short CASE stays inline; long CASE breaks each when/then/else/end onto its own line.
    assert_eq!(
        run(
            "select case when a = 1 then 'x' else 'y' end from t",
            "duckdb",
            opts
        )
        .sql,
        "select case when a = 1 then 'x' else 'y' end from t"
    );
    assert_eq!(
        run(
            "select case when very_long_condition_one = 1 then 'first_branch' when very_long_condition_two = 2 then 'second_branch' else 'fallback' end from t",
            "duckdb",
            opts
        )
        .sql,
        "select\n    case\n        when very_long_condition_one = 1\n        then 'first_branch'\n        when very_long_condition_two = 2\n        then 'second_branch'\n        else 'fallback'\n    end\nfrom t"
    );
    // 2. Set ops and query after CTE always break onto new lines.
    assert_eq!(
        run("select a from t union all select b from u", "duckdb", opts).sql,
        "select a\nfrom t\nunion all\nselect b\nfrom u"
    );
    assert_eq!(
        run("with a as (select 1 as x) select x from a", "duckdb", opts).sql,
        "with a as (select 1 as x)\nselect x\nfrom a"
    );
    assert_eq!(
        run(
            "with a as (select very_long_column_one, very_long_column_two, very_long_column_three from some_table) select * from a",
            "duckdb",
            opts
        )
        .sql,
        "with\n    a as (\n        select very_long_column_one, very_long_column_two, very_long_column_three\n        from some_table\n    )\nselect *\nfrom a"
    );
}

#[test]
fn sqlfmt_in_over_comments_casing_and_overrides() {
    let opts = Options::sqlfmt();
    // 3. IN (...) and OVER (...) fill across lines (matching shandy-sqlfmt).
    let in_sql = "select a from t where status in ('alpha_value', 'beta_value', 'gamma_value', 'delta_value', 'epsilon_value', 'zeta_value')";
    let in_out = run(in_sql, "duckdb", opts).sql;
    assert_eq!(
        in_out,
        "select a\nfrom t\nwhere\n    status in (\n        'alpha_value',\n        'beta_value',\n        'gamma_value',\n        'delta_value',\n        'epsilon_value',\n        'zeta_value'\n    )"
    );

    let over_sql = "select row_number() over (partition by very_long_account_id, very_long_tenant_id, very_long_region_code order by created_at desc) from t";
    let over_out = run(over_sql, "duckdb", opts).sql;
    assert!(over_out.contains("over (\n"), "{over_out}");

    // 4. Two spaces before trailing -- comments.
    assert_eq!(
        run("select a, -- first\n b from t -- end", "duckdb", opts).sql,
        "select\n    a,  -- first\n    b\nfrom t  -- end"
    );
    // 5. Functions and types lowercased; Identifier case preserved.
    assert_eq!(
        run(
            "SELECT COUNT(*), CAST(x AS VARCHAR(10)), \"MyCol\" FROM MyTable",
            "duckdb",
            opts
        )
        .sql,
        "select count(*), cast(x as varchar(10)), \"MyCol\" from MyTable"
    );
    // 7. Explicit overrides still apply on top of Style::Sqlfmt.
    let upper = Options {
        keyword_case: KeywordCase::Upper,
        ..Options::sqlfmt()
    };
    assert_eq!(upper.style, Style::Sqlfmt);
    assert_eq!(
        run("select a from t", "duckdb", upper).sql,
        "SELECT a FROM t"
    );
}

#[test]
fn sqlfmt_fmt_off_and_on() {
    let opts = Options::sqlfmt();
    // Statement-level fmt: off / fmt: on.
    let script =
        "-- fmt: off\nSELECT   1,   2   FROM   t;\n-- fmt: on\nSELECT   3,   4   FROM   u;";
    assert_eq!(
        run(script, "duckdb", opts).sql,
        "-- fmt: off\nSELECT   1,   2   FROM   t;\n-- fmt: on\nselect 3, 4 from u;"
    );
    // Mid-statement fmt: off / fmt: on preserves the first token after fmt: on.
    let mid = "SELECT   a\n-- fmt: off\n,   b\n-- fmt: on\nFROM   t";
    let mid_out = run(mid, "duckdb", opts).sql;
    assert!(mid_out.contains(",   b"), "{mid_out}");
    assert!(mid_out.contains("from t"), "{mid_out}");
    // `-- fmt: on` inside a string literal or block comment must NOT re-enable formatting.
    let fake_str =
        "-- fmt: off\nSELECT   '-- fmt: on',   a   FROM   t;\nSELECT   1,   2   FROM   u;";
    assert_eq!(run(fake_str, "duckdb", opts).sql, fake_str);
    let fake_blk =
        "-- fmt: off\nSELECT   /* -- fmt: on */   a   FROM   t;\nSELECT   1,   2   FROM   u;";
    assert_eq!(run(fake_blk, "duckdb", opts).sql, fake_blk);
    // `-- fmt: off` spanning `ON` or the first token inside `(...)` keeps indentation balanced.
    let on_off = "SELECT a FROM t JOIN u\n-- fmt: off\nON t.id = u.id\n-- fmt: on\nWHERE a > 1";
    let on_out = run(on_off, "duckdb", opts).sql;
    assert!(on_out.contains("ON t.id = u.id"), "{on_out}");
    assert!(on_out.contains("\nwhere a > 1"), "{on_out}");
    let paren_off = "SELECT foo(\n-- fmt: off\n1,   2\n-- fmt: on\n), bar FROM t";
    let paren_out = run(paren_off, "duckdb", opts).sql;
    assert!(paren_out.contains("1,   2"), "{paren_out}");
    assert!(paren_out.contains("\n    bar\n"), "{paren_out}");
    // Parse failure on the first statement after `-- fmt: on` is reported.
    let err_after_on = "-- fmt: off\nSELECT   1;\n-- fmt: on\nSELECT (;";
    let found = run(err_after_on, "duckdb", opts);
    assert_eq!(found.unchanged.len(), 1, "{:?}", found.unchanged);
    assert_eq!(found.unchanged[0].reason, Reason::Parse);
}
