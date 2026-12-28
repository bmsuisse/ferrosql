//! Sources behind `STREAM`, parentheses, generators, `*` and `UNION BY NAME`, over `s.a(id, x)` and
//! `s.b(id, y)`, and `s.c(id, x, z)`.

use ferrosql::blocks::query_blocks;
use ferrosql::dialects::Dialect;
use ferrosql::partial_lineage::{
    LineageOptions, NamedTables, TableSchema, partial_lineage, partial_lineage_with,
};

fn tables(dialect: &Dialect) -> NamedTables {
    let schema = |columns: [&str; 2]| TableSchema {
        columns: columns.map(|c| (c.to_owned(), None)).to_vec(),
        complete: true,
    };
    let third = TableSchema {
        columns: ["id", "x", "z"].map(|c| (c.to_owned(), None)).to_vec(),
        complete: true,
    };
    let tables = [
        ("s.a", schema(["id", "x"])),
        ("s.b", schema(["id", "y"])),
        ("s.c", third),
    ];
    NamedTables::new(tables, dialect)
}

/// Each output as `name=sources`, with `?` for a gap.
fn outputs(sql: &str) -> String {
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    let tables = tables(&dialect);
    let found = partial_lineage(sql, &dialect, |c, d, n| tables.get(c, d, n)).unwrap();
    let columns = found.columns.iter().map(|column| {
        let sources = column.sources.iter().map(ToString::to_string);
        let gap = (!column.is_complete()).then(|| "?".to_owned());
        let sources: Vec<_> = sources.chain(gap).collect();
        format!("{}={}", column.name, sources.join("+"))
    });
    columns.collect::<Vec<_>>().join(" ")
}

#[test]
fn a_stream_and_parentheses_keep_their_sources() {
    for from in [
        "STREAM(s.a) h",
        "STREAM s.a h",
        "(s.a) h",
        "(s.a JOIN s.b) h",
    ] {
        let sql = format!("SELECT h.x FROM {from} JOIN s.b d ON h.id = d.id");
        assert_eq!(outputs(&sql), "x=s.a.x", "{sql}");
    }
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    for (from, expected) in [
        ("(s.a) h", 1),
        ("(s.a JOIN s.b) h", 2),
        ("STREAM(s.a) h", 1),
    ] {
        let sql = format!("SELECT 1 FROM {from} WHERE h.x = 1");
        let found = query_blocks(&sql, &dialect, |_, _, _| None).unwrap();
        assert_eq!(found.blocks[0].relations[0].tables.len(), expected, "{sql}");
    }
}

#[test]
fn a_star_in_a_call_takes_generated_columns() {
    let max = "(SELECT max(y) FROM s.b)";
    for from in [
        format!("(SELECT id, x, {max} m FROM s.a)"),
        format!("s.a LATERAL VIEW explode(array({max})) t AS z"),
    ] {
        let sql = format!("SELECT struct(*) AS v FROM {from}");
        let found = outputs(&sql);
        assert!(found.contains("s.b.y") && !found.contains('?'), "{found}");
    }
    let sql = format!("SELECT t.z FROM s.a LATERAL VIEW explode({max}) t AS z");
    assert_eq!(outputs(&sql), "z=s.b.y");
    let sql = format!("SELECT k FROM (VALUES ({max})) v(k)");
    assert_eq!(outputs(&sql), "k=s.b.y");
    let sql = "SELECT hash(*) AS v FROM s.a, LATERAL (SELECT max(y) AS m FROM s.b) t";
    assert_eq!(outputs(sql), "v=s.a.*+s.b.y+?");
}

#[test]
fn union_by_name_matches_names() {
    let sql = "SELECT x, id FROM s.a UNION BY NAME SELECT id, y FROM s.b";
    assert_eq!(outputs(sql), "x=s.a.x id=s.a.id+s.b.id y=s.b.y");
    let sql = format!("SELECT y FROM ({sql})");
    assert_eq!(outputs(&sql), "y=s.b.y");
    // Which name an engine gives an expression is not known
    let sql = "SELECT count(*) FROM s.a UNION ALL BY NAME SELECT y FROM s.b";
    assert_eq!(outputs(sql), "*=?");
}

