#:project ../../dotnet/Bmsuisse.Ferrosql/Bmsuisse.Ferrosql.csproj
#:property PublishAot=false

using Bmsuisse.Ferrosql;

var facts = Sql.QueryFacts("INSERT INTO archive SELECT * FROM orders WHERE year < 2020")[0];
Expect(facts.Reads.Single().Name == "orders" && facts.Writes.Single().Name == "archive");
Console.WriteLine($"reads {facts.Reads.Single().Name}, writes {facts.Writes.Single().Name}");
// literals are redacted unless Redact = false
foreach (var predicate in facts.Predicates)
    Console.WriteLine(predicate.Sql);

static void Expect(bool ok)
{
    if (!ok) throw new Exception("unexpected result");
}
