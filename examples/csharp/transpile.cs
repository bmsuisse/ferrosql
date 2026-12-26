#:project ../../dotnet/Bmsuisse.Ferrosql/Bmsuisse.Ferrosql.csproj
#:property PublishAot=false

using Bmsuisse.Ferrosql;

var duckdb = Sql.Transpile(
    "SELECT DATE_TRUNC('month', ordered_at), IFNULL(amount, 0) FROM orders",
    new() { Read = "snowflake", Write = "duckdb" });
Expect(duckdb[0] == "SELECT DATE_TRUNC('MONTH', ordered_at), COALESCE(amount, 0) FROM orders");
Console.WriteLine(duckdb[0]);

try
{
    Sql.Transpile("SELECT (");
    throw new Exception("expected a parse error");
}
catch (FerrosqlException e)
{
    Expect(e.Kind == "parse");
    Console.WriteLine($"{e.Kind} error at line {e.Line}, column {e.Col}");
}

static void Expect(bool ok)
{
    if (!ok) throw new Exception("unexpected result");
}
