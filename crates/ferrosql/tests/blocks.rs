//! `query_blocks` and `render_physical`, on made-up queries.

use ferrosql::ast::Kind;
use ferrosql::blocks::{
    Block, JoinKind, LineageOptions, NotPhysical, QueryBlocks, RelationKind, query_blocks,
    query_blocks_of, query_blocks_with, render_physical,
};
use ferrosql::dialects::Dialect;
use ferrosql::facts::query_facts;
use ferrosql::parser::ParserOptions;
use ferrosql::partial_lineage::SourceColumn;

fn blocks(sql: &str) -> QueryBlocks {
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    query_blocks(sql, &dialect, |_, _, _| None).unwrap()
}

fn short(c: &SourceColumn) -> Option<String> {
    Some(format!("{}.{}", c.table, c.column))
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

/// The first conjunct of `WHERE` of the root block, over `WITH ... AS c`.
fn rendered(body: &str, condition: &str) -> Result<String, NotPhysical> {
    let found = blocks(&format!(
        "WITH c AS ({body}) SELECT 1 FROM c WHERE {condition}"
    ));
    render_physical(&found, 0, found.blocks[0].where_[0].node, short)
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
    // Double parentheses make a set operation of its own, and still count
    let found = blocks("((SELECT 1 UNION SELECT 2)) UNION SELECT 3");
    let branches: Vec<_> = found.blocks.iter().map(|b| b.set_branch).collect();
    assert_eq!(branches, [Some(0), Some(1), Some(2)]);
    let found = blocks("SELECT a, *, b FROM s.t GROUP BY 1, 2, 3");
    let block = &found.blocks[0];
    assert_eq!(block.group_by[0], block.projections[0].node);
    assert_eq!(block.unresolved.len(), 2);
    let found = blocks("SELECT a FROM s.t UNION SELECT a FROM s.u");
    assert!(found.blocks.iter().all(|b| b.is_root));
}

#[test]
fn renders_the_example() {
    let found = blocks(
        "WITH c AS (SELECT k AS id, upper(n) AS u FROM s.a) \
         SELECT 1 FROM c JOIN s.b b ON c.id = b.a_id WHERE c.u = 'x'",
    );
    let root = &found.blocks[0];
    let on = &root.joins[0].on[0];
    assert_eq!(
        render_physical(&found, 0, on.node, short).unwrap(),
        "a.k = b.a_id"
    );
    assert!(on.columns.iter().all(|c| c.direct));
    assert_eq!(
        render_physical(&found, 0, root.where_[0].node, short),
        Err(NotPhysical::Column("c.u".to_owned()))
    );
    assert!(!root.where_[0].columns[0].direct);
}

#[test]
fn renders_renames_only() {
    let through = "SELECT a.id AS x FROM (SELECT k AS id FROM s.a) AS a";
    assert_eq!(rendered(through, "x IS NULL").unwrap(), "a.k IS NULL");
    let field = "SELECT t.s.f AS x FROM s.a AS t";
    assert_eq!(rendered(field, "x.g = 1").unwrap(), "a.s.f.g = 1");
    assert_eq!(rendered("SELECT * FROM s.a", "c.k = 1").unwrap(), "a.k = 1");
    let swapped = "WITH c AS (SELECT x AS a, y AS b FROM s.t) \
                   SELECT 1 FROM c AS r(b, a) WHERE r.a = 1";
    let found = blocks(swapped);
    let node = found.blocks[0].where_[0].node;
    assert_eq!(render_physical(&found, 0, node, short).unwrap(), "t.y = 1");
    for (body, condition) in [
        ("SELECT k + 1 AS x FROM s.a", "x = 1"),
        ("SELECT max(k) AS x FROM s.a", "x = 1"),
        ("SELECT explode(k) AS x FROM s.a", "x = 1"),
        ("SELECT (SELECT k FROM s.b) AS x FROM s.a", "x = 1"),
        ("SELECT k AS x FROM s.a UNION SELECT j FROM s.b", "x = 1"),
        ("SELECT k AS x FROM s.a UNION SELECT k FROM s.b", "x = 1"),
        (
            "SELECT k AS x FROM s.a UNION SELECT upper(k) FROM s.a",
            "x = 1",
        ),
        ("SELECT k AS x FROM s.a UNION SELECT 'k'", "x = 1"),
        // Ambiguous, unknown, merged
        ("SELECT k AS x FROM s.a, s.b", "x = 1"),
        ("SELECT k AS x FROM s.a", "nope.x.y = 1 AND c.z = 1"),
        ("SELECT k AS x FROM s.a JOIN s.b USING (k)", "x = 1"),
        // `u` may be the alias or a column of `s.a`
        ("SELECT upper(n) AS v, u FROM s.a", "upper(1) = c.w"),
    ] {
        let found = rendered(body, condition);
        assert!(found.is_err(), "{body} / {condition}: {found:?}");
    }
    let alias = blocks("SELECT upper(n) AS u FROM s.a WHERE u = 'x'");
    let node = alias.blocks[0].where_[0].node;
    // Databricks does not see the alias in `WHERE`
    assert_eq!(
        render_physical(&alias, 0, node, short).unwrap(),
        "a.u = 'x'"
    );
    assert_eq!(
        rendered("SELECT k AS x FROM s.a", "EXISTS (SELECT 1 FROM c)"),
        Err(NotPhysical::Unsupported)
    );
    assert_eq!(
        render_physical(&alias, 9, node, short),
        Err(NotPhysical::NotInBlock)
    );
    let other = blocks(swapped);
    let projection = other.blocks[1].projections[0].node;
    assert_eq!(
        render_physical(&other, 0, projection, short),
        Err(NotPhysical::NotInBlock)
    );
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
        for (i, block) in found.blocks.iter().enumerate() {
            for condition in &block.where_ {
                let _ = render_physical(&found, i, condition.node, short);
            }
        }
    }
}

