//! `query_blocks`, on made-up queries.

use ferrosql::blocks::{Block, JoinKind, QueryBlocks, RelationKind, query_blocks};
use ferrosql::dialects::Dialect;

fn blocks(sql: &str) -> QueryBlocks {
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    query_blocks(sql, &dialect, |_, _, _| None).unwrap()
}

fn tables(block: &Block) -> Vec<(String, RelationKind, String)> {
    let relations = block.relations.iter();
    relations
        .map(|r| {
            assert!(r.complete);
            let tables: Vec<String> = r.tables.iter().map(ToString::to_string).collect();
            (r.alias.clone(), r.kind, tables.join(","))
        })
        .collect()
}

#[test]
fn blocks_relations_and_joins() {
    let found = blocks(
        "WITH c AS (SELECT k FROM s.a) \
         SELECT c.k, (SELECT max(z) FROM s.z) AS m \
         FROM c \
         LEFT JOIN (SELECT k, v FROM s.b) AS d ON c.k = d.k AND (d.v > 0 AND c.k IS NOT NULL) \
         INNER JOIN s.e USING (k) \
         LEFT ANTI JOIN s.f AS f ON f.k = c.k \
         CROSS JOIN s.g \
         WHERE EXISTS (SELECT 1 FROM s.h AS h WHERE h.k = d.k)",
    );
    assert!(found.incomplete.is_empty());
    let root = &found.blocks[0];
    assert!(root.is_root && root.parent.is_none() && root.name.is_none());
    let expected = [
        ("c", RelationKind::Cte, "s.a"),
        ("d", RelationKind::Derived, "s.b"),
        ("e", RelationKind::Table, "s.e"),
        ("f", RelationKind::Table, "s.f"),
        ("g", RelationKind::Table, "s.g"),
    ];
    let expected = expected.map(|(a, k, t)| (a.to_owned(), k, t.to_owned()));
    assert_eq!(tables(root), expected);
    let joins: Vec<_> = root.joins.iter().map(|j| (j.kind, j.relation)).collect();
    assert_eq!(
        joins,
        [
            (JoinKind::Left, Some(1)),
            (JoinKind::Inner, Some(2)),
            (JoinKind::Anti, Some(3)),
            (JoinKind::Cross, Some(4)),
        ]
    );
    let on: Vec<_> = root.joins[0].on.iter().map(|c| &c.relations[..]).collect();
    assert_eq!(on, [&[0, 1][..], &[1], &[0]]);
    assert_eq!(root.joins[1].using[0].name, "k");
    // The correlated column of the subquery
    assert_eq!(root.where_[0].relations, [1]);
    assert!(root.projections[1].subquery && !root.projections[1].aggregate);
    let inner: Vec<_> = found.blocks[1..]
        .iter()
        .map(|b| (b.name.as_deref(), b.parent, b.is_root))
        .collect();
    assert_eq!(inner.len(), 4);
    assert!(inner.contains(&(Some("c"), Some(0), false)));
    assert!(inner.contains(&(Some("d"), Some(0), false)));
}

#[test]
fn groups_projections_and_set_operations() {
    let found = blocks(
        "SELECT a AS x, upper(b) AS y, sum(sum(c)) OVER () AS w, count(*) AS n, \
                sum(c) OVER () AS o \
         FROM s.t GROUP BY 1, y HAVING count(*) > 1 AND max(c) < 2 \
         QUALIFY w > 1 LIMIT 5",
    );
    let block = &found.blocks[0];
    let flags: Vec<_> = block.projections.iter().map(|p| p.aggregate).collect();
    assert_eq!(flags, [false, false, true, true, false]);
    // `y` could be a column of `s.t`, which has no schema
    assert_eq!(block.group_by[0], block.projections[0].node);
    assert_ne!(block.group_by[1], block.projections[1].node);
    assert_eq!(block.unresolved.len(), 1);
    assert_eq!((block.having.len(), block.qualify.len()), (2, 1));
    assert!(block.has_windows && block.limit.is_some() && !block.distinct);

    let found = blocks("SELECT DISTINCT a, count(*) FROM s.t GROUP BY ALL");
    let block = &found.blocks[0];
    assert!(block.distinct && !block.grouping_sets);
    assert_eq!(block.group_by, [block.projections[0].node]);

    let found = blocks("SELECT a, b FROM s.t GROUP BY ROLLUP (a, b)");
    assert!(found.blocks[0].grouping_sets);
    assert_eq!(found.blocks[0].group_by.len(), 2);

    let found = blocks(
        "SELECT * FROM (SELECT a FROM s.t UNION ALL SELECT a FROM s.u UNION SELECT a FROM s.v) d",
    );
    let branches: Vec<_> = found.blocks[1..]
        .iter()
        .map(|b| (b.name.as_deref(), b.set_branch))
        .collect();
    assert_eq!(branches, [0, 1, 2].map(|i| (Some("d"), Some(i))));
    let found = blocks("SELECT a FROM s.t UNION SELECT a FROM s.u");
    assert!(found.blocks.iter().all(|b| b.is_root));
}

#[test]
fn takes_queries_only_and_never_panics() {
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    for sql in ["DELETE FROM t", "", "SELECT 1; SELECT 2", "SELECT ("] {
        assert!(
            query_blocks(sql, &dialect, |_, _, _| None).is_err(),
            "{sql}"
        );
    }
    for sql in [
        "INSERT INTO s.u SELECT a FROM s.t",
        "CREATE VIEW v AS SELECT a FROM s.t",
        "SELECT * FROM s.t PIVOT (sum(a) FOR b IN ('x'))",
        "SELECT * FROM s.t LATERAL VIEW explode(a) e AS v WHERE v = 1",
        "SELECT * FROM s.t NATURAL JOIN s.u GROUP BY 9",
        "WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM r) SELECT n FROM r",
        "SELECT * FROM (s.a JOIN s.b ON a.k = b.k) JOIN s.c ON c.k = a.k",
        "SELECT * FROM t AS a, t AS a WHERE a.x = 1",
    ] {
        let found = query_blocks(sql, &dialect, |_, _, _| None).unwrap();
        assert!(!found.blocks.is_empty());
    }
}
