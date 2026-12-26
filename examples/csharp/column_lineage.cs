#:project ../../dotnet/Bmsuisse.Ferrosql/Bmsuisse.Ferrosql.csproj
#:property PublishAot=false

using Bmsuisse.Ferrosql;

var columns = Sql.PartialLineage(
    "WITH c AS (SELECT amount + tax AS gross FROM orders) SELECT SUM(gross) AS total FROM c",
    new() { Schema = new Dictionary<string, string[]?> { ["orders"] = ["amount", "tax"] } });
Expect(columns[0].Sources.Order().SequenceEqual(["orders.amount", "orders.tax"]));

foreach (var column in columns)
    Console.WriteLine($"{column.Name} <- {string.Join(", ", column.Sources)}");

static void Expect(bool ok)
{
    if (!ok) throw new Exception("unexpected result");
}