#[test]
fn set_operations_of_one_column_are_direct() {
    for body in [
        "SELECT k AS x FROM s.a UNION SELECT k FROM s.a",
        "SELECT k AS x FROM s.a WHERE v = 1 UNION ALL SELECT k FROM s.a UNION ALL SELECT k FROM s.a",
        "SELECT * FROM (SELECT k AS x FROM s.a UNION SELECT k AS x FROM s.a) d",
        "SELECT * FROM s.a UNION SELECT * FROM s.a",
    ] {
        let column = if body.contains("* FROM s.a") {
            "k"
        } else {
            "x"
        };
        let found = rendered(body, &format!("{column} = 1"));
        assert_eq!(found.as_deref(), Ok("a.k = 1"), "{body}");
    }
}

#[test]
fn blocks_of_a_parsed_statement() {
    let dialect = Dialect::get_or_raise("mysql").unwrap();
    let parse = |sql: &str| dialect.parse(sql, ParserOptions::default()).unwrap();
    let (ast, statements) = parse("SELECT 1; SELECT a FROM t; DELETE FROM t");
    let statements: Vec<_> = statements.into_iter().flatten().collect();
    let found = query_blocks_of(ast.clone(), statements[1], &dialect, |_, _, _| None).unwrap();
    assert!(found.incomplete.is_empty());
    assert_eq!(found.blocks[0].relations[0].alias, "t");
    assert!(query_blocks_of(ast, statements[2], &dialect, |_, _, _| None).is_err());
    let (ast, statements) = parse("SELECT a /*! FROM u */ FROM t");
    let statement = statements[0].unwrap();
    let found = query_blocks_of(ast, statement, &dialect, |_, _, _| None).unwrap();
    assert!(!found.incomplete.is_empty());
}

