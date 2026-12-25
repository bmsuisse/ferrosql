"""Record what Python sqlglot's expression builders and properties return, for the Rust replay.

Usage: python3 -I tools/gen_expr_cases.py SQLGLOT_CHECKOUT OUTPUT CASES_PER_OP SEED

Each line is `expected \\t op \\t arg ...`; `crates/ferrosql-core/tests/expr_replay/mod.rs` decodes it. `expected` is a
dump of the result and of every node argument afterwards, or ERR where Python raises. Regenerate
the committed `crates/ferrosql-core/tests/data/expr_cases.tsv` with `tools/upstream.py generate`; to test more, point FERROSQL_EXPR_CASES at
a larger file. The checkout is only read.
"""

import datetime
import logging
import random
import sys
from collections import namedtuple
from decimal import Decimal
from pathlib import Path

sys.dont_write_bytecode = True
ROOT = Path(sys.argv[1])
sys.path.insert(0, str(ROOT))
logging.disable(logging.CRITICAL)

import sqlglot  # noqa: E402
from sqlglot import exp  # noqa: E402

rng = random.Random(int(sys.argv[4]))
Point = namedtuple("Point", "x y_z")


# ---- encoding -------------------------------------------------------------------------------
def esc(text):
    return "".join(
        c if "!" <= c <= "~" and c not in "%()[]=," else f"%{ord(c):x};" for c in text
    )


class At:
    """The n-th node of a tree, so that ops see nodes that have parents."""

    def __init__(self, root, n):
        self.root, self.n = root, n

    def get(self):
        return list(self.root.bfs())[self.n]


def enc(v):
    """Encode an argument as sqlglot builds it."""
    if isinstance(v, At):
        return f"@{v.n} {enc(v.root)}"
    if isinstance(v, exp.DType):
        return "d" + esc(v.value)
    if isinstance(v, exp.Expr):
        args = "".join(f" {k} {enc(x)}" for k, x in v.args.items())
        if v._type is not None:
            args += f" _type {enc(v._type)}"
        if v.comments:
            args += f" _comments {enc(list(v.comments))}"
        return f"({type(v).__name__}{args} )"
    if v is None or (isinstance(v, float) and v != v):
        return "~"
    if isinstance(v, bool):
        return "T" if v else "F"
    if isinstance(v, int):
        return f"i{v}"
    if isinstance(v, str):
        return "s" + esc(v)
    if isinstance(v, list):
        return " ".join(["[", *map(enc, v), "]"])
    raise TypeError(v)


def pyenc(v):
    """Encode a Python value handed to `convert`."""
    if isinstance(v, (exp.Expr, At)) or v is None or isinstance(v, (bool, str)):
        return enc(v)
    if isinstance(v, (int, float, Decimal)):
        return "~" if isinstance(v, float) and v != v else "n" + esc(str(v))
    if isinstance(v, bytes):
        return "b" + v.hex()
    if isinstance(v, datetime.datetime):
        zone = str(v.tzinfo) if v.tzinfo else None
        return f"D{esc(v.isoformat(sep=' '))} {enc(zone)}"
    if isinstance(v, datetime.date):
        return "y" + esc(v.strftime("%Y-%m-%d"))
    if isinstance(v, datetime.time):
        return "m" + esc(v.isoformat())
    if hasattr(v, "_fields"):
        return " ".join(["&", *(f"s{esc(k)} {pyenc(getattr(v, k))}" for k in v._fields), ";"])
    if isinstance(v, tuple):
        return " ".join(["<", *map(pyenc, v), ">"])
    if isinstance(v, list):
        return " ".join(["[", *map(pyenc, v), "]"])
    if isinstance(v, dict):
        return " ".join(["{", *(f"{pyenc(k)} {pyenc(x)}" for k, x in v.items()), "}"])
    return " ".join(["&", *(f"s{esc(k)} {pyenc(x)}" for k, x in vars(v).items()), ";"])


class Py:
    """Marks an argument as a `convert` input."""

    def __init__(self, value):
        self.value = value


# ---- dumping --------------------------------------------------------------------------------
def dump(v, container=None):
    if isinstance(v, exp.DType):
        return "d" + esc(v.value)
    if isinstance(v, exp.Expr):
        out = "(" + type(v).__name__
        if container is not None:
            linked = "^" if v.parent is container else "x"
            out += f"{linked}{v.arg_key or ''}:{'' if v.index is None else v.index}"
        out += "".join(f" {k}={dump(x, v)}" for k, x in v.args.items())
        if v._type is not None:
            out += f" _type={dump(v._type)}"
        if v.comments:
            out += " _comments=" + ",".join(map(esc, v.comments))
        return out + ")"
    if isinstance(v, list):
        return "[" + ",".join(dump(x, container) for x in v) + "]"
    return enc(v)


