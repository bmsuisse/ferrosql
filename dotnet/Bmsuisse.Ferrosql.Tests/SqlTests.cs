namespace Bmsuisse.Ferrosql.Tests;

public class SqlTests
{
    [Fact]
    public void Transpile_and_format()
    {
        Assert.Equal(
            ["SELECT name FROM users LIMIT 5"],
            Sql.Transpile("SELECT TOP 5 name FROM users", new() { Read = "tsql", Write = "postgres" }));
        Assert.Equal(["SELECT\n  a\nFROM t"], Sql.Format("select a from t", new() { Dialect = "duckdb" }));
        Assert.Equal(["SELECT a FROM t"], Sql.Format("select a from t", new() { Pretty = false }));
        Assert.Equal(["SELECT 'é😀\0'"], Sql.Transpile("SELECT 'é😀\0'"));
    }

    [Fact]
    public void Parse()
    {
        var trees = Sql.Parse("SELECT CAST(a AS STRUCT<b ARRAY<INT>>);;SELECT 1", new() { Dialect = "bigquery" });
        Assert.Equal(3, trees.Count);
        Assert.Equal("sqlglot.expressions.query.Select", trees[0]![0].Class);
        Assert.Null(trees[1]);
    }

    [Fact]
    public void Check_counts_string_indexes()
    {
        const string sql = "SELECT '😀', nmae FROM users";
        var schema = new Dictionary<string, string[]?> { ["users"] = ["id", "name"] };
        var found = Assert.Single(Sql.Check(sql, schema));
        Assert.Equal("unknown_column", found.Kind);
        Assert.Equal("nmae", sql[found.Start..found.End]);
        Assert.Equal(["name"], found.Suggestions);
        Assert.Empty(Sql.Check(sql, schema, new() { Incomplete = ["users"] }));
    }

    [Fact]
    public void PartialLineage_keeps_the_order_of_the_columns()
    {
        var columns = Sql.PartialLineage(
            "SELECT * FROM orders",
            new() { Schema = new Dictionary<string, string[]?> { ["orders"] = ["total", "id"] } });
        Assert.Equal(["total", "id"], columns.Select(c => c.Name));
        Assert.Equal(["orders.total"], columns[0].Sources);
        Assert.True(columns[0].Complete);
    }

    [Fact]
    public void QueryFacts()
    {
        var facts = Assert.Single(Sql.QueryFacts("DELETE FROM t WHERE k IN (SELECT k FROM u WHERE v = 'x')"));
        Assert.Equal(["t", "u"], facts.Reads.Select(t => t.Name));
        Assert.Equal("t", Assert.Single(facts.Writes).Name);
        Assert.DoesNotContain(facts.Predicates, p => p.Sql!.Contains("'x'"));
    }

    [Fact]
    public void Errors()
    {
        var parse = Assert.Throws<FerrosqlException>(() => Sql.Transpile("SELECT ("));
        Assert.Equal(("parse", 1), (parse.Kind, parse.Line));
        Assert.NotEmpty(parse.Errors);
        Assert.Equal("value", Assert.Throws<FerrosqlException>(
            () => Sql.Transpile("SELECT 1", new() { Read = "nope" })).Kind);
    }

    [Fact]
    public void Deep_nesting_on_a_small_stack_does_not_crash()
    {
        // A stack overflow would end the test process, no catch could help
        var thread = new Thread(() =>
        {
            foreach (var depth in new[] { 500, 100_000 })
            {
                var sql = "SELECT " + new string('(', depth) + "1" + new string(')', depth);
                try
                {
                    Sql.Transpile(sql);
                    Sql.Parse(sql);
                }
                catch (FerrosqlException e)
                {
                    Assert.NotEqual("panic", e.Kind);
                }
            }
        }, 256 * 1024);
        thread.Start();
        thread.Join();
    }