/// Each block as its relations with their tables, and its `ON` and `WHERE` columns with sources.
fn blocks(sql: &str) -> String {
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    let found = query_blocks(sql, &dialect, |_, _, _| None).unwrap();
    let written = found.blocks.iter().map(|block| {
        let relations = block.relations.iter().map(|relation| {
            let tables: Vec<_> = relation.tables.iter().map(|t| t.name.as_str()).collect();
            format!("{}:{}", relation.alias, tables.join("+"))
        });
        let conditions = block.joins.iter().flat_map(|join| &join.on);
        let columns = conditions.chain(&block.where_).flat_map(|c| &c.columns);
        let columns = columns.map(|c| {
            let sources = c.column.sources.iter().map(ToString::to_string);
            format!(
                "{}={}",
                c.column.name,
                sources.collect::<Vec<_>>().join("+")
            )
        });
        let found: Vec<_> = relations.chain(columns).collect();
        found.join(" ")
    });
    written.collect::<Vec<_>>().join("; ")
}

#[test]
fn the_first_relation_in_parentheses_keeps_its_tables() {
    for from in [
        "(s.a JOIN s.b) h",
        "((s.a JOIN s.b)) h",
        "((SELECT x FROM s.a) y JOIN s.b) h",
        "(s.b JOIN (SELECT x FROM s.a) y) h",
        "(s.a JOIN s.b) PIVOT (sum(v) FOR k IN ('x')) h",
    ] {
        let found = blocks(&format!("SELECT h.x FROM {from}"));
        // A pivoted source is `_0`, whatever follows the `PIVOT`
        let relations = found.split(';').next().unwrap_or_default();
        assert!(relations.ends_with(":a+b"), "{from}: {found}");
    }
}

#[test]
fn joins_in_parentheses_are_listed() {
    let inner = "(s.a a JOIN s.b b ON a.i = b.i)";
    for from in [
        format!("s.c c JOIN {inner} ON c.i = a.i"),
        format!("{inner} JOIN s.c c ON c.i = a.i"),
    ] {
        let found = blocks(&format!("SELECT a.x FROM {from}"));
        for part in ["a:a ", "b:b", "a.i=s.a.i b.i=s.b.i", "c.i=s.c.i a.i=s.a.i"] {
            assert!(found.contains(part), "{from}: {found}");
        }
    }
}

#[test]
fn except_excludes_from_a_star_in_a_call() {
    let from = "FROM s.a a JOIN s.b b ON a.id = b.id";
    for call in ["count", "hash", "struct"] {
        let sql = format!("SELECT {call}(* EXCEPT (a.x)) AS n {from}");
        assert_eq!(outputs(&sql), "n=s.a.id+s.b.*", "{sql}");
    }
    let sql = format!("SELECT * EXCEPT (a.id) {from}");
    assert_eq!(outputs(&sql), "x=s.a.x id=s.b.id y=s.b.y");
    assert_eq!(outputs(&format!("SELECT count(*) AS n {from}")), "n=");
}

#[test]
fn a_star_in_a_condition_reads_every_table() {
    let found = blocks("SELECT 1 FROM s.a a JOIN s.b b ON a.i = b.i WHERE hash(*) = 1");
    assert!(found.ends_with("*=s.a.*+s.b.*"), "{found}");
}

#[test]
fn a_pivot_in_parentheses_stays_valid_and_is_not_followed() {
    for sql in [
        "SELECT k.a FROM (((t) PIVOT(SUM(a) FOR b IN ('x'))) AS k)",
        "SELECT * FROM ((s.a) PIVOT (max(x) FOR id IN (1))) AS k",
    ] {
        assert!(outputs(sql).ends_with("=?"), "{sql}: {}", outputs(sql));
        let dialect = Dialect::get_or_raise("databricks").unwrap();
        query_blocks(sql, &dialect, |_, _, _| None).unwrap();
    }
}

