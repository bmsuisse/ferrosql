#:project ../../dotnet/Bmsuisse.Ferrosql/Bmsuisse.Ferrosql.csproj
#:property PublishAot=false

using Bmsuisse.Ferrosql;

var sql = Sql.Transpile("SELECT TOP 5 name FROM users", new() { Read = "tsql", Write = "postgres" });
Expect(sql[0] == "SELECT name FROM users LIMIT 5");
Console.WriteLine(sql[0]);

var schema = new Dictionary<string, string[]?> { ["users"] = ["id", "name"] };
var problem = Sql.Check("SELECT nmae FROM users", schema)[0];
Expect(problem.Suggestions.SequenceEqual(["name"]));
Console.WriteLine(problem.Message);

static void Expect(bool ok)
{
    if (!ok) throw new Exception("unexpected result");
}
