#:project ../../dotnet/Bmsuisse.Ferrosql/Bmsuisse.Ferrosql.csproj
#:property PublishAot=false

using Bmsuisse.Ferrosql;

var sql = Sql.Format("select id, total from orders where total > 10", new() { Dialect = "duckdb" });
Expect(sql[0] == "SELECT\n  id,\n  total\nFROM orders\nWHERE\n  total > 10");
Console.WriteLine(sql[0]);

static void Expect(bool ok)
{
    if (!ok) throw new Exception("unexpected result");
}
