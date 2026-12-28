import ferrosql

# Needs Python 3.14+ for the t-string.
name: str | None = "alice"
min_age: int | None = None
role = "admin"

w = ferrosql.where_all([
    ferrosql.opt(name, lambda n: t"name = {n}"),
    ferrosql.opt(min_age, lambda a: t"age >= {a}"),
    ferrosql.or_all([t"role = {role}", t"staff = {True}"]),
])
o = ferrosql.order_by([ferrosql.asc("name"), ferrosql.desc("id")])
sql, params = ferrosql.bind(t"SELECT id, name FROM users {w} {o}", dialect="postgres")
assert sql == (
    'SELECT id, name FROM users WHERE (name = $1) AND ((role = $2) OR (staff = $3)) ORDER BY "name" ASC, "id" DESC'
)
assert params == ["alice", "admin", True]

updates = ferrosql.set_all([ferrosql.opt(name, lambda n: t"name = {n}")])
if not updates.is_empty():
    upd_sql, upd_params = ferrosql.bind(t"UPDATE users {updates} WHERE id = {42}", dialect="postgres")
    assert upd_sql == "UPDATE users SET name = $1 WHERE id = $2"
    assert upd_params == ["alice", 42]
