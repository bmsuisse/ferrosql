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
}