class Strings(list):
    pass


def result(v):
    if isinstance(v, Strings):
        return "L[" + ",".join(map(esc, v)) + "]"
    if isinstance(v, Decimal):
        return "n" + esc(str(v))
    return dump(v)


# ---- random input ---------------------------------------------------------------------------
STRINGS = ["a", "b", "A", "x y", "_t", "1a", "", "a\n", "it's", "é", "ß", "ΑΣ", "select", "a.b",
           "-1", "UNKNOWN", "CROSS", "ALL", "week"]  # fmt: skip
NUMBERS = [0, 1, -1, 7, -7, 10**30, -(10**40), 1.5, -1.5, -0.0, 1e-07, -1e-07, -1e22, 1e300,
           float("inf"), float("-inf"), Decimal("-0.00"), Decimal("-1.50E+3"), Decimal("NaN")]  # fmt: skip
NUMERIC_TEXT = ["1", "-1", " -5 ", "-1_000", "+3", "-0", "007", "-007", "1.", "-.5", "-1e5",
                "-1.0E-10", "abc", "", "-inf", "Infinity", "-nan", "1__0", "-0.000000001",
                "-12345678901234567890123456789012345", "-0.99999999999999999999999999999",
                "-99999999999999999999999999999.5", "-1.00000000000000000000000000005",
                "-0e5", "--1", "0x1", "1_000.5_0"]  # fmt: skip

SQL = [
    line
    for line in (ROOT / "tests/fixtures/identity.sql").read_text().splitlines()
    if line and not line.startswith("--")
]
SQL += (ROOT / "tests/fixtures/pretty.sql").read_text().split(";")
SQL += [
    "SELECT a, b AS c, d.e, *, f.*, 1 + 1 AS g FROM x.y.z AS t JOIN u USING (a)",
    "SELECT 1 UNION SELECT 2",
    "SELECT a, b FROM t UNION BY NAME SELECT b, c FROM u UNION ALL (SELECT d FROM v)",
    "((SELECT a FROM t)) UNION ((SELECT b FROM u) INTERSECT SELECT c)",
    "(((SELECT 1) AS x))",
    "SELECT * FROM UNNEST([1, 2]) AS t(a) WITH OFFSET AS o",
    "SELECT * FROM UNNEST([1, 2]) WITH ORDINALITY",
    "SELECT * FROM t LATERAL VIEW EXPLODE(x) y AS z, w",
    "SELECT * FROM t PIVOT(SUM(a) FOR b IN ('x', 'y'))",
    "SELECT * FROM t PIVOT(SUM(a) AS s, MAX(c) FOR b IN ('x', 'y')) AS p(q, r)",
    "SELECT * FROM t UNPIVOT(v FOR n IN (a, b, t.c))",
    "SELECT * FROM t UNPIVOT((v, w) FOR n IN ((a, b) AS 'x', (c, d)))",
    "CREATE TABLE a AS SELECT b, c FROM d",
    "INSERT INTO t WITH x AS (SELECT 1) SELECT * FROM x",
    "WITH RECURSIVE a AS (SELECT 1) SELECT * FROM a",
    "SELECT explode(x) AS (k, v) FROM t",
    "SELECT X'1F', B'01', N'a'",
    "SELECT * FROM t LIMIT ALL",
    "SELECT * FROM a SEMI JOIN b ON 1 NATURAL LEFT OUTER JOIN c CROSS JOIN d",
    "SELECT CAST(CAST(a AS TEXT) AS VARCHAR), CAST(b AS INT), TRY_CAST(c AS DECIMAL(10, 2))",
    "SELECT x[1], a.b.c.d.e, f(x).y, MAP(ARRAY['a'], ARRAY[1])",
    "SELECT * FROM a.b.c.d.e AS f",
    "DROP TABLE IF EXISTS a",
    "ALTER TABLE a ADD COLUMN b INT NOT NULL",
    "SELECT DATEADD(DAY, 1, x), DATE_TRUNC('week', y), INTERVAL '1' WEEK",
]

TREES = []
for sql in SQL:
    try:
        tree = sqlglot.parse_one(sql)
        if isinstance(tree, exp.Expression) and len(list(tree.walk())) < 120:
            TREES.append(tree)
    except Exception:
        pass