    [Fact]
    public void Templates_render_and_bind()
    {
        var tbl = "sales.users";
        var col = "u.id";
        var hostile = "x' OR '1'='1";
        var role = "admin";
        var ids = new[] { 1, 2, 3 };
        var cond = Sql.Fragment($"name = {hostile} AND role = {role:l}");

        var rendered = Sql.Render($"SELECT {col:column} FROM {tbl:table} WHERE {cond} AND id IN {ids}", "postgres");
        Assert.Equal(
            """SELECT "u"."id" FROM "sales"."users" WHERE (name = 'x'' OR ''1''=''1' AND role = 'admin') AND id IN (1, 2, 3)""",
            rendered);

        var uid = Guid.NewGuid();
        var when = new DateTime(2024, 1, 31, 12, 30, 5, DateTimeKind.Utc);
        var bound = Sql.Bind($"SELECT * FROM {tbl:i} WHERE {cond:q} AND uid = {uid} AND ts = {when} AND id IN {ids}", "postgres");
        Assert.Equal(
            """SELECT * FROM "sales.users" WHERE (name = $1 AND role = 'admin') AND uid = $2 AND ts = $3 AND id IN ($4, $5, $6)""",
            bound.Sql);
        Assert.Equal(new object?[] { hostile, uid, when, 1, 2, 3 }, bound.Params);

        Assert.Equal("SELECT @p1, @p2", Sql.Bind($"SELECT {1}, {"x"}", "tsql").Sql);
        Assert.Equal("SELECT :1, :2", Sql.Bind($"SELECT {1}, {"x"}", "oracle").Sql);
        Assert.Equal("SELECT ?, ?", Sql.Bind($"SELECT {1}, {"x"}", "databricks").Sql);
        Assert.Equal("SELECT %s, %s", Sql.Bind($"SELECT {1}, {"x"}", new BindOptions { Dialect = "postgres", ParamStyle = "%s" }).Sql);

        Assert.Equal("value", Assert.Throws<FerrosqlException>(() => Sql.Render($"SELECT * FROM {tbl}", "postgres")).Kind);
        Assert.Equal("value", Assert.Throws<FerrosqlException>(() => Sql.Bind($"SELECT 1 WHERE 1 IN {Array.Empty<int>()}", "postgres")).Kind);
    }

    [Fact]
    public void Fragment_IsEmpty()
    {
        Assert.True(Sql.Fragment($"").IsEmpty);
        Assert.True(Sql.Fragment($"   \t\n  ").IsEmpty);
        Assert.False(Sql.Fragment($"a = {1}").IsEmpty);
        Assert.False(Sql.Fragment($"TRUE").IsEmpty);
        Assert.True(Sql.WhereAll([]).IsEmpty);
        Assert.True(Sql.WhereAll([null, Sql.Fragment($"  ")]).IsEmpty);
        Assert.False(Sql.WhereAll([Sql.Fragment($"active = {true}")]).IsEmpty);
    }