#[test]
fn joins_behind_aliased_parentheses_are_not_followed() {
    let from = "FROM (((SELECT id FROM s.a) r1 JOIN s.b r2 ON 1 = 1) r6) r7";
    assert_eq!(outputs(&format!("SELECT * {from}")), "*=?");
    assert_eq!(outputs(&format!("SELECT hash(*) AS h {from}")), "h=?");
}

#[test]
fn except_of_one_side_of_a_joined_column() {
    let from = "FROM s.a a JOIN s.b b USING (id)";
    let sql = format!("SELECT * EXCEPT (a.id) {from}");
    assert_eq!(outputs(&sql), "x=s.a.x y=s.b.y");
    assert_eq!(outputs(&format!("SELECT * EXCEPT (b.id) {from}")), "*=?");
    let found = outputs(&format!("SELECT hash(* EXCEPT (a.id)) AS h {from}"));
    assert!(found.ends_with('?'), "{found}");
    let sql = "SELECT * EXCEPT (a.id) FROM (s.a a JOIN s.b b USING (id))";
    assert_eq!(outputs(sql), "*=?");
    let sql = "SELECT * EXCEPT (a.id) FROM s.a a NATURAL JOIN s.b b";
    assert_eq!(outputs(sql), "*=?");
}

#[test]
fn a_stream_with_joins_in_parentheses() {
    let with = "WITH c AS (SELECT id AS w, x FROM s.a)";
    let from = "FROM (STREAM(c) r JOIN s.a t ON 1 = 1)";
    let sql = format!("{with} SELECT * EXCEPT (r.w) {from}");
    assert_eq!(outputs(&sql), "x=s.a.x id=s.a.id x=s.a.x");
    assert_eq!(outputs(&format!("{with} SELECT r.w {from}")), "w=s.a.id");
    let sql = format!("{with} SELECT hash(* EXCEPT (r.w)) AS h {from}");
    assert_eq!(outputs(&sql), "h=s.a.x+s.a.*");
}

#[test]
fn except_in_a_call_takes_repeated_names_by_position() {
    let union = "(SELECT x, x FROM s.a UNION ALL SELECT id, z FROM s.c) r";
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    let sql = format!("SELECT struct(* EXCEPT (y)) AS v FROM {union} CROSS JOIN s.b");
    let found = partial_lineage(&sql, &dialect, |_, _, _| None).unwrap();
    let sources = found.columns[0].sources.iter().map(ToString::to_string);
    assert!(sources.collect::<Vec<_>>().contains(&"s.c.z".to_owned()));
}

#[test]
fn joins_beside_the_first_relation_in_parentheses_are_followed() {
    let sql = "SELECT r1.id FROM ((SELECT id FROM s.a) r1 JOIN s.b r2 ON r1.id = r2.id)";
    assert_eq!(outputs(sql), "id=s.a.id");
    let sql = "SELECT r.id, t.y FROM ((s.a) r JOIN s.b t ON r.id = t.id)";
    assert_eq!(outputs(sql), "id=s.a.id y=s.b.y");
}