#[test]
fn completeness_is_per_relation() {
    let complete = |sql: &str| {
        let found = blocks(sql);
        let relations = found.blocks[0].relations.iter();
        let complete: Vec<(String, bool)> =
            relations.map(|r| (r.alias.clone(), r.complete)).collect();
        (complete, found.incomplete.len())
    };
    let pairs = |expected: &[(&str, bool)]| {
        let expected = expected.iter();
        expected
            .map(|&(a, c)| (a.to_owned(), c))
            .collect::<Vec<_>>()
    };
    // Outside of every relation
    for sql in [
        "SELECT udf_x(a) k, b FROM s.t",
        "SELECT b FROM s.t WHERE udf_x(a) = 1",
        "SELECT main.f.udf_x(a) FROM s.t",
    ] {
        assert_eq!(complete(sql), (pairs(&[("t", true)]), 1), "{sql}");
    }
    assert_eq!(complete("SELECT variant_get(a, '$') FROM s.t").1, 0);
    // Inside of one, also behind a CTE
    for sql in [
        "WITH c AS (SELECT udf_x(a) k FROM s.u) SELECT k FROM s.t, c",
        "WITH d AS (SELECT udf_x(a) k FROM s.u), c AS (SELECT k FROM d) SELECT k FROM s.t, c",
        "SELECT k FROM s.t, (SELECT a k FROM s.u WHERE udf_x(a)) c",
        "SELECT k FROM s.t, (SELECT (SELECT udf_x(1)) k FROM s.u) c",
        "SELECT k FROM s.t, udf_x(1) c",
        "SELECT k FROM s.t LATERAL VIEW udf_x(a) c AS k",
    ] {
        assert_eq!(
            complete(sql).0,
            pairs(&[("t", true), ("c", false)]),
            "{sql}"
        );
    }
}

#[test]
fn renders_without_comments() {
    let found = blocks(
        "SELECT upper(/* one */ a /* two */) = 'x' -- three\n FROM s.t \
         WHERE /* four */ a /* five */ > 1 -- six\n AND nope.b = 2 /* seven */",
    );
    let block = &found.blocks[0];
    let node = block.projections[0].node;
    assert_eq!(
        render_physical(&found, 0, node, short).unwrap(),
        "UPPER(t.a) = 'x'"
    );
    let node = block.where_[0].node;
    assert_eq!(render_physical(&found, 0, node, short).unwrap(), "t.a > 1");
}

#[test]
fn says_which_selects_are_left_out() {
    let found = blocks("SELECT a FROM t UNION SELECT a FROM u ORDER BY (SELECT max(b) FROM v)");
    assert_eq!((found.blocks.len(), found.left_out.len()), (2, 1));
    assert!(
        blocks("SELECT a FROM t WHERE a IN (SELECT b FROM u)")
            .left_out
            .is_empty()
    );
}

#[test]
fn keeps_the_parameters_of_lambdas() {
    let render = |condition: &str| rendered("SELECT k AS x, v AS arr FROM s.a", condition);
    let found = render("exists(arr, y -> y = x AND y.f > 0)");
    assert_eq!(
        found.as_deref(),
        Ok("EXISTS(a.v, y -> y = a.k AND y.f > 0)")
    );
    // A parameter hides a column of its name
    let found = render("exists(arr, x -> x > 0)");
    assert_eq!(found.as_deref(), Ok("EXISTS(a.v, x -> x > 0)"));
    let found = render("aggregate(arr, 0, (s, y) -> s + y + x, s -> s + x) > 0");
    assert_eq!(
        found.as_deref(),
        Ok("AGGREGATE(a.v, 0, (s, y) -> s + y + a.k, s -> s + a.k) > 0")
    );
    // `a.k` would read the parameter `a`
    let found = render("exists(arr, a -> a = x)");
    assert_eq!(found, Err(NotPhysical::Captured("x".to_owned())));
    // `k` stands after the `.`, so it is the field, not the parameter
    let found = render("exists(arr, k -> k = x)");
    assert_eq!(found.as_deref(), Ok("EXISTS(a.v, k -> k = a.k)"));
}