# Classes and flags the default dialect's parser does not produce from the text above
TREES += [
    exp.HexString(this="1F", **flags)
    for flags in ({}, {"is_integer": True}, {"is_character": True}, {"is_bit": True})
]
for sql, dialect in [
    ("SELECT X'1F', x'2'", "mysql"),
    ("SELECT TOP 5 * FROM t WITH (NOLOCK)", "tsql"),
    ("SELECT * FROM a ASOF LEFT JOIN b MATCH_CONDITION (a.x >= b.x) ON 1", "snowflake"),
    ("MERGE INTO t USING s AS s2 ON t.a = s2.a WHEN MATCHED THEN DELETE", None),
    ("UPDATE t SET a = 1 FROM u WHERE t.b = u.b RETURNING *", "postgres"),
    ("DELETE FROM t WHERE a RETURNING b", "postgres"),
    ("SELECT VECTOR_SEARCH(TABLE t, 'c', TABLE q)", "bigquery"),
    ("SELECT * FROM VECTOR_SEARCH(TABLE t, 'c', TABLE q) AS v(a, b)", "bigquery"),
    ("SELECT * FROM VECTOR_SEARCH(TABLE t, 'c', (SELECT 1), query_column_to_search => 'x')", "bigquery"),
    ("SELECT * FROM a CROSS APPLY f(x) AS y(z)", "tsql"),
    ("CREATE TABLE t (a INT CONSTRAINT c NOT NULL, b TEXT DEFAULT 'x') ENGINE=InnoDB", "mysql"),
    ("INSERT OVERWRITE TABLE t SELECT * FROM u", "hive"),
    ("SELECT * FROM t STRAIGHT_JOIN u", "mysql"),
    ("UNDROP TABLE t", "snowflake"),
    ("EXECUTE sp_x @a = 1", "tsql"),
]:
    TREES.append(sqlglot.parse_one(sql, read=dialect))
NODES = {}
for tree in TREES:
    for i, node in enumerate(tree.bfs()):
        NODES.setdefault(type(node), []).append((tree, i))


def of(*classes, attached=False):
    """A copy of a random parsed node of one of the classes; `attached` keeps its tree."""
    pool = [p for cls, ps in NODES.items() if issubclass(cls, classes) for p in ps]
    tree, i = rng.choice(pool)
    if attached:
        return At(tree.copy(), i)
    return list(tree.bfs())[i].copy()


def node():
    return of(exp.Expr)


def condition():
    return of(exp.Condition, exp.Not, exp.Where)


def query():
    return of(exp.Query)


def column():
    return of(exp.Column, exp.Identifier, exp.Literal)


def some(make, low=0, high=3):
    return [make() for _ in range(rng.randint(low, high))]


def maybe(make):
    return make() if rng.random() < 0.5 else None


def coin():
    return rng.random() < 0.5


def tri():
    return rng.choice([None, True, False])


def word():
    return rng.choice(STRINGS)


def identifier():
    return exp.Identifier(this=word(), quoted=coin())


def name():
    r = rng.random()
    return None if r < 0.25 else identifier() if r < 0.45 else word()


def req_name():
    return identifier() if coin() else word()


def scalar(depth=0):
    choices = [
        lambda: rng.choice(NUMBERS), word, coin, lambda: None, lambda: float("nan"), node,
        lambda: b"\x00\xffab", lambda: datetime.date(2024, 2, 3), lambda: datetime.time(1, 2, 3, 4),
        lambda: datetime.datetime(2024, 2, 3, 4, 5, 6, rng.choice([0, 7])),
        lambda: datetime.datetime(2024, 2, 3, tzinfo=datetime.timezone.utc),
    ]  # fmt: skip
    if depth < 2:
        inner = lambda: scalar(depth + 1)  # noqa: E731
        choices += [
            lambda: tuple(some(inner)), lambda: some(inner), lambda: {word(): inner()},
            lambda: Point(inner(), inner()),
        ]  # fmt: skip
    return rng.choice(choices)()


def data_type():
    return rng.choice(
        [
            lambda: of(exp.DataType),
            lambda: exp.DType.TEXT,
            lambda: exp.DType.VARCHAR,
            lambda: exp.DType.INT,
            lambda: exp.DType.USERDEFINED,
            lambda: exp.DataType.build("array<int>"),
            lambda: exp.DataType.build("decimal(10, 2)"),
        ]
    )()


