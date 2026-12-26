//! Sources behind `STREAM`, parentheses, generators, `*` and `UNION BY NAME`, over `s.a(id, x)` and
//! `s.b(id, y)`, and `s.c(id, x, z)`.

use ferrosql::blocks::query_blocks;
use ferrosql::dialects::Dialect;
use ferrosql::partial_lineage::{NamedTables, TableSchema, partial_lineage};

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