#[test]
fn using_keys_are_certain_through_renames() {
    let keys = |sql: &str| {
        let found = blocks(sql);
        let dialect = Dialect::get_or_raise("databricks").unwrap();
        let facts = query_facts(sql, &dialect, |_, _, _| None).unwrap();
        let using = &found.blocks[0].joins[0].using[0];
        let predicates = facts.statements[0].predicates.iter();
        let same = predicates.flat_map(|p| &p.columns).any(|c| c == using);
        assert!(same, "{sql}");
        let sources = using.sources.iter().map(ToString::to_string);
        (sources.collect::<Vec<_>>(), using.unresolved.is_empty())
    };
    let both = (
        vec!["g.o.customer_id".to_owned(), "g.c.id".to_owned()],
        true,
    );
    for sql in [
        "WITH o AS (SELECT customer_id AS id FROM g.o) SELECT * FROM o JOIN g.c USING (id)",
        "WITH o AS (SELECT customer_id AS id FROM g.o) SELECT 1 FROM o JOIN g.c USING (id)",
        "SELECT * FROM (SELECT customer_id AS id FROM g.o) o JOIN g.c USING (id)",
    ] {
        assert_eq!(keys(sql), both, "{sql}");
    }
    let plain = (vec!["g.o.id".to_owned(), "g.c.id".to_owned()], true);
    for select in ["*", "o.id"] {
        let sql = format!("SELECT {select} FROM g.o JOIN g.c USING (id)");
        assert_eq!(keys(&sql), plain, "{sql}");
    }
    for key in ["a + b", "upper(a)", "1"] {
        let sql =
            format!("WITH o AS (SELECT {key} AS id FROM g.o) SELECT * FROM o JOIN g.c USING (id)");
        assert!(!keys(&sql).1, "{sql}");
    }
}

/// The first key or condition of the root block over physical columns.
fn clause(sql: &str, dialect: &str) -> (Option<String>, bool) {
    let dialect = Dialect::get_or_raise(dialect).unwrap();
    let found = query_blocks(sql, &dialect, |_, _, _| None).unwrap();
    let block = &found.blocks[0];
    let conditions = block.where_.iter().chain(&block.having);
    let node = conditions
        .map(|c| c.node)
        .next()
        .or_else(|| block.group_by.first().copied())
        .unwrap();
    let rendered = render_physical(&found, 0, node, short).ok();
    (rendered, block.unresolved.is_empty())
}

#[test]
fn takes_a_name_as_the_column_where_it_cannot_be_the_alias() {
    let one = |sql: &str, expected: &str| {
        let found = clause(sql, "databricks");
        assert_eq!(found, (Some(expected.to_owned()), true), "{sql}");
    };
    one("SELECT k AS k, max(v) m FROM g.t GROUP BY k", "t.k");
    one("SELECT t.k AS k, max(v) m FROM g.t GROUP BY k", "t.k");
    one(
        "SELECT k, sum(x) AS x FROM g.t GROUP BY k HAVING sum(x) > 0",
        "SUM(t.x) > 0",
    );
    one(
        "SELECT k, sum(q) AS q FROM g.t WHERE q > 0 GROUP BY k",
        "t.q > 0",
    );
    let found = blocks("SELECT sum(x) AS x FROM g.t ORDER BY sum(x)");
    let order = found
        .ast
        .walk(found.blocks[0].node, false)
        .find(|&n| found.ast.is(n, Kind::Ordered))
        .unwrap();
    let key = found.ast.this(order).as_node().unwrap();
    assert_eq!(render_physical(&found, 0, key, short).unwrap(), "SUM(t.x)");
    let found = blocks("SELECT max(e) AS d, max_by(u, d) AS w FROM g.t");
    let w = found.blocks[0].projections[1].node;
    assert_eq!(
        render_physical(&found, 0, w, short).unwrap(),
        "MAX_BY(t.u, t.d)"
    );
}

#[test]
fn a_block_with_one_reading_is_complete() {
    let found =
        blocks("SELECT k AS k, sum(x) AS x FROM g.t WHERE x > 0 GROUP BY k HAVING sum(x) > 0");
    let block = &found.blocks[0];
    assert!(block.unresolved.is_empty(), "{:?}", block.unresolved);
    assert!(block.where_[0].complete && block.having[0].complete);
    let node = block.where_[0].node;
    assert_eq!(render_physical(&found, 0, node, short).unwrap(), "t.x > 0");
}