    [Fact]
    public void Combinators_where_and_or_opt()
    {
        Assert.Equal(
            "SELECT * FROM t",
            Sql.Render($"SELECT * FROM t {Sql.WhereAll([])}", "postgres"));

        Assert.Equal(
            "SELECT * FROM t WHERE a = 1",
            Sql.Render($"SELECT * FROM t {Sql.WhereAll([Sql.Fragment($"a = {1}"), null, Sql.Fragment($"  ")])}", "postgres"));

        Assert.Equal(
            "SELECT * FROM t WHERE (a = 1) AND (b = 2)",
            Sql.Render($"SELECT * FROM t {Sql.WhereAll([Sql.Fragment($"a = {1}"), Sql.Fragment($"b = {2}")])}", "postgres"));

        Assert.Equal(
            "SELECT * FROM t",
            Sql.Render($"SELECT * FROM t {Sql.WhereAny([])}", "postgres"));

        Assert.Equal(
            "SELECT * FROM t WHERE x = 'only'",
            Sql.Render($"SELECT * FROM t {Sql.WhereAny([Sql.Fragment($"x = {"only"}")])}", "postgres"));

        Assert.Equal(
            "SELECT * FROM t WHERE (x = 'a') OR (x = 'b')",
            Sql.Render($"SELECT * FROM t {Sql.WhereAny([Sql.Fragment($"x = {"a"}"), Sql.Fragment($"x = {"b"}")])}", "postgres"));

        string? missingName = null;
        string? name = "alice";
        int? missingAge = null;
        int? minAge = 21;
        var optWhere = Sql.WhereAll([
            Sql.Opt(missingName, n => Sql.Fragment($"name = {n}")),
            Sql.Opt(name, n => Sql.Fragment($"name = {n}")),
            Sql.Opt(missingAge, a => Sql.Fragment($"age >= {a}")),
            Sql.Opt(minAge, a => Sql.Fragment($"age >= {a}")),
        ]);
        Assert.Equal(
            "SELECT * FROM users WHERE (name = 'alice') AND (age >= 21)",
            Sql.Render($"SELECT * FROM users {optWhere}", "postgres"));

        var nested = Sql.WhereAll([
            Sql.Fragment($"tenant_id = {7}"),
            Sql.OrAll([
                Sql.AndAll([Sql.Fragment($"role = {"admin"}"), Sql.Fragment($"active = {true}")]),
                Sql.Fragment($"owner_id = {42}"),
            ]),
        ]);
        Assert.Equal(
            "SELECT * FROM docs WHERE (tenant_id = 7) AND (((role = 'admin') AND (active = TRUE)) OR (owner_id = 42))",
            Sql.Render($"SELECT * FROM docs {nested}", "postgres"));
    }

    [Fact]
    public void Combinators_set_order_comma_and_bind_order()
    {
        var sets = Sql.SetAll([
            Sql.Opt("bob", v => Sql.Fragment($"name = {v}")),
            Sql.Opt<int>(null, v => Sql.Fragment($"age = {v}")),
            Sql.Fragment($"score = {99}"),
        ]);
        var update = Sql.Bind($"UPDATE users {sets} {Sql.WhereAll([Sql.Fragment($"id = {10}")])}", "postgres");
        Assert.Equal("UPDATE users SET name = $1, score = $2 WHERE id = $3", update.Sql);
        Assert.Equal(new object?[] { "bob", 99, 10 }, update.Params);

        var hostileCol = "a; DROP TABLE users --";
        var order = Sql.OrderBy([Sql.Asc("u.created_at"), Sql.Desc(hostileCol)]);
        var cols = Sql.CommaAll([
            Sql.Fragment($"{"u.id":column}"),
            null,
            Sql.Fragment($"{"u.name":column}"),
        ]);
        var bound = Sql.Bind(
            $"SELECT {cols} FROM users AS u {Sql.WhereAll([Sql.Fragment($"a = {1}"), Sql.OrAll([Sql.Fragment($"b = {2}"), Sql.Fragment($"c = {3}")])])} {order} LIMIT {5}",
            "postgres");
        Assert.Equal(
            """SELECT "u"."id", "u"."name" FROM users AS u WHERE (a = $1) AND ((b = $2) OR (c = $3)) ORDER BY "u"."created_at" ASC, "a; DROP TABLE users --" DESC LIMIT $4""",
            bound.Sql);
        Assert.Equal(new object?[] { 1, 2, 3, 5 }, bound.Params);
    }

    [Fact]
    public void Trailing_line_comment_guard_prevents_swallowing()
    {
        var where = Sql.WhereAll([
            Sql.Fragment($"a = {1} -- trailing"),
            Sql.Fragment($"b = {2}"),
        ]);
        var rendered = Sql.Render($"SELECT * FROM t {where}", "postgres");
        Assert.Contains("b = 2", rendered);

        var single = Sql.WhereAll([Sql.Fragment($"a = {1} -- end")]);
        var withLimit = Sql.Bind($"SELECT * FROM t {single} LIMIT {10}", "postgres");
        Assert.Contains("LIMIT $2", withLimit.Sql);
        Assert.Equal(new object?[] { 1, 10 }, withLimit.Params);
    }
}
