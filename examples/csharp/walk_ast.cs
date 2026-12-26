#:project ../../dotnet/Bmsuisse.Ferrosql/Bmsuisse.Ferrosql.csproj
#:property PublishAot=false

using Bmsuisse.Ferrosql;

// The tree is a flat list, the root first; each node names the index of its parent
var tree = Sql.Parse("SELECT name FROM users WHERE id = 1")[0]!;
Expect(tree[0].Class!.EndsWith("Select"));

int Depth(int i) => i == 0 ? 0 : 1 + Depth(tree[i].Parent!.Value);
for (var i = 0; i < tree.Count; i++)
{
    var label = tree[i].Class?.Split('.')[^1] ?? tree[i].Value?.ToString();
    Console.WriteLine(new string(' ', 2 * Depth(i)) + label);
}

static void Expect(bool ok)
{
    if (!ok) throw new Exception("unexpected result");
}