#[test]
fn does_not_guess_where_the_alias_is_possible() {
    let having = "SELECT k, sum(x) AS y FROM g.t GROUP BY k HAVING y > 0";
    assert_eq!(clause(having, "databricks").0, None);
    let column = &blocks(having).blocks[0].having[0].columns[0];
    assert!(column.column.sources.is_empty());
    let said = column.column.unresolved[0].to_string();
    assert_eq!(said, "'y' is a projection alias or a column of g.t");
    // Snowflake reads aliases in `WHERE`, DuckDB too
    for dialect in ["snowflake", "duckdb"] {
        let sql = "SELECT k, sum(q) AS q FROM g.t WHERE q > 0 GROUP BY k";
        assert_eq!(clause(sql, dialect).0, None, "{dialect}");
    }
    // A window over an aggregate may read its alias
    for sql in [
        "SELECT sum(x) AS x FROM g.t HAVING sum(x) OVER () > 0",
        "SELECT upper(q) AS q FROM g.t GROUP BY q HAVING max(q) > 'a'",
    ] {
        assert_eq!(clause(sql, "databricks").0, None, "{sql}");
    }
    // `ORDER BY` takes the alias before the column
    let found = blocks("SELECT upper(q) AS q FROM (SELECT q FROM g.t) ORDER BY q");
    let order = found
        .ast
        .walk(found.blocks[0].node, false)
        .find(|&n| found.ast.is(n, Kind::Ordered))
        .unwrap();
    let key = found.ast.this(order).as_node().unwrap();
    assert!(render_physical(&found, 0, key, short).is_err());
}

#[test]
fn spark_correlated_ref_across_open_inner_is_not_physical() {
    use ferrosql::partial_lineage::TableSchema;

    let databricks = Dialect::get_or_raise("databricks").unwrap();
    let duckdb = Dialect::get_or_raise("duckdb").unwrap();
    let lateral =
        "SELECT l.v AS o FROM pub.t t JOIN LATERAL (SELECT t.k AS v FROM hr.sal) l ON true";
    let scalar = "SELECT (SELECT t.k FROM hr.sal) AS o FROM pub.t t";

    for sql in [lateral, scalar] {
        let found = query_blocks(sql, &databricks, |_, _, _| None).unwrap();
        let inner = &found.blocks[1];
        let proj = inner.projections[0].node;
        assert!(
            render_physical(&found, 1, proj, short).is_err(),
            "inner projection should not render: {sql}"
        );
        if sql == lateral {
            let l_rel = found.blocks[0]
                .relations
                .iter()
                .find(|r| r.alias == "l")
                .unwrap();
            assert!(!l_rel.complete, "{l_rel:?}");
            let mut tables: Vec<String> = l_rel.tables.iter().map(ToString::to_string).collect();
            tables.sort();
            assert_eq!(tables, ["hr.sal", "pub.t"]);
            let root_proj = found.blocks[0].projections[0].node;
            assert!(render_physical(&found, 0, root_proj, short).is_err());
        }
        // Complete inner schema without `t` keeps the correlated ref complete and renderable
        let known = query_blocks(sql, &databricks, |_, _, table| {
            (table == "sal").then(|| TableSchema {
                columns: vec![("a".into(), None), ("b".into(), None)],
                complete: true,
            })
        })
        .unwrap();
        assert_eq!(
            render_physical(&known, 1, known.blocks[1].projections[0].node, short).as_deref(),
            Ok("t.k"),
            "{sql}"
        );
        // DuckDB has no struct-column shadowing over an outer relation
        let duck = query_blocks(sql, &duckdb, |_, _, _| None).unwrap();
        assert_eq!(
            render_physical(&duck, 1, duck.blocks[1].projections[0].node, short).as_deref(),
            Ok("t.k"),
            "{sql}"
        );
    }

    // Ordinary same-scope join with open `hr.sal` stays complete and renderable
    let join = query_blocks(
        "SELECT t.k AS o FROM pub.t t JOIN hr.sal s ON t.id = s.id",
        &databricks,
        |_, _, _| None,
    )
    .unwrap();
    let on = join.blocks[0].joins[0].on[0].node;
    assert_eq!(
        render_physical(&join, 0, on, short).as_deref(),
        Ok("t.id = sal.id")
    );
    let proj = join.blocks[0].projections[0].node;
    assert_eq!(render_physical(&join, 0, proj, short).as_deref(), Ok("t.k"));
}