#[test]
fn a_using_key_over_derived_and_bracketed_sources() {
    for from in [
        "s.a a JOIN (SELECT * FROM s.b) b USING (id)",
        "s.a a JOIN (s.b) b USING (id)",
    ] {
        let sql = format!("SELECT * FROM {from}");
        assert_eq!(outputs(&sql), "id=s.a.id+s.b.id x=s.a.x y=s.b.y", "{sql}");
    }
    let sql = "SELECT * FROM (s.a a JOIN s.b b USING (id)) JOIN s.c c USING (id)";
    assert_eq!(
        outputs(sql),
        "id=s.a.id+s.b.id+s.c.id x=s.a.x y=s.b.y x=s.c.x z=s.c.z"
    );
    let joins = "FROM s.a a JOIN s.b b USING (id) JOIN s.c c USING (id)";
    let dialect = Dialect::get_or_raise("duckdb").unwrap();
    let tables = tables(&dialect);
    let sql = format!("SELECT * EXCLUDE (a.id) {joins}");
    let found = partial_lineage(&sql, &dialect, |c, d, n| tables.get(c, d, n)).unwrap();
    let names: Vec<_> = found.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["x", "id", "y", "x", "z"]);
}

#[test]
fn an_alias_used_again_inside_parentheses_is_not_that_relation() {
    let inner = "((SELECT id FROM s.a) k JOIN s.b r2 ON 1 = 1) r6";
    assert_eq!(outputs(&format!("SELECT * FROM ({inner}) k")), "*=?");
    let pivot = "((SELECT id FROM s.a) k PIVOT (max(id) FOR id IN (1))) r6";
    assert_eq!(outputs(&format!("SELECT * FROM ({pivot}) k")), "*=?");
}

#[test]
fn spark_open_inner_relation_shadows_outer_qualifier() {
    use ferrosql::partial_lineage::Unresolved;

    let databricks = Dialect::get_or_raise("databricks").unwrap();
    let duckdb = Dialect::get_or_raise("duckdb").unwrap();
    let closed = |cols: &[&str]| TableSchema {
        columns: cols.iter().map(|&c| (c.to_owned(), None)).collect(),
        complete: true,
    };
    let assert_ambiguous = |sql: &str, dialect: &Dialect, schema: NamedTables, want: &[&str]| {
        let found = partial_lineage(sql, dialect, |c, d, n| schema.get(c, d, n)).unwrap();
        let col = &found.columns[0];
        assert!(!col.is_complete(), "{sql}: {col:?}");
        assert!(col.sources.is_empty(), "{sql}: {col:?}");
        match col.unresolved.as_slice() {
            [Unresolved::Ambiguous { candidates, .. }] => {
                for expected in want {
                    assert!(
                        candidates.iter().any(|c| c == expected),
                        "{sql}: missing {expected} in {candidates:?}"
                    );
                }
            }
            other => panic!("{sql}: expected Ambiguous, got {other:?}"),
        }
    };

    let lateral =
        "SELECT l.v AS o FROM pub.t t JOIN LATERAL (SELECT t.k AS v FROM hr.sal) l ON true";
    let scalar = "SELECT (SELECT t.k FROM hr.sal) AS o FROM pub.t t";
    // `partial_lineage` stops at `LATERAL` subqueries (`Unsupported`), so `lateral` is incomplete
    // with empty sources; `blocks.rs` verifies the inner `LATERAL` block directly.
    for schema in [
        NamedTables::new(Vec::<(&str, TableSchema)>::new(), &databricks),
        NamedTables::new([("pub.t", closed(&["k"]))], &databricks),
    ] {
        let col = partial_lineage(lateral, &databricks, |c, d, n| schema.get(c, d, n))
            .unwrap()
            .columns
            .remove(0);
        assert!(!col.is_complete() && col.sources.is_empty(), "{col:?}");
    }
    assert_ambiguous(
        scalar,
        &databricks,
        NamedTables::new(Vec::<(&str, TableSchema)>::new(), &databricks),
        &["hr.sal", "pub.t"],
    );
    assert_ambiguous(
        scalar,
        &databricks,
        NamedTables::new([("pub.t", closed(&["k"]))], &databricks),
        &["hr.sal", "pub.t"],
    );

    // Multi-level nesting across a closed inner + open middle relation
    let nested = "SELECT (SELECT (SELECT t.k FROM pub.c) FROM hr.sal) AS o FROM pub.t t";
    let c_only = NamedTables::new([("pub.c", closed(&["a"]))], &databricks);
    assert_ambiguous(nested, &databricks, c_only, &["hr.sal", "pub.t"]);

    // Same-scope known struct column fallback
    let same_scope = "SELECT t.k AS o FROM pub.t t JOIN (SELECT a AS t FROM hr.sal) s ON true";
    assert_ambiguous(
        same_scope,
        &databricks,
        NamedTables::new(Vec::<(&str, TableSchema)>::new(), &databricks),
        &["s", "pub.t"],
    );

    // Negative controls: closed inner without `t` -> complete pub.t.k
    let no_t = NamedTables::new([("hr.sal", closed(&["a", "b"]))], &databricks);
    let col = partial_lineage(scalar, &databricks, |c, d, n| no_t.get(c, d, n))
        .unwrap()
        .columns
        .remove(0);
    assert!(col.is_complete(), "{scalar}: {col:?}");
    assert_eq!(
        col.sources
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["pub.t.k"]
    );

    // Negative control: closed inner with `t` -> complete hr.sal.t.k
    let has_t = NamedTables::new([("hr.sal", closed(&["t", "a"]))], &databricks);
    let col = partial_lineage(scalar, &databricks, |c, d, n| has_t.get(c, d, n))
        .unwrap()
        .columns
        .remove(0);
    assert!(col.is_complete(), "{scalar}: {col:?}");
    assert_eq!(
        col.sources
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["hr.sal.t.k"]
    );

    // Negative control: DuckDB has no struct-column shadowing over an outer relation
    let col = partial_lineage(scalar, &duckdb, |_, _, _| None)
        .unwrap()
        .columns
        .remove(0);
    assert!(col.is_complete(), "{scalar}: {col:?}");
    assert_eq!(
        col.sources
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["pub.t.k"]
    );

    // Negative control: same-scope join stays sharp on pub.t.k
    let join = "SELECT t.k AS o FROM pub.t t JOIN hr.sal s ON t.id = s.id";
    let col = partial_lineage(join, &databricks, |_, _, _| None)
        .unwrap()
        .columns
        .remove(0);
    assert!(col.is_complete(), "{col:?}");
    assert_eq!(
        col.sources
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["pub.t.k"]
    );
}