def number_node():
    lit = exp.Literal(this=rng.choice(NUMERIC_TEXT), is_string=False)
    r = rng.random()
    return lit if r < 0.4 else exp.Neg(this=lit) if r < 0.8 else exp.Neg(this=exp.Neg(this=lit))


def select():
    return of(exp.Select)


def join_node():
    return of(exp.Join)


def set_op_kind():
    return rng.choice(["Union", "Intersect", "Except"])


def mapping():
    pairs = []
    for dtype in rng.sample([exp.DType.TEXT, exp.DType.VARCHAR, exp.DType.INT], rng.randint(0, 3)):
        pairs += [dtype, rng.choice(["TEXT", "VARCHAR", "INT"])]
    return pairs


# ---- operations -----------------------------------------------------------------------------
def join_type():
    text = rng.choice(["LEFT", "LEFT OUTER", "INNER", "NATURAL FULL", "CROSS", "SEMI"])
    return sqlglot.parse_one(f"SELECT 1 FROM _ {text} JOIN _").find(exp.Join)


def join(self, expression, on, using, jt, alias, append, copy):
    kwargs = {}
    if jt is not None:
        kwargs["join_type"] = " ".join(p for p in (jt.method, jt.side, jt.kind) if p)
    return self.join(expression, on=on or None, using=using or None, join_alias=alias,
                     append=append, copy=copy, **kwargs)  # fmt: skip


def replace_children(tree, new):
    def fun(child):
        if type(child) is exp.Column:
            return [child.copy(), child.copy()]
        if type(child) is exp.Identifier:
            return None
        if type(child) is exp.Literal:
            return new
        return child

    exp.replace_children(tree, fun)
    return tree


def replace_tree(tree, new):
    return exp.replace_tree(tree, lambda n: new.copy() if type(n) is exp.Column else n)


def placeholder_tree():
    sql = rng.choice(
        [
            "SELECT ?, :a FROM ? WHERE x = :b AND y IN (?) AND z IN ? AND -? > 0",
            "SELECT * FROM t WHERE a IN (:a, :b) AND b BETWEEN ? AND ? AND NOT :a",
            "SELECT COALESCE(?), f(?, ?), x[?], (:a) UNION SELECT :b",
            "WITH c AS (:a) SELECT * FROM (:b) AS s",
            "?",
            "CREATE TABLE x AS SELECT * FROM :a",
        ]
    )
    return sqlglot.parse_one(sql)


def replacement():
    return rng.choice([query, condition, column, word, lambda: rng.choice(NUMBERS), lambda: None])()


def flat(pairs):
    return [x for pair in pairs for x in pair]


def table_name(table, identify):
    expr = table
    return ".".join(
        f"<{p.name}>" if identify or not exp.SAFE_IDENTIFIER_RE.match(p.name) else p.name
        for p in expr.parts
    )


def alias(e, al, table, quoted, copy):
    return exp.alias_(e, al, table=table, quoted=quoted, copy=copy)


def A(*classes):
    return lambda: of(*classes)


def P(*classes):
    return lambda: of(*classes, attached=True)


