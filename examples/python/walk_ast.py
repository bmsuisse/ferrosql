from ferrosql import exp, parse_one

tree = parse_one("SELECT a, b + 1 AS c FROM db.t WHERE a > 0")

assert [table.sql() for table in tree.find_all(exp.Table)] == ["db.t"]
assert [column.name for column in tree.find_all(exp.Column)] == ["a", "b", "a"]
assert tree.find(exp.Add).sql() == "b + 1"
assert [projection.alias_or_name for projection in tree.selects] == ["a", "c"]


def rename(node):
    if isinstance(node, exp.Column) and node.name == "a":
        return exp.column("alpha")
    return node


# transform and the builder methods return a copy
assert tree.transform(rename).sql() == "SELECT alpha, b + 1 AS c FROM db.t WHERE alpha > 0"
assert tree.where("b < 5").limit(3).sql() == (
    "SELECT a, b + 1 AS c FROM db.t WHERE a > 0 AND b < 5 LIMIT 3"
)
assert tree.sql() == "SELECT a, b + 1 AS c FROM db.t WHERE a > 0"

# replace edits the tree itself
tree.find(exp.Add).replace(exp.column("d"))
assert tree.sql() == "SELECT a, d AS c FROM db.t WHERE a > 0"