#[test]
fn unqualified_ambiguous_column_with_unrelated_natural_or_using_join() {
    use ferrosql::partial_lineage::Unresolved;

    let databricks = Dialect::get_or_raise("databricks").unwrap();
    let assert_ambiguous = |sql: &str, col_name: &str, want: &[&str]| {
        let found = partial_lineage(sql, &databricks, |_, _, _| None).unwrap();
        let col = &found.columns[0];
        assert_eq!(col.name, col_name, "{sql}: {col:?}");
        assert!(!col.is_complete(), "{sql}: {col:?}");
        match col.unresolved.as_slice() {
            [Unresolved::Ambiguous { candidates, .. }] => {
                for expected in want {
                    assert!(
                        candidates.iter().any(|c| c == expected),
                        "{sql}: missing {expected} in {candidates:?}"
                    );
                }
            }
            other => panic!("{sql}: expected Ambiguous, got {other:?}"),
        }
    };

    // Issue #2 repro 1: non-key column with unrelated NATURAL JOIN
    assert_ambiguous(
        "SELECT pay \
         FROM (SELECT id, pay FROM pub.a) a \
         NATURAL JOIN (SELECT id FROM pub.c) c \
         JOIN (SELECT pay FROM hr.sal) b ON true",
        "pay",
        &["a", "b"],
    );
    // Issue #2 repro 2: USING (id) plus unrelated table joined ON true
    assert_ambiguous(
        "SELECT id \
         FROM (SELECT id FROM pub.a) a \
         JOIN (SELECT id FROM pub.c) c USING (id) \
         JOIN (SELECT id FROM hr.sal) b ON true",
        "id",
        &["a", "c", "b"],
    );
    // Two separate USING (id) groups
    assert_ambiguous(
        "SELECT id \
         FROM ((SELECT id FROM pub.a) a JOIN (SELECT id FROM pub.c) c USING (id)) \
         JOIN ((SELECT id FROM pub.d) d JOIN (SELECT id FROM pub.e) e USING (id)) ON true",
        "id",
        &["a", "c", "d", "e"],
    );
    // Positive control: merged USING (id) remains complete
    let merged = partial_lineage(
        "SELECT id FROM (SELECT id FROM pub.a) a JOIN (SELECT id FROM pub.c) c USING (id)",
        &databricks,
        |_, _, _| None,
    )
    .unwrap();
    let col = &merged.columns[0];
    assert!(col.is_complete(), "{col:?}");
    let sources: Vec<String> = col.sources.iter().map(ToString::to_string).collect();
    assert_eq!(sources, ["pub.a.id", "pub.c.id"]);
}