#[test]
fn group_by_does_not_treat_qualified_alias_as_bare_column() {
    let databricks = Dialect::get_or_raise("databricks").unwrap();

    // Issue #3 repro 1: a.k.x AS x must not shadow h.x (hr.sal.pay) in GROUP BY x
    let sql = "SELECT a.k.x AS x, count(*) AS n \
               FROM pub.a a \
               JOIN (SELECT pay AS x FROM hr.sal) h ON true \
               GROUP BY x";
    let found = query_blocks(sql, &databricks, |_, _, _| None).unwrap();
    let block = &found.blocks[0];
    assert!(block.unresolved.is_empty(), "{:?}", block.unresolved);
    assert_eq!(
        render_physical(&found, 0, block.group_by[0], short).as_deref(),
        Ok("sal.pay")
    );

    // Issue #3 repro 2: a.x AS x must not resolve ambiguous GROUP BY x
    let sql = "SELECT a.x AS x, count(*) AS n \
               FROM (SELECT id AS x FROM pub.a) a \
               JOIN (SELECT pay AS x FROM hr.sal) h ON true \
               GROUP BY x";
    let found = query_blocks(sql, &databricks, |_, _, _| None).unwrap();
    let block = &found.blocks[0];
    assert!(
        render_physical(&found, 0, block.group_by[0], short).is_err(),
        "ambiguous GROUP BY x must not render as pub.a.id"
    );

    // Qualified struct field a.k.x AS x on a single open table is unresolved in GROUP BY x
    let sql = "SELECT a.k.x AS x, count(*) AS n FROM pub.a a GROUP BY x";
    let found = query_blocks(sql, &databricks, |_, _, _| None).unwrap();
    let block = &found.blocks[0];
    assert!(!block.unresolved.is_empty(), "{block:?}");
}

#[test]
fn shadowed_condition_includes_shadowing_relations() {
    let databricks = Dialect::get_or_raise("databricks").unwrap();
    let cases = [
        (
            "SELECT 1 FROM pub.t t JOIN (SELECT pay AS t FROM hr.sal) c ON true WHERE t.k > 5",
            "where",
        ),
        (
            "SELECT 1 FROM pub.t t JOIN (SELECT pay AS t FROM hr.sal) c ON t.k > 0",
            "on",
        ),
        (
            "SELECT 1 FROM pub.t t JOIN (SELECT pay AS t FROM hr.sal) c ON true GROUP BY 1 HAVING t.k > 1",
            "having",
        ),
        (
            "SELECT 1 FROM pub.t t JOIN (SELECT pay AS t FROM hr.sal) c ON true QUALIFY t.k > 2",
            "qualify",
        ),
    ];
    for (sql, clause) in cases {
        let found = query_blocks(sql, &databricks, |_, _, _| None).unwrap();
        let block = &found.blocks[0];
        let cond = match clause {
            "where" => &block.where_[0],
            "on" => &block.joins[0].on[0],
            "having" => &block.having[0],
            _ => &block.qualify[0],
        };
        assert!(!cond.complete, "{clause}: {cond:?}");
        assert_eq!(cond.relations, [0, 1], "{clause}: {cond:?}");
        assert!(render_physical(&found, 0, cond.node, short).is_err());
    }

    // Correlated subquery: outer condition includes outer relation, inner condition includes open inner relation
    let corr = "SELECT 1 FROM pub.t t WHERE EXISTS (SELECT 1 FROM hr.sal s WHERE t.k > 5)";
    let found = query_blocks(corr, &databricks, |_, _, _| None).unwrap();
    assert!(!found.blocks[0].where_[0].complete);
    assert_eq!(found.blocks[0].where_[0].relations, [0]);
    assert!(!found.blocks[1].where_[0].complete);
    assert_eq!(found.blocks[1].where_[0].relations, [0]);
}