SEL = (exp.Query,)
Q = exp.Query
# op: (argument makers, function)
OPS = {
    "selects": ([A(exp.Selectable)], lambda e: e.selects),
    "named_selects": ([A(exp.Selectable)], lambda e: Strings(e.named_selects)),
    "ctes": ([A(exp.Query, exp.DDL)], lambda e: e.ctes),
    "kind_name": ([A(exp.Join, exp.SetOperation, exp.Create, exp.Drop, exp.Alter)], lambda e: e.kind),
    "join_method": ([join_node], lambda e: e.method),
    "side": ([A(exp.Join, exp.SetOperation)], lambda e: e.side),
    "join_hint": ([join_node], lambda e: e.hint),
    "is_semi_or_anti_join": ([join_node], lambda e: e.is_semi_or_anti_join),
    "recursive": ([A(exp.With)], lambda e: e.recursive),
    "literal_type": ([A(exp.HexString)], lambda e: e.literal_type),
    "is_limit_all": ([A(exp.Limit)], lambda e: e.is_limit_all),
    "unpivot": ([A(exp.Pivot)], lambda e: e.unpivot),
    "output_columns": (
        [A(exp.Pivot), lambda: rng.sample(["a", "b", "c", "n", "v", "x", "y", "a"], rng.randint(0, 6))],
        lambda p, cols: Strings(flat(p.output_columns(cols).items())),
    ),
    "unwrap_subquery": ([P(exp.Subquery)], lambda e: e.unwrap()),
    "is_wrapper": ([A(exp.Subquery)], lambda e: e.is_wrapper),
    "table_to_column": ([A(exp.Table), coin], lambda e, c: e.to_column(copy=c)),
    "subquery": ([query, name, coin], lambda e, al, c: e.subquery(al, copy=c)),
    "query_select": (
        [A(exp.Query), lambda: some(column), coin, coin],
        lambda e, xs, ap, c: e.select(*xs, append=ap, copy=c),
    ),
    "limit": ([query, lambda: of(exp.Limit, exp.Literal), coin], lambda e, x, c: e.limit(x, copy=c)),
    "offset": ([query, lambda: of(exp.Offset, exp.Literal), coin], lambda e, x, c: e.offset(x, copy=c)),
    "order_by": (
        [query, lambda: some(lambda: of(exp.Order, exp.Ordered, exp.Column)), coin, coin],
        lambda e, xs, ap, c: e.order_by(*xs, append=ap, copy=c),
    ),
    "where": (
        [lambda: of(exp.Query, exp.Delete, exp.Update), lambda: some(condition), coin, coin],
        lambda e, xs, ap, c: e.where(*xs, append=ap, copy=c),
    ),
    "with": (
        [lambda: of(exp.Query, exp.Insert, exp.Update), A(exp.TableAlias), lambda: of(exp.Query, exp.Column),
         tri, tri, tri, coin, coin],  # fmt: skip
        lambda e, al, q, r, m, s, ap, c: e.with_(al, q, recursive=r, materialized=m, append=ap, copy=c)
        if s is None and not isinstance(e, exp.Query)
        else exp._apply_cte_builder(e, al, q, recursive=r, materialized=m, scalar=s, append=ap, copy=c),
    ),
    "set_operation": (
        [set_op_kind, lambda: some(query, 0, 4), coin, coin],
        lambda k, xs, d, c: getattr(exp, {"Union": "union", "Intersect": "intersect", "Except": "except_"}[k])(
            *xs, distinct=d, copy=c
        ),
    ),
    "from": ([A(exp.Select, exp.Update), lambda: of(exp.From, exp.Table), coin], lambda e, x, c: e.from_(x, copy=c)),
    "group_by": (
        [select, lambda: rng.choice(["Group", "Sort", "Cluster"]), lambda: some(lambda: of(exp.Group, exp.Sort, exp.Cluster, exp.Column)), coin, coin],
        lambda e, k, xs, ap, c: {"Group": e.group_by, "Sort": e.sort_by, "Cluster": e.cluster_by}[k](*xs, append=ap, copy=c),
    ),
    "lateral": ([select, lambda: some(A(exp.Lateral)), coin, coin], lambda e, xs, ap, c: e.lateral(*xs, append=ap, copy=c)),
    "window": ([select, lambda: some(A(exp.Window)), coin, coin], lambda e, xs, ap, c: e.window(*xs, append=ap, copy=c)),
    "having": ([select, lambda: some(condition), coin, coin], lambda e, xs, ap, c: e.having(*xs, append=ap, copy=c)),
    "qualify": ([select, lambda: some(condition), coin, coin], lambda e, xs, ap, c: e.qualify(*xs, append=ap, copy=c)),
    "join": (
        [select, lambda: of(exp.Join, exp.Table, exp.Select, exp.Subquery, exp.Column), lambda: some(condition, 0, 2),
         lambda: some(identifier, 0, 2), lambda: maybe(join_type), name, coin, coin],  # fmt: skip
        join,
    ),
    "on": ([join_node, lambda: some(condition), coin, coin], lambda e, xs, ap, c: e.on(*xs, append=ap, copy=c)),
    "using": ([join_node, lambda: some(identifier), coin, coin], lambda e, xs, ap, c: e.using(*xs, append=ap, copy=c)),
    "distinct": ([select, lambda: some(column), coin, coin], lambda e, xs, d, c: e.distinct(*xs, distinct=d, copy=c)),
    "ctas": ([select, A(exp.Table), lambda: maybe(A(exp.Properties)), coin], lambda e, t, p, c: _ctas(e, t, p, c)),
    "lock": ([select, coin, coin], lambda e, u, c: e.lock(u, copy=c)),
    "hint": ([select, lambda: some(column), coin], lambda e, xs, c: e.hint(*xs, copy=c)),
    "select": ([lambda: some(node), coin], lambda xs, c: exp.select(*xs, copy=c)),
    "select_from": ([lambda: of(exp.From, exp.Table), coin], lambda x, c: exp.from_(x, copy=c)),
    "update": (
        [A(exp.Table), lambda: flat((column(), Py(scalar())) for _ in range(rng.randint(0, 2))),
         lambda: maybe(condition), lambda: maybe(A(exp.From, exp.Table)),
         lambda: flat((req_name(), query()) for _ in range(rng.randint(0, 2))), coin],  # fmt: skip
        lambda t, p, w, f, cte, c: _update(t, p, w, f, cte, c),
    ),
    "delete": (
        [lambda: of(exp.Table, exp.Column), lambda: maybe(condition), lambda: maybe(lambda: of(exp.Returning, exp.Column))],
        lambda t, w, r: exp.delete(t, where=w, returning=r),
    ),
    "insert": (
        [query, lambda: of(exp.Table, exp.Schema), lambda: some(req_name), tri, lambda: maybe(lambda: of(exp.Returning, exp.Column)), coin],
        lambda e, t, cols, o, r, c: exp.insert(e, t, columns=cols, overwrite=o, returning=r, copy=c),
    ),
    "merge": (
        [lambda: some(A(exp.When, exp.Whens)), A(exp.Table), lambda: of(exp.Table, exp.Alias, exp.Subquery),
         condition, lambda: maybe(column), coin],  # fmt: skip
        lambda ws, i, u, on, r, c: exp.merge(*ws, into=i, using=u, on=on, returning=r, copy=c),
    ),
    "parse_identifier": ([lambda: rng.choice(["a", "_b1", "Abc", "a\n", "aé"])], lambda s: exp.parse_identifier(s)),
    "to_table": ([lambda: of(exp.Table, exp.Column), coin], lambda t, c: exp.to_table(t, copy=c)),
    "to_column": ([lambda: of(exp.Table, exp.Column), coin], lambda t, c: exp.to_column(t, copy=c)),
    "select_from_subquery": ([node, name, coin], lambda e, al, c: exp.subquery(e, al, copy=c)),
    "cast": (
        [lambda: of(exp.Cast, exp.Column), data_type, mapping, coin],
        lambda e, t, m, c: _cast(e, t, m, c),
    ),
    "table_": ([name, name, name, tri, name], lambda t, d, c, q, al: exp.table_(t, db=d, catalog=c, quoted=q, alias=al)),
    "values": (
        [lambda: [Py(scalar()) for _ in range(rng.randint(0, 3))], name, lambda: some(req_name)],
        lambda vs, al, cols: exp.values(vs, alias=al, columns=cols),
    ),
    "var": ([req_name], lambda n: exp.var(n)),
    "rename_table": ([A(exp.Table), A(exp.Table)], lambda a, b: exp.rename_table(a, b)),
    "rename_column": ([A(exp.Table), A(exp.Column), A(exp.Column), tri], lambda t, a, b, x: exp.rename_column(t, a, b, exists=x)),
    "replace_children": ([node, column], replace_children),
    "replace_tree": ([node, identifier], replace_tree),
    "column_table_names": ([node, lambda: rng.choice(["", "t", "x", "a"])], lambda e, x: Strings(sorted(exp.column_table_names(e, x)))),
    "table_name": ([lambda: of(exp.Table, exp.Column), coin], table_name),
    "replace_placeholders": (
        [placeholder_tree, lambda: [Py(replacement()) for _ in range(rng.randint(0, 5))],
         lambda: flat((k, Py(replacement())) for k in rng.sample(["a", "b"], rng.randint(0, 2)))],  # fmt: skip
        lambda e, args, kw: exp.replace_placeholders(e, *args, **dict(zip(kw[::2], kw[1::2]))),
    ),
    "case": ([lambda: maybe(column), coin], lambda e, c: exp.case(e, copy=c)),
    "array": (
        [lambda: rng.choice(["Array", "Tuple"]), lambda: some(column), coin],
        lambda k, xs, c: (exp.array if k == "Array" else exp.tuple_)(*xs, copy=c),
    ),
    "unwrap_text_casts": ([lambda: of(exp.Cast, exp.Paren, exp.Column, exp.Subquery)], exp.unwrap_text_casts),
    "convert": ([lambda: Py(scalar()), coin], lambda v, c: exp.convert(v, copy=c)),
    "literal_number": (
        [lambda: rng.choice(NUMERIC_TEXT + [str(n) for n in NUMBERS])],
        lambda s: exp.Literal.number(s),
    ),
    "to_py": ([lambda: rng.choice([number_node, lambda: of(exp.Literal, exp.Null, exp.Boolean, exp.Neg, exp.Column)])()], lambda e: e.to_py()),
    "to_identifier": ([lambda: maybe(req_name) if coin() else column(), tri, coin], lambda n, q, c: exp.to_identifier(n, quoted=q, copy=c)),
    "and": ([lambda: some(condition), coin, coin], lambda xs, c, w: exp.and_(*xs, copy=c, wrap=w)),
    "or": ([lambda: some(condition), coin, coin], lambda xs, c, w: exp.or_(*xs, copy=c, wrap=w)),
    "xor": ([lambda: some(condition), coin, coin], lambda xs, c, w: exp.xor(*xs, copy=c, wrap=w)),
    "not": ([condition, coin], lambda e, c: exp.not_(e, copy=c)),
    "paren": ([condition, coin], lambda e, c: exp.paren(e, copy=c)),
    "alias": (
        [lambda: of(exp.Column, exp.Table, exp.Window, exp.Subquery, exp.Alias, exp.Literal), name,
         lambda: rng.choice([False, True, ["a", "b c"], [identifier()], []]), tri, coin],  # fmt: skip
        alias,
    ),
    "column": (
        [req_name, name, name, name, lambda: some(req_name), tri, coin],
        lambda col, t, d, c, f, q, cp: exp.column(col, t, d, c, fields=f or None, quoted=q, copy=cp),
    ),
    "dot_build": ([lambda: some(column, 0, 4)], lambda xs: exp.Dot.build(xs)),
    "parts": ([lambda: of(exp.Column, exp.Table, exp.Dot)], lambda e: e.parts),
    "to_dot": ([P(exp.Column), coin], lambda e, d: e.to_dot(include_dots=d)),
    "index_offset": ([A(exp.Bracket)], lambda e: e.index_offset),
    "binop": (
        [condition, lambda: rng.choice(["EQ", "NEQ", "Like", "ILike", "RegexpLike", "Add", "Sub", "And", "Or", "Div", "Pow", "Is"]),
         lambda: Py(scalar()), coin],  # fmt: skip
        lambda e, k, o, r: e._binop(getattr(exp, k), o, reverse=r),
    ),
    "is": ([condition, lambda: Py(rng.choice([exp.Not(this=exp.Null()), exp.Not(this=exp.true()), exp.Not(this=column()), exp.Null(), "a"]))], lambda e, o: e.is_(o)),
    "div": ([condition, lambda: Py(scalar()), coin, coin], lambda e, o, t, s: e.div(o, typed=t, safe=s)),
    "asc": ([node, coin], lambda e, n: e.asc(nulls_first=n)),
    "desc": ([node, coin], lambda e, n: e.desc(nulls_first=n)),
    "neg": ([condition], lambda e: -e),
    "getitem": ([node, lambda: [Py(scalar()) for _ in range(rng.randint(1, 3))]], lambda e, xs: e[tuple(xs)]),
    "isin": (
        [lambda: of(exp.Column, exp.Tuple), lambda: [Py(scalar()) for _ in range(rng.randint(0, 3))],
         lambda: maybe(lambda: of(exp.Query, exp.Column)), lambda: some(column, 0, 2), coin],  # fmt: skip
        lambda e, xs, q, u, c: e.isin(*xs, query=q, unnest=u or None, copy=c),
    ),
    "between": (
        [column, lambda: Py(scalar()), lambda: Py(scalar()), coin, tri],
        lambda e, lo, hi, c, s: e.between(lo, hi, copy=c, symmetric=s),
    ),
    "returning": ([A(exp.Delete, exp.Insert, exp.Update, exp.Merge), lambda: of(exp.Returning, exp.Column), coin], lambda e, x, c: e.returning(x, copy=c)),
    "update_table": ([A(exp.Update), lambda: of(exp.Table, exp.Column), coin], lambda e, x, c: e.table(x, copy=c)),
    "set": ([A(exp.Update), lambda: some(condition), coin, coin], lambda e, xs, ap, c: e.set_(*xs, append=ap, copy=c)),
    "when": ([A(exp.Case), condition, column, coin], lambda e, a, b, c: e.when(a, b, copy=c)),
    "else": ([A(exp.Case), condition, coin], lambda e, a, c: e.else_(a, copy=c)),
    "cast_is_type": ([A(exp.Cast), lambda: [data_type() for _ in range(rng.randint(0, 3))]], lambda e, ts: e.is_type(*ts)),
    "data_type_is_type": ([lambda: exp.DataType.build(data_type()), lambda: [data_type() for _ in range(rng.randint(0, 3))]], lambda e, ts: e.is_type(*ts)),
    "build_data_type": (
        [lambda: rng.choice([data_type, identifier, column, lambda: "unknown", lambda: of(exp.Dot)])(), coin, coin],
        lambda t, u, c: exp.DataType.build(t, udt=u, copy=c),
    ),
    "map_items": (
        [lambda: rng.choice([exp.Map(), exp.VarMap(keys=exp.array(column()), values=exp.array(column())), exp.Map(keys=exp.array(column()))]),
         lambda: rng.choice(["keys", "values"])],  # fmt: skip
        lambda m, k: getattr(m, k),
    ),
    "interval": ([lambda: rng.choice([exp.DateAdd, exp.DateSub, exp.DatetimeAdd])(this=column(), expression=maybe(column), unit=maybe(lambda: exp.Var(this=rng.choice(["DAY", "D", "WEEK"]))))], lambda e: e.interval()),
    "return_type": ([lambda: exp.TsOrDsAdd(this=column(), expression=column(), return_type=maybe(data_type))], lambda e: e.return_type),
    "properties_from_dict": (
        [lambda: flat((k, Py(scalar())) for k in rng.sample(["format", "Engine", "x", "LOCATION", "execute as", "k y"], rng.randint(0, 4)))],
        lambda kv: exp.Properties.from_dict(dict(zip(kv[::2], kv[1::2]))),
    ),
    "constraint_kind": ([A(exp.ColumnDef, exp.ColumnConstraint)], lambda e: e.kind),
    "actions": ([A(exp.Alter)], lambda e: e.actions),
    "unit": ([A(exp.TimeUnit)], lambda e: e.unit),
    "to": ([A(exp.Cast)], lambda e: e.to),
}  # fmt: skip