#[test]
fn qualified_star_checks_db_and_catalog() {
    let databricks = Dialect::get_or_raise("databricks").unwrap();
    let lineage = |sql: &str| partial_lineage(sql, &databricks, |_, _, _| None).unwrap();

    // Issue #4 repro 1a: struct star a.b.* must not bind to unrelated pub.b
    let found = lineage("SELECT a.b.* FROM (SELECT pay AS b FROM hr.sal) a JOIN pub.b ON true");
    assert_eq!(found.columns.len(), 1, "{found:?}");
    let sources: Vec<String> = found.columns[0]
        .sources
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(sources.iter().any(|s| s == "hr.sal.pay.*"), "{sources:?}");
    assert!(
        !sources.iter().any(|s| s.starts_with("pub.b")),
        "{sources:?}"
    );

    // Issue #4 repro 1b: a.b.* must not bind to derived table b
    let found = lineage("SELECT a.b.* FROM (SELECT 1 AS x) b JOIN hr.sal ON true");
    assert!(!found.columns[0].is_complete(), "{found:?}");

    // Issue #4 repro 1c: struct(a.b.*) must not bind to pub.b
    let found = lineage("SELECT struct(a.b.*) AS s FROM pub.b JOIN hr.sal ON true");
    assert!(!found.columns[0].is_complete(), "{found:?}");
    let sources: Vec<String> = found.columns[0]
        .sources
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(
        !sources.iter().any(|s| s.starts_with("pub.b")),
        "{sources:?}"
    );

    // Issue #4 repro 1d: other.t.* must not bind to pub.t
    let found = lineage("SELECT other.t.* FROM pub.t JOIN hr.sal ON true");
    assert!(!found.columns[0].is_complete(), "{found:?}");
    let sources: Vec<String> = found.columns[0]
        .sources
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(
        !sources.iter().any(|s| s.starts_with("pub.t")),
        "{sources:?}"
    );

    // Issue #4 repro 2a: pub.b.* matches only pub.b, not hr.b
    let found = lineage("SELECT pub.b.* FROM pub.b JOIN hr.b ON true");
    assert_eq!(found.columns.len(), 1, "{found:?}");
    let sources: Vec<String> = found.columns[0]
        .sources
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(sources, ["pub.b.*"]);

    // Issue #4 repro 2b: cat.pub.b.* matches only cat.pub.b, not hr.b
    let found = lineage("SELECT cat.pub.b.* FROM cat.pub.b JOIN hr.b ON true");
    assert_eq!(found.columns.len(), 1, "{found:?}");
    let sources: Vec<String> = found.columns[0]
        .sources
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(sources, ["cat.pub.b.*"]);

    // Positive control: hr.b.* matches only hr.b
    let found = lineage("SELECT hr.b.* FROM pub.b JOIN hr.b ON true");
    assert_eq!(found.columns.len(), 1, "{found:?}");
    let sources: Vec<String> = found.columns[0]
        .sources
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(sources, ["hr.b.*"]);

    // Aliased table: pub.x.* does not match pub.b AS x
    let found = lineage("SELECT pub.x.* FROM pub.b AS x JOIN hr.sal ON true");
    assert!(!found.columns[0].is_complete(), "{found:?}");
    let sources: Vec<String> = found.columns[0]
        .sources
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(
        !sources.iter().any(|s| s.starts_with("pub.b")),
        "{sources:?}"
    );
}