#[test]
fn strict_shadowing_in_query_blocks() {
    use ferrosql::partial_lineage::TableSchema;

    let databricks = Dialect::get_or_raise("databricks").unwrap();
    let duckdb = Dialect::get_or_raise("duckdb").unwrap();
    let strict = LineageOptions {
        strict_shadowing: true,
    };

    let sql = "SELECT t.k AS o FROM pub.t, hr.sal WHERE t.k > 5";
    let found = query_blocks_with(sql, &databricks, |_, _, _| None, strict).unwrap();
    let block = &found.blocks[0];
    assert!(!block.where_[0].complete);
    assert_eq!(block.where_[0].relations, [0, 1]);
    assert!(!block.where_[0].columns[0].direct);
    assert!(render_physical(&found, 0, block.projections[0].node, short).is_err());
    assert!(render_physical(&found, 0, block.where_[0].node, short).is_err());

    // Default mode leaves ordinary schema-less joins sharp
    let default = query_blocks(sql, &databricks, |_, _, _| None).unwrap();
    assert!(default.blocks[0].where_[0].complete);
    assert_eq!(default.blocks[0].where_[0].relations, [0]);
    assert_eq!(
        render_physical(&default, 0, default.blocks[0].projections[0].node, short).as_deref(),
        Ok("t.k")
    );

    // `relations_at` visibility: SEMI-joined `hr.a` is visible in its own ON, not in WHERE
    let semi = "SELECT t.k FROM pub.t t LEFT SEMI JOIN hr.a a ON t.id = a.id WHERE t.k > 5";
    let found = query_blocks_with(semi, &databricks, |_, _, _| None, strict).unwrap();
    assert!(!found.blocks[0].joins[0].on[0].complete);
    assert_eq!(found.blocks[0].joins[0].on[0].relations, [0, 1]);
    assert!(found.blocks[0].where_[0].complete);
    assert_eq!(found.blocks[0].where_[0].relations, [0]);

    // Negative control: single open table
    let single = "SELECT t.k FROM pub.t WHERE t.k > 5";
    let found = query_blocks_with(single, &databricks, |_, _, _| None, strict).unwrap();
    assert!(found.blocks[0].where_[0].complete);
    assert_eq!(
        render_physical(&found, 0, found.blocks[0].where_[0].node, short).as_deref(),
        Ok("t.k > 5")
    );

    // Negative control: closed sibling without `t`
    let closed_sal = query_blocks_with(
        sql,
        &databricks,
        |_, _, table| {
            (table == "sal").then(|| TableSchema {
                columns: vec![("a".into(), None), ("b".into(), None)],
                complete: true,
            })
        },
        strict,
    )
    .unwrap();
    assert!(closed_sal.blocks[0].where_[0].complete);
    assert_eq!(closed_sal.blocks[0].where_[0].relations, [0]);

    // Negative control: pub.t known to have `k`
    let known_k = query_blocks_with(
        sql,
        &databricks,
        |_, _, table| {
            (table == "t").then(|| TableSchema {
                columns: vec![("k".into(), None)],
                complete: false,
            })
        },
        strict,
    )
    .unwrap();
    assert!(known_k.blocks[0].where_[0].complete);
    assert_eq!(known_k.blocks[0].where_[0].relations, [0]);

    // Negative control: DuckDB has no struct-column shadowing
    let duck = query_blocks_with(sql, &duckdb, |_, _, _| None, strict).unwrap();
    assert!(duck.blocks[0].where_[0].complete);
    assert_eq!(duck.blocks[0].where_[0].relations, [0]);
}
