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
}