def _ctas(e, table, properties, copy):
    instance = exp.maybe_copy(e, copy)
    return exp.Create(this=table, kind="TABLE", expression=instance, properties=properties)


def _update(table, properties, where, from_, ctes, copy):
    pairs = list(zip(properties[::2], properties[1::2]))
    # A dict keyed by expression would merge equal keys, so give `update` the pairs itself
    props = type("Pairs", (), {"items": lambda s: pairs, "__bool__": lambda s: bool(pairs)})()
    cte = list(zip(ctes[::2], ctes[1::2]))
    with_ = type("Pairs", (), {"items": lambda s: cte, "__bool__": lambda s: bool(cte)})()
    return exp.update(table, properties=props, where=where, from_=from_, with_=with_, copy=copy)


def _cast(e, to, mapping, copy):
    from sqlglot.dialects.dialect import Dialect

    original = Dialect.get_or_raise(None).generator_class.TYPE_MAPPING
    generator = Dialect.get_or_raise(None).generator_class
    generator.TYPE_MAPPING = dict(zip(mapping[::2], mapping[1::2]))
    try:
        return exp.cast(e, to, copy=copy)
    finally:
        generator.TYPE_MAPPING = original


# ---- recording ------------------------------------------------------------------------------
def unwrap(v):
    """The Python object an argument stands for."""
    if isinstance(v, At):
        return v.get()
    if isinstance(v, Py):
        return v.value
    if isinstance(v, list):
        return [unwrap(x) for x in v]
    return v


def encode(v):
    if isinstance(v, Py):
        return pyenc(v.value)
    if isinstance(v, list):
        return " ".join(["[", *map(encode, v), "]"])
    return enc(v)


def case(op):
    makers, fun = OPS[op]
    raw = [make() for make in makers]
    line = "\t".join([op, *map(encode, raw)])
    args = [unwrap(a) for a in raw]
    try:
        out = result(fun(*args))
    except RecursionError:
        raise
    except Exception:
        return f"ERR\t{line}"
    # The replay dumps each argument that is a single node
    after = [dump(a) for r, a in zip(raw, args) if isinstance(a, exp.Expr) and not (isinstance(r, Py) and not isinstance(a, exp.Expr))]
    return "\t".join(["|".join([out, *after]), line])


def main():
    sys.stdout = open(sys.argv[2], "w", encoding="utf-8")
    count = int(sys.argv[3])
    for op in OPS:
        made = 0
        while made < count:
            try:
                line = case(op)
            except (IndexError, TypeError) as error:
                raise RuntimeError(op) from error
            made += 1
            print(line)


main()