#[test]
fn strict_shadowing_in_partial_lineage() {
    use ferrosql::partial_lineage::Unresolved;

    let databricks = Dialect::get_or_raise("databricks").unwrap();
    let duckdb = Dialect::get_or_raise("duckdb").unwrap();
    let strict = LineageOptions {
        strict_shadowing: true,
    };
    let closed = |cols: &[&str]| TableSchema {
        columns: cols.iter().map(|&c| (c.to_owned(), None)).collect(),
        complete: true,
    };
    let assert_ambiguous = |sql: &str, schema: NamedTables, want: &[&str]| {
        let found =
            partial_lineage_with(sql, &databricks, |c, d, n| schema.get(c, d, n), strict).unwrap();
        let col = &found.columns[0];
        assert!(!col.is_complete(), "{sql}: {col:?}");
        assert!(col.sources.is_empty(), "{sql}: {col:?}");
        match col.unresolved.as_slice() {
            [Unresolved::Ambiguous { candidates, .. }] => {
                for expected in want {
                    assert!(
                        candidates.iter().any(|c| c == expected),
                        "{sql}: missing {expected} in {candidates:?}"
                    );
                }
            }
            other => panic!("{sql}: expected Ambiguous, got {other:?}"),
        }
    };
    let empty = || NamedTables::new(Vec::<(&str, TableSchema)>::new(), &databricks);

    assert_ambiguous(
        "SELECT t.k AS o FROM pub.t, hr.sal",
        empty(),
        &["hr.sal", "pub.t"],
    );
    assert_ambiguous(
        "SELECT pub.t.k AS o FROM pub.t, hr.sal",
        empty(),
        &["hr.sal", "pub.t"],
    );
    // Correlated subquery with BOTH open inner and open outer sibling
    assert_ambiguous(
        "SELECT (SELECT t.k FROM hr.inner_t) AS o FROM pub.t, hr.sib",
        empty(),
        &["hr.inner_t", "hr.sib", "pub.t"],
    );

    // Negative controls: default mode, single open table, closed sibling without `t`,
    // target knowing `k`, and DuckDB dialect.
    let assert_sharp = |sql: &str, dialect: &Dialect, schema: NamedTables, opts: LineageOptions| {
        let col = partial_lineage_with(sql, dialect, |c, d, n| schema.get(c, d, n), opts)
            .unwrap()
            .columns
            .remove(0);
        assert!(col.is_complete(), "{sql}: {col:?}");
        assert_eq!(
            col.sources
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["pub.t.k"],
            "{sql}"
        );
    };
    let two_tables = "SELECT t.k AS o FROM pub.t, hr.sal";
    assert_sharp(two_tables, &databricks, empty(), LineageOptions::default());
    assert_sharp("SELECT t.k AS o FROM pub.t", &databricks, empty(), strict);
    assert_sharp(
        two_tables,
        &databricks,
        NamedTables::new([("hr.sal", closed(&["a", "b"]))], &databricks),
        strict,
    );
    assert_sharp(
        two_tables,
        &databricks,
        NamedTables::new(
            [(
                "pub.t",
                TableSchema {
                    columns: vec![("k".to_owned(), None)],
                    complete: false,
                },
            )],
            &databricks,
        ),
        strict,
    );
    assert_sharp(
        two_tables,
        &duckdb,
        NamedTables::new(Vec::<(&str, TableSchema)>::new(), &duckdb),
        strict,
    );
}
