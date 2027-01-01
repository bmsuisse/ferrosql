//! Compatibility checks against OneHub `dev` SQL extraction and Databricks query scenarios,
//! exercised directly on `ferrosql` without `doubtful.rs` or `unwrap_brackets()`.

use ferrosql::ast::Kind;
use ferrosql::blocks::{NotPhysical, query_blocks, render_physical};
use ferrosql::dialects::Dialect;
use ferrosql::parser::ParserOptions;
use ferrosql::partial_lineage::{SourceColumn, Unresolved, partial_lineage};
use ferrosql::tokens::TokenType;

fn databricks() -> Dialect {
    Dialect::get_or_raise("databricks").unwrap()
}

fn source_names(sources: &[SourceColumn]) -> Vec<String> {
    let mut out: Vec<String> = sources
        .iter()
        .map(|s| match &s.db {
            Some(db) => format!("{db}.{}.{}", s.table, s.column),
            None => format!("{}.{}", s.table, s.column),
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

fn short(c: &SourceColumn) -> Option<String> {
    Some(format!("{}.{}", c.table, c.column))
}

#[test]
fn parenthesized_joins_work_without_unwrapping() {
    let d = databricks();
    let schema = |_: Option<&str>, _: Option<&str>, table: &str| match table {
        "sal" => Some(ferrosql::partial_lineage::TableSchema {
            complete: true,
            columns: [("id".into(), None), ("pay".into(), None)].into(),
        }),
        "c" => Some(ferrosql::partial_lineage::TableSchema {
            complete: true,
            columns: [("id".into(), None)].into(),
        }),
        "a" => Some(ferrosql::partial_lineage::TableSchema {
            complete: true,
            columns: [("id".into(), None), ("k".into(), None)].into(),
        }),
        "h" => Some(ferrosql::partial_lineage::TableSchema {
            complete: true,
            columns: [("id".into(), None), ("pay".into(), None)].into(),
        }),
        _ => None,
    };
    for sql in [
        "SELECT a.id FROM (s.a a JOIN s.b b ON a.id = b.id) JOIN s.c c ON c.id = a.id",
        "SELECT h.pay FROM (hr.sal JOIN pub.c ON hr.sal.id = pub.c.id) h",
        "SELECT a.id FROM ((s.a a JOIN s.b b ON a.id = b.id))",
        "SELECT k FROM (s.a a JOIN s.h h ON a.id = h.id) PIVOT (max(pay) FOR k IN ('1' AS k))",
    ] {
        let lineage = partial_lineage(sql, &d, schema).unwrap();
        assert!(lineage.columns[0].is_complete(), "{sql}: {lineage:?}");
        let blocks = query_blocks(sql, &d, schema).unwrap();
        assert!(!blocks.blocks.is_empty(), "{sql}");
    }
}

#[test]
fn full_and_left_using_keys_track_both_sides_and_refuse_render_physical() {
    let d = databricks();
    for join in ["FULL", "LEFT"] {
        let sql = format!(
            "WITH a AS (SELECT id FROM s.a), b AS (SELECT id FROM hr.b), \
             c AS (SELECT * FROM a {join} JOIN b USING (id)) \
             SELECT c.id FROM c JOIN s.d d ON d.id = c.id WHERE c.id > 5"
        );
        let lineage = partial_lineage(&sql, &d, |_, _, _| None).unwrap();
        assert!(lineage.columns[0].is_complete(), "{join}: {lineage:?}");
        assert_eq!(
            source_names(&lineage.columns[0].sources),
            ["hr.b.id", "s.a.id"],
            "{join}"
        );
        // `render_physical` intentionally refuses merged USING keys (`blocks.rs` contract).
        let blocks = query_blocks(&sql, &d, |_, _, _| None).unwrap();
        let where_node = blocks.blocks[0].where_[0].node;
        assert_eq!(
            render_physical(&blocks, 0, where_node, short),
            Err(NotPhysical::Column("c.id".to_owned())),
            "{join}"
        );
    }
}

#[test]
fn duplicate_short_names_report_ambiguity_and_resolve_when_qualified() {
    let d = databricks();
    let from = "FROM s.sal JOIN hr.sal ON hr.sal.id = s.sal.id";
    let ambig = partial_lineage(&format!("SELECT sal.x AS k {from}"), &d, |_, _, _| None).unwrap();
    assert!(!ambig.columns[0].is_complete());
    assert!(
        ambig.columns[0]
            .unresolved
            .iter()
            .any(|u| matches!(u, Unresolved::Ambiguous { .. })),
        "{ambig:?}"
    );
    for table in ["s.sal", "hr.sal"] {
        let sql = format!("SELECT {table}.x AS k {from}");
        let found = partial_lineage(&sql, &d, |_, _, _| None).unwrap();
        assert!(found.columns[0].is_complete(), "{sql}");
        assert_eq!(
            source_names(&found.columns[0].sources),
            [format!("{table}.x")]
        );
    }

    // CTE + table sharing short name `sal`.
    let cte = "WITH sal AS (SELECT a AS x, id FROM s.t) ";
    let ambig_cte = partial_lineage(
        &format!("{cte}SELECT sal.x AS k FROM sal JOIN hr.sal ON hr.sal.id = sal.id"),
        &d,
        |_, _, _| None,
    )
    .unwrap();
    assert!(!ambig_cte.columns[0].is_complete());
    let qualified = partial_lineage(
        &format!("{cte}SELECT hr.sal.x AS k FROM sal JOIN hr.sal ON hr.sal.id = sal.id"),
        &d,
        |_, _, _| None,
    )
    .unwrap();
    assert!(qualified.columns[0].is_complete());
    assert_eq!(source_names(&qualified.columns[0].sources), ["hr.sal.x"]);
}

#[test]
fn ambiguous_qualified_star_reports_ambiguity_without_picking_a_side() {
    let d = databricks();
    for from in ["hr.sal JOIN sal ON true", "sal JOIN hr.sal ON true"] {
        let sql = format!(
            "WITH sal AS (SELECT a AS x, id FROM s.t), \
             c AS (SELECT sal.* FROM {from}) \
             SELECT upper(x) AS k FROM c WHERE x = 1"
        );
        let found = partial_lineage(&sql, &d, |_, _, _| None).unwrap();
        assert!(!found.columns[0].is_complete(), "{sql}: {found:?}");
        assert!(found.columns[0].sources.is_empty(), "{sql}: {found:?}");
        assert!(
            found.columns[0].unresolved.iter().any(|u| matches!(
                u,
                Unresolved::Ambiguous { column, candidates }
                    if column == "x"
                        && candidates.iter().any(|c| c == "hr.sal")
                        && candidates.iter().any(|c| c == "sal")
            )),
            "{sql}: {found:?}"
        );
        let blocks = query_blocks(&sql, &d, |_, _, _| None).unwrap();
        let where_pred = blocks.blocks.iter().flat_map(|b| &b.where_).next().unwrap();
        let block_idx = blocks
            .blocks
            .iter()
            .position(|b| b.where_.iter().any(|p| p.node == where_pred.node))
            .unwrap();
        assert!(!where_pred.complete, "{sql}: {where_pred:?}");
        assert!(!where_pred.columns.is_empty(), "{sql}: {where_pred:?}");
        assert!(
            where_pred.columns.iter().all(|c| !c.direct),
            "{sql}: {where_pred:?}"
        );
        assert!(
            matches!(
                render_physical(&blocks, block_idx, where_pred.node, short),
                Err(NotPhysical::Column(_))
            ),
            "{sql}: {blocks:?}"
        );
    }

    for (sql, expected) in [
        (
            "SELECT sal.* FROM hr.sal JOIN sal ON true",
            ["hr.sal.*", "sal.*"],
        ),
        (
            "SELECT sal.* FROM s.sal JOIN hr.sal ON true",
            ["hr.sal.*", "s.sal.*"],
        ),
    ] {
        let found = partial_lineage(sql, &d, |_, _, _| None).unwrap();
        assert_eq!(found.columns.len(), 1, "{sql}: {found:?}");
        assert_eq!(found.columns[0].name, "*", "{sql}: {found:?}");
        assert!(!found.columns[0].is_complete(), "{sql}: {found:?}");
        assert_eq!(source_names(&found.columns[0].sources), expected, "{sql}");
        assert!(
            found.columns[0]
                .unresolved
                .iter()
                .any(|u| matches!(u, Unresolved::Ambiguous { .. })),
            "{sql}: {found:?}"
        );
    }

    for sql in [
        "SELECT x.* FROM s1.x, s2.x",
        "SELECT struct(x.*) FROM s1.x, s2.x",
    ] {
        let found = partial_lineage(sql, &d, |_, _, _| None).unwrap();
        assert!(!found.columns[0].is_complete(), "{sql}: {found:?}");
        assert_eq!(
            source_names(&found.columns[0].sources),
            ["s1.x.*", "s2.x.*"],
            "{sql}"
        );
        assert!(
            found.columns[0]
                .unresolved
                .iter()
                .any(|u| matches!(u, Unresolved::Ambiguous { .. })),
            "{sql}: {found:?}"
        );
    }

    let qualified = partial_lineage(
        "WITH sal AS (SELECT a AS x, id FROM s.t), \
         c AS (SELECT hr.sal.* FROM hr.sal JOIN sal ON true) \
         SELECT x FROM c",
        &d,
        |_, _, _| None,
    )
    .unwrap();
    assert!(qualified.columns[0].is_complete(), "{qualified:?}");
    assert_eq!(source_names(&qualified.columns[0].sources), ["hr.sal.x"]);

    for sql in [
        "SELECT struct(sal.*) AS s FROM hr.sal JOIN sal ON true",
        "SELECT sal.* EXCEPT (id) FROM hr.sal JOIN sal ON true",
    ] {
        let found = partial_lineage(sql, &d, |_, _, _| None).unwrap();
        assert_eq!(found.columns.len(), 1, "{sql}: {found:?}");
        assert!(!found.columns[0].is_complete(), "{sql}: {found:?}");
        assert_eq!(
            source_names(&found.columns[0].sources),
            ["hr.sal.*", "sal.*"],
            "{sql}"
        );
        assert!(
            found.columns[0]
                .unresolved
                .iter()
                .any(|u| matches!(u, Unresolved::Ambiguous { .. })),
            "{sql}: {found:?}"
        );
    }

    let schema = |_: Option<&str>, _: Option<&str>, table: &str| match table {
        "sal" => Some(ferrosql::partial_lineage::TableSchema {
            complete: true,
            columns: [("id".into(), None), ("pay".into(), None)].into(),
        }),
        _ => None,
    };
    let self_join =
        partial_lineage("SELECT sal.* FROM s.sal JOIN s.sal ON true", &d, schema).unwrap();
    assert_eq!(self_join.columns.len(), 2, "{self_join:?}");
    let names: Vec<&str> = self_join.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "pay"]);
}

#[test]
fn star_except_and_identifier_calls() {
    let d = databricks();
    let sql = "WITH c AS (SELECT x AS n FROM hr.sal), d AS (SELECT id FROM s.u) \
               SELECT d.* EXCEPT (id), upper('x') AS x, c.* FROM d JOIN c ON true";
    let found = partial_lineage(sql, &d, |_, _, _| None).unwrap();
    let n_col = found.columns.iter().find(|c| c.name == "n").unwrap();
    assert_eq!(source_names(&n_col.sources), ["hr.sal.x"]);
    // `count(*)` reads rows rather than a named column, so its column sources are empty and complete.
    let agg_sql = "WITH c AS (SELECT count(*) AS n FROM hr.sal), d AS (SELECT id FROM s.u) \
                   SELECT d.* EXCEPT (id), upper('x') AS x, c.* FROM d JOIN c ON true";
    let agg = partial_lineage(agg_sql, &d, |_, _, _| None).unwrap();
    let agg_n = agg.columns.iter().find(|c| c.name == "n").unwrap();
    assert!(agg_n.is_complete(), "{agg_n:?}");

    for sql in [
        "SELECT IDENTIFIER('h.sal') AS k FROM s.t t JOIN hr.sal h ON true",
        "SELECT * FROM IDENTIFIER('s.t')",
    ] {
        let blocks = query_blocks(sql, &d, |_, _, _| None).unwrap();
        let has_gap = !blocks.incomplete.is_empty()
            || !blocks.blocks[0].unresolved.is_empty()
            || blocks.blocks[0].relations.iter().any(|r| !r.complete);
        assert!(has_gap, "{sql}: {blocks:?}");
    }
}

#[test]
fn databricks_syntax_and_comments() {
    let d = databricks();
    for sql in [
        "SELECT a DIV b FROM s.t",
        "SELECT r'raw\\nstring' FROM s.t",
        "SHOW TABLES IN s",
        "DESCRIBE TABLE s.t",
        "FROM s.t |> WHERE a > 1 |> SELECT a",
        "SELECT /*+ BROADCAST(t) */ a FROM s.t",
        "SELECT * FROM s.t WHERE a <=> b",
        "SELECT * FROM s.t WHERE a RLIKE '^x'",
        "SELECT count(*) FILTER (WHERE a > 0) FROM s.t",
        "SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY a) FROM s.t",
        "SELECT first_value(a) IGNORE NULLS OVER (ORDER BY d) FROM s.t",
        "SELECT a, b, FROM s.t",
    ] {
        let (ast, stmts) = d.parse(sql, ParserOptions::default()).unwrap();
        assert!(stmts[0].is_some(), "{sql}");
        let root = stmts[0].unwrap();
        assert!(ast.holds(root), "{sql}");
    }

    // Bare `\r` ends `--` comments in Databricks.
    let (ast, stmts) = d
        .parse(
            "SELECT 1 -- comment\r, 2 FROM s.t",
            ParserOptions::default(),
        )
        .unwrap();
    let select = stmts[0].unwrap();
    assert!(ast.is(select, Kind::Select));
    assert_eq!(ast.expressions(select).len(), 2);

    // Documented difference vs Spark runtime: `-- comment \` ends at `\n` in ferrosql (as in sqlglot),
    // NOT continuing onto the next line; OneHub's unattended_sql.rs backslash-comment guard stays.
    let tokens = d.tokenize("SELECT 1 -- comment \\\nSELECT 2").unwrap();
    let second_select = tokens
        .iter()
        .position(|t| t.token_type == TokenType::SELECT && t.line == 2);
    assert!(
        second_select.is_some(),
        "expected line 2 SELECT to tokenize separately: {tokens:?}"
    );
}
