"""The Python API of the expressions, builders and helpers, and Python overrides, against sqlglot.

Each case is Python source run once per package; its last line is the value compared (nodes by repr).
"""

import importlib
import unittest

from parity import Differences, ferrosql, outcome, sqlglot  # noqa: F401

PRELUDE = """
import copy, datetime, decimal, enum, math, pickle, collections, types
e = exp = sg.expressions
helper = importlib.import_module(sg.__name__ + ".helper")
transforms = importlib.import_module(sg.__name__ + ".transforms")
p = sg.parse_one
def err(f):
    try:
        return f()
    except Exception as error:
        return "raised " + (type(error).__name__ if type(error).__name__.endswith("Error") else "")
def q():
    return p("SELECT a, b AS c, 1 FROM t AS u WHERE a > 1 AND b = 'x' /* note */")
"""


def run(package, source):
    lines = source.strip().split("\n")
    namespace = {"sg": importlib.import_module(package), "importlib": importlib, "__name__": "cases"}
    exec(PRELUDE + "\n".join(lines[:-1]), namespace)
    return repr(eval(lines[-1], namespace)).replace("ferrosql", "sqlglot")


class Cases(Differences):
    def check_all(self, table):
        for case in blocks(table):
            expected = outcome(run, "sqlglot", case)
            with self.subTest(case=case):
                # a case that sqlglot cannot run would compare nothing
                self.assertEqual(expected[0], "ok", expected)
            self.check(case, expected, outcome(run, "ferrosql", case))


HELPERS = """
helper.is_int("١٢"), helper.is_float("١.٥e٢"), helper.to_int("-١_0"), helper.is_int("²"), helper.to_int("９９")
helper.to_int("9" * 60), helper.to_int("-1e50"), err(lambda: helper.to_int("1e5000")), helper.to_int("1e5000", 6000) % 10**9
helper.to_int(10**45), helper.to_int(1.5), helper.to_int(2.0), helper.to_int(1e40), helper.to_int(decimal.Decimal("3.00"))
err(lambda: helper.to_int(None)), helper.to_int("x"), helper.to_int("nan"), helper.to_int("1e"), helper.to_int("1.5e1")
helper.merge_ranges([(1.5, 2.0), (1.0, 1.6)]), helper.merge_ranges([("a", "c"), ("b", "d"), ("e", "e")])
helper.merge_ranges([(decimal.Decimal(3), 4), (1, 3.5)]), helper.merge_ranges(iter([(1, 2), (2, 3)]))
helper.merge_ranges([(datetime.date(2020, 1, 1), datetime.date(2020, 2, 1)), (datetime.date(2020, 1, 5), datetime.date(2020, 3, 1))])
err(lambda: helper.merge_ranges([(1, 2), ("a", "b")]))
"""

DIALECT_ARGUMENTS = """
[sg.transpile("SELECT `a`, CAST(b AS STRING)", read="hive", write=w) for w in ("", None, "duckdb")]
sg.transpile("SELECT `a`", read="hive", write="", identity=False), sg.transpile("SELECT `a`", "hive", identity=False)
sg.transpile('SELECT "a"', read="", write=""), sg.transpile("SELECT `a`", read="mysql", write=None)
[p("SELECT `a`", read="", dialect="mysql").sql(""), p('SELECT "a"', read=None, dialect="").sql(None)]
q().sql(""), q().sql(0), q().sql(False), sg.parse("SELECT 1", read="", dialect="")
"""

ARGS = """
x = q(); x.set("big", 10**30); x.set("nest", [[1, [2.5, None]], {"k": 1}]); x.set("o", (1, 2))
x.args["big"], x.args["nest"], x.args["o"], len(x.args), "big" in x.args, list(x.args)
x = q(); x.set("big", -10**40)
x.args["big"], x.sql()
x = q(); err(lambda: x.expressions[10]), err(lambda: x.expressions[-10]), x.expressions[-1], x.expressions[0:2]
x = q(); err(lambda: x.expressions.pop(10)), x.expressions.index(x.expressions[1])
x = q(); x.comments = ["a", "b"]; first = x.sql(); x.comments.append("c"); second = x.sql(); x.comments = None
first, second, x.comments, x.sql()
x = q(); x.comments = []; x.comments.extend(["z"]); x.comments.reverse()
x.comments, x.sql(), repr(x)
x = q(); x.add_comments(["1", "sqlglot.meta k=v, flag"]); x.add_comments(["0"], prepend=True); x.add_comments(); x.add_comments([])
x.comments, x.meta, repr(x)
x = q(); x.add_comments(["1"])
x.pop_comments(), x.pop_comments(), x.comments, repr(x)
x = q(); x.meta["k"] = [1]; x.meta["j"] = 2; del x.meta["j"]
x.meta, "j" in x.meta, err(lambda: x.meta.pop("j")), x.meta.get("k"), repr(x)
x = q(); c = x.expressions[0]; c.parent = None
c.parent, c.depth, c.root().sql(), c.arg_key, c.index, c.same_parent
x = q(); c = x.expressions[0]; c.parent = x.expressions[1]; c.arg_key = "this"; c.index = None
c.parent.sql(), c.arg_key, c.index, c.depth
x = q(); c = x.expressions[0]; c.arg_key = None; c.index = 3
c.arg_key, c.index
x = q(); [(n.is_leaf(), n.depth, n.same_parent, type(n.unalias()).__name__) for n in x.walk()]
x = p("SELECT ((a)), (SELECT 1) + ((SELECT 2)) FROM ((SELECT 3))")
[n.unnest_operands() for n in x.walk()], [n.unnest().sql() for n in x.walk()]
x = q(); [type(n).__name__ for n in x.bfs(prune=lambda n: isinstance(n, e.Where))], [type(n).__name__ for n in x.dfs(prune=lambda n: isinstance(n, e.Where))]
x = q(); col = x.find(e.Column); col.find_ancestor(e.Where, e.Select).sql(), col.find_ancestor(e.Insert), col.find_ancestor(), col.parent_select.sql()
x = p("SELECT a FROM t WHERE a AND (b AND c) OR d")
[n.sql() for n in x.args["where"].this.flatten()], [n.sql() for n in x.args["where"].this.flatten(unnest=False)]
x = p("(SELECT 1) UNION (SELECT 2) UNION SELECT 3")
[n.sql() for n in x.flatten()], [n.sql() for n in x.flatten(unnest=False)]
x = q(); x.meta["o"] = {"a": [1]}; x.expressions[0].meta["s"] = {1}; c = copy.deepcopy(x)
c.meta, c.meta["o"] is x.meta["o"], c.expressions[0].meta, c == x
x = q(); x.meta["o"] = [1]; c = x.copy(); d = copy.copy(x)
c.meta["o"] is x.meta["o"], c == x, d == x, hash(c) == hash(x)
x = q(); y = pickle.loads(pickle.dumps(x))
y, y == x, y.sql()
x = q(); list(iter(x.iter_expressions())), list(x.iter_expressions(reverse=True)), list(iter(iter(x.walk())))
"""

POSITIONS = """
x = q().expressions[0].this; x.update_positions(line=1, col=2, start=3, end=4)
x.meta
y = q().expressions[0].this; y.meta.update(line=9, col=8, start=7, end=6); x = q().expressions[1]; x.update_positions(y)
x.meta, repr(x)
x = q(); t = sg.Tokenizer().tokenize("select  abc")[1]; x.update_positions(t)
x.meta
"""

SCALARS = """
[err(lambda: n.to_py()) for n in (e.Literal.number("1.50"), e.Literal.number(10**30), e.Literal.number("-2e3"), e.Literal.string("s"))]
[err(lambda: e.Literal(this=v, is_string=s).to_py()) for v in (5, 2.5, decimal.Decimal("1.1"), True) for s in (True, False)]
[err(lambda: e.Literal(this=v, is_string=False).to_py()) for v in ("abc", "1_0", " 7 ", "inf", "0x1")]
[err(lambda: e.Boolean(this=v).to_py()) for v in ("x", 0, 1, None, True)]
[err(lambda: n.to_py()) for n in (e.null(), e.Neg(this=e.Literal.number(1)), e.Neg(this=e.column("a")), e.column("a"), q())]
[e.convert(v) for v in (10**30, -5, 1.5, float("nan"), float("inf"), decimal.Decimal("1.10"), None, True, "s", b"\\x00a")]
[err(lambda: e.convert(v)) for v in (datetime.datetime(2020, 1, 2, 3, 4, 5), datetime.datetime(2020, 1, 2, tzinfo=datetime.timezone.utc), datetime.date(2020, 1, 2), datetime.time(1, 2))]
[err(lambda: e.convert(v)) for v in ((1, "a"), [1, [2]], {"a": 1, "b": [None]}, types.SimpleNamespace(x=1, y="z"), collections.namedtuple("P", "x y")(1, 2), object(), {1, 2}, int)]
x = e.column("a"); e.convert(x, copy=True) is x, e.convert(x) is x
"""

VALIDATION = """
err(lambda: e.Select(foo=1).error_messages()), err(lambda: e.Select(foo=1).error_messages(args=[1, 2]))
e.If().error_messages(), e.If(this=1).error_messages(args=[1, 2, 3, 4])
err(lambda: e.Column(zzz=1).error_messages())
err(lambda: q().transform(lambda n: None))
q().transform(lambda n, a, b=2: n if a else None, 1, b=3).sql()
q().transform(lambda n: e.column("z") if isinstance(n, e.Column) else n, copy=False).sql()
[e.apply_index_offset(e.column("x"), v, 0) for v in ([e.Literal.number(1)], (e.Literal.number(1),), [])]
[e.apply_index_offset(e.column("x"), [e.Literal.number(1)], o) for o in (1, -1)]
e.apply_index_offset(e.column("x"), [e.Literal.number(1), e.Literal.number(2)], 1), e.apply_index_offset(e.column("x"), [e.column("i")], 1, "duckdb")
[err(lambda: e.DataType.build(v)) for v in (1, None, 1.5, [], "int", "array<struct<a int>>", "nonsense(")]
e.DataType.build("int", nested=True, expressions=[e.DataType.build("text")]), e.DataType.build(e.DType.INT, prefix="p")
x = e.DataType.build("int"); e.DataType.build(x) is x, e.DataType.build(x, copy=False, nested=True) is x
[err(lambda: e.DataType.build(v)) for v in (e.column("a"), e.Identifier(this="x"), e.Interval())]
e.DataType.build("foo", udt=True), err(lambda: e.DataType.build("foo")), e.DataType.build("int64", dialect="bigquery")
class D(e.DataType): pass
err(lambda: D.build(e.DataType.build("int"))), D.build(e.DType.TEXT)
"""

SUBCLASSES = """
class A(e.Expression): arg_types = {"this": True, "expression": False}
class F(e.Expression, e.Func): arg_types = {"expressions": False}; is_var_len_args = True
A(this=e.column("a")), F(expressions=[e.column("a")]), F.sql_name()
class B(e.Column): pass
x = B(this=e.to_identifier("a")); isinstance(x, e.Column), type(x).__name__, x.key, x
class C(B): pass
C(this=e.to_identifier("a")), C.key
"""

BUILDERS = """
[err(lambda: e.maybe_parse(v)) for v in (None, "", "a + 1", 1, "-- only a comment", ";")]
[err(lambda: e.maybe_parse("a", into=c, prefix=x)) for c in (e.Column, e.Table) for x in (None, "")], e.maybe_parse("x = 1", prefix="SELECT")
class D(e.Column): pass
err(lambda: e.maybe_parse("a", into=D))
x = e.column("a"); e.maybe_parse(x) is x, e.maybe_parse(x, copy=True) is x
e.select("a").from_("t", copy=0).sql(), e.select("a", append=False).select("b", append=False, copy="").sql()
[err(lambda: e.to_identifier(v)) for v in (None, "a", "a b", 1, e.to_identifier("z"), e.column("a"))]
[err(lambda: e.parse_identifier(v)) for v in ("a", "a b", "1a", "`a`", '"a', "'", "a.b", "select", "", e.to_identifier("q"), e.column("a"))]
[err(lambda: e.parse_identifier(v, dialect=d)) for v in ("`a`", "[a]", "a'b") for d in ("mysql", "tsql")]
e.column("c", "t", "d", "g", fields=["x", "y"], quoted=True), e.column("c", fields=[]), e.column(e.to_identifier("c"), table=e.to_identifier("t"))
err(lambda: e.column(1)), err(lambda: e.column("c", table=1.5))
[err(lambda: e.to_table(v)) for v in ("a", "a.b.c", "a.b.c.d", "a b c", "a..b", "a.", "", "x y.z", "1.2.3", "db.'t'", "a-b.c")]
e.to_table("a b.c d", db="z"), e.to_table("t", copy=False, alias="q"), e.to_table(e.to_table("t"))
x = e.to_table("t"); e.to_table(x) is x, e.to_table(x, copy=False) is x
[err(lambda: e.to_column(v)) for v in ("a", "a.b.c.d.e", "a b", "x y.z w", "a..b", "", "1 2.3")]
e.to_column("a b", table="t"), e.to_column("a", quoted=True, table="t"), e.to_column("a", copy=False), e.to_column(e.column("a"))
x = e.column("a"); e.to_column(x) is x, e.to_column(x, copy=False) is x
err(lambda: e.to_column("a.b c", table="t", db="d")), err(lambda: e.to_column("a b", quoted=True, table="t")), err(lambda: e.to_column("a b.c.d.e.f"))
[err(lambda: e.maybe_parse("a", into=c)) for c in (e.Where,)]
err(lambda: sg.parse_one("a", into="nope")) == "raised TypeError"
[err(lambda: f(v)) for f in (e.var, e.to_interval) for v in ("", "a", None, 0, e.column("x", "y"), "1 day", "1 day 2", "day", e.Literal.string("2 weeks"), e.Literal.number(1))]
err(lambda: e.to_interval(e.Interval(this=e.Literal.string("1"), unit=e.var("DAY"))))
[err(lambda: e.and_(*v)) for v in ((), (None,), (None, "a"), ("", "a"), ("a", "b OR c", None))]
e.or_("a", "b", wrap=False), e.xor("a", "b AND c"), e.not_("a OR b"), e.paren("a"), e.condition("x=1", dialect="tsql"), e.not_("x", copy=False)
[e.alias_("a", "b", table=t) for t in (None, False, True, ["x", e.to_identifier("y")], [], "xy")], e.alias_("a b", "c d", quoted=True), e.alias_("a", e.to_identifier("b"))
e.alias_("SELECT 1", "x", table=["a"]).sql(), e.alias_("t", None, table=True)
e.select("x").from_("y").subquery(e.to_identifier("z")), e.select("x").subquery(), e.select("x").subquery("z", copy=False)
e.select("x").subquery(alias="z")
[err(lambda: e.select("a").from_("t").join(*a, **k).sql()) for a, k in [((), {}), ((), {"expression": "u"}), (("u",), {"on": "x", "join_type": ""}), (("LEFT JOIN u",), {}), (("u ON a = b",), {}), (("x + y",), {}), (("(SELECT 1)",), {"join_alias": e.to_identifier("j")}), (("u",), {"using": [e.to_identifier("k"), "l"], "join_type": "nonsense"}), (("u",), {"join_type": "full outer", "join_alias": "v"}), (("select 1",), {}), ((e.to_table("w"),), {"on": [e.condition("a"), "b"], "copy": False})]]
e.select("a").from_("t").with_("c", as_="SELECT 1"), e.select("a").with_(alias="c(x)", as_="SELECT 1", recursive=True, materialized=False, scalar=True).sql()
err(lambda: e.select("a").with_()), err(lambda: e.select("a").with_("c"))
e.column("a").isin(query=""), e.column("a").isin(query="SELECT 1", unnest=["x"]), e.column("a").isin(1, "x", e.column("y"), copy=False), e.column("a").isin()
e.column("a").between(1, 2, symmetric=True), e.column("a").between("x", e.column("y"), copy=False, symmetric=False)
[f(e.column("a")) for f in (lambda c: c + 1, lambda c: 1 - c, lambda c: c * "x", lambda c: c / 2, lambda c: 2 / c, lambda c: c // 2, lambda c: c % 2, lambda c: c ** 2, lambda c: 2 ** c, lambda c: c & True, lambda c: c | None, lambda c: -c, lambda c: ~c, lambda c: c < 1, lambda c: c[1], lambda c: c[1, 2])]
x = e.column("a"); x.eq(1), x.neq(None), x.is_(None), x.like("x%"), x.ilike("y"), x.rlike("z"), x.as_("n"), x.as_("n", quoted=True), x.asc(), x.desc(nulls_first=True)
x = e.column("a"); x.div(2), x.div(2, typed=True, safe=True), x.and_("b"), x.or_("b"), x.not_(), x.not_(copy=False), x.assert_is(e.Column)
[err(lambda: e.cast(v, t)) for v in ("a", 1) for t in ("int", "nope(", e.DType.TEXT)]
"""


ERRORS = """
err(lambda: q().sql(dialect=1.5)), err(lambda: q().sql(bogus=1)), err(lambda: sg.parse_one("a", bogus=1)), err(lambda: sg.transpile("a", read=object()))
sg.parse_one("SELECT 1", error_message_context=5, max_errors=1, max_nodes=100, schema=None), err(lambda: sg.parse_one("SELECT (", error_message_context=1, max_errors=1))
q().sql(identify="safe"), q().sql(identify="unsafe"), err(lambda: q().sql(identify="yes")), q().sql(identify=""), q().sql(identify=None), q().sql(max_unsupported=1, pretty=True, max_text_width=1)
err(lambda: p("SELECT a FROM t QUALIFY x", read="snowflake").sql("mysql", unsupported_level=sg.ErrorLevel.RAISE))
err(lambda: sg.parse_one("SELECT 1", into=[e.Column, e.Table])), err(lambda: sg.parse_one("a", into=(e.Column, e.Table)))
[err(lambda: sg.Dialect.get_or_raise(v)) for v in ("mysql, normalization_strategy = bogus", "nope", 1)]
[err(lambda: sg.Dialect.get_or_raise(v).normalization_strategy.value) for v in ("mysql, normalization_strategy", "mysql, normalization_strategy=None")]
sg.Dialect.get_or_raise("duckdb, version=1.2").version, err(lambda: sg.Dialect.get_or_raise("duckdb, version=x").version), sg.Dialect(normalization_strategy="uppercase").normalization_strategy.value
err(lambda: sg.Dialect(version=None).version), err(lambda: sg.Dialect(version=3).version)
"""

ATTRIBUTES = """
names = ["QUOTE_START", "QUOTE_END", "IDENTIFIER_START", "IDENTIFIER_END", "SUPPORTED_SETTINGS", "CREATABLES", "CANONICAL_TIME_FORMAT", "LAX_TO_NON_PADDED_FORMATS", "TIME_MAPPING", "FORMAT_MAPPING", "INVERSE_TIME_MAPPING", "DATE_PART_MAPPING", "DATE_UNITS", "INITCAP_DEFAULT_DELIMITER_CHARS", "CHAR_CAST_MAPPING", "SIGNED_CAST_MAPPING", "STRING_TYPE_MAPPING", "IGNORE_RESPECT_NULLS_WINDOW_FUNCTIONS", "WS_CONTROL_CHARS_TO_DUCK"]
def value(v):
    if isinstance(v, dict): return sorted((value(k), value(x)) for k, x in v.items())
    if isinstance(v, (set, frozenset, tuple, list)): return sorted(value(x) for x in v)
    return str(getattr(v, "__name__", getattr(v, "name", v)))
def lookup(d, n):
    dialect = sg.Dialect.get_or_raise(d)
    targets = [t for t in (dialect, dialect.parser_class, dialect.generator_class) if hasattr(t, n)]
    return value(getattr(targets[0], n)) if targets else "nowhere"
[(d, n, lookup(d, n)) for d in ("", "bigquery", "hive", "duckdb", "exasol", "tsql", "mysql") for n in names if (d, n) not in {("exasol", "DATE_UNITS"), ("duckdb", "WS_CONTROL_CHARS_TO_DUCK"), ("hive", "CANONICAL_TIME_FORMAT"), ("hive", "LAX_TO_NON_PADDED_FORMATS")}]
def constant(d, module, n):
    return value(getattr(sg.Dialect.get_or_raise(d) if sg.__name__ == "ferrosql" else importlib.import_module("sqlglot." + module), n))
[constant(*c) for c in (("exasol", "parsers.exasol", "DATE_UNITS"), ("duckdb", "generators.duckdb", "WS_CONTROL_CHARS_TO_DUCK"), ("hive", "generators.hive", "LAX_TO_NON_PADDED_FORMATS"))]
[err(lambda: sg.Dialect.get_or_raise("duckdb").Parser.NOPE), err(lambda: sg.Dialect.get_or_raise("duckdb").nope)]
"""

TOKENS = """
ts = sg.Tokenizer().tokenize("SELECT a, 'x' -- c\\nFROM t"); t = ts[1]
[(str(t), repr(t), bool(t), t == t, t == ts[0], len({t, t}), t.text, t.line, t.col, t.start, t.end, t.comments) for t in ts]
err(lambda: sg.Tokenizer().tokenize("'"))
"""

ANONYMIZE = """
a = importlib.import_module("sqlglot.anonymize") if sg.__name__ == "sqlglot" else sg
[err(lambda: a.anonymize(s, d)) for s in ("SELECT secret_col, 'pw', 12 FROM db.tbl /* c */", "") for d in ("", "mysql", "nope")]
ts = sg.Tokenizer().tokenize("SELECT x, count(y) FROM z WHERE w = 'v'")
[err(lambda: [(t.token_type.name, t.text) for t in a.anonymize(list(ts), d)]) for d in ("", "nope")]
err(lambda: a.render("SELECT  x", a.anonymize("SELECT  x")))
"""

HELPER_MODULE = """
sorted(helper.tsort({"a": set(), "b": {"a"}})), err(lambda: helper.tsort({"a": ["b"]})), err(lambda: helper.find_new_name([1], "a"))
n = helper.name_sequence("_t"); n(), n()
helper.split_num_words("a.b", ".", 3), err(lambda: helper.split_num_words("a.b", "", 1)), helper.dict_depth(None), helper.dict_depth({"a": {"b": 1}})
helper.is_iso_date("2020-01-01"), helper.is_iso_datetime("2020-01-01 1")
"""

SERDE = """
s = importlib.import_module(sg.__name__ + ".serde")
x = q(); x.meta["k"] = [1, "a", None, [2.5]]; x.meta["b"] = 10**30; y = s.load(s.dump(x)); y, y.meta
err(lambda: s.load([])), err(lambda: s.load(None)), err(lambda: s.load([{}]))
"""

JSONPATH = """
j = importlib.import_module(sg.__name__ + ".jsonpath")
[err(lambda: j.parse(v, dialect=d)) for v in ("$.a[0]", "a.b", "$[", "$[?(@.x)]", "$.a[1:2]", "lax $.a") for d in (None, "bigquery", "nope")]
"""

DIFF = """
d = importlib.import_module(sg.__name__ + ".diff")
a, b = p("SELECT a, b, c FROM t"), p("SELECT c, a, d FROM t WHERE 1")
[err(lambda: [repr(x) for x in d.diff(a, b)]), err(lambda: [repr(x) for x in d.diff(a, b, delta_only=True)])]
err(lambda: [repr(x) for x in d.diff(a, b, matchings=[(a, b)])]), err(lambda: d.diff(a, b, matchings=[(p("x"), b)]))
err(lambda: d.diff(a, b, dialect="nope"))
"""

TRANSFORM_ERRORS = """
err(lambda: transforms.preprocess([transforms.eliminate_qualify])(e.Select(), None))
[err(lambda: transforms.preprocess([f], generator=g)) is None for f, g in ((transforms.eliminate_qualify, None),)]
[err(lambda: f(p(s)).sql()) for f in (transforms.eliminate_join_marks, transforms.unnest_to_explode, transforms.struct_kv_to_alias) for s in ("SELECT * FROM a, b WHERE a.x (+) = b.y (+)", "SELECT * FROM a, b WHERE a.x (+) = 1", "SELECT * FROM a, b, c WHERE a.x (+) = b.y AND a.x (+) = c.y", "SELECT * FROM t CROSS JOIN UNNEST(x)", "SELECT * FROM a, b WHERE a.x (+) = b.y OR 1", "SELECT STRUCT(a.b := 1)")]
"""


OVERRIDES = """
S = "SELECT a, b + 1, c AS d FROM t WHERE x = 'y' /* note */"
def gen(body, sql=S, read="", base="", **opts):
    parent = sg.Dialect.get_or_raise(base).__class__
    namespace = {}
    exec("def method(self, e):\\n    " + body, {"exp": exp, "sg": sg}, namespace)
    class Custom(parent):
        class Generator(parent.generator_class):
            TRANSFORMS = {**parent.generator_class.TRANSFORMS, exp.Column: namespace["method"]}
    return err(lambda: sg.parse_one(sql, read=read).sql(dialect=Custom, **opts))
[gen(b) for b in ("return self.sql(e, 'this')", "return self.sql(e, key='table') + '|'", "return self.sql(None) + self.sql('') + self.sql('lit')", "return self.sql(expression=e.this, comment=False)")]
[gen(b) for b in ("return self.func('f', e.this, None, 'g', normalize=False)", "return self.func('f', e.this, prefix='[', suffix=']')", "return self.func('f', True, e.this)", "return self.format_args(e.this, 'x', sep=' | ')")]
[gen("return self.format_args(e.this, 'y' * 100)", pretty=p) for p in (True, False)]
[gen("return self.expressions(sqls=[e.this, '', 'z'], " + a + ")", pretty=p) for a in ("flat=True", "flat=False", "indent=False", "skip_first=True, skip_last=True", "sep=' + ', prefix='# '", "dynamic=True", "new_line=True", "dynamic=True, new_line=True") for p in (True, False)]
[gen(b) for b in ("return self.expressions()", "return self.expressions(sqls=None)", "return self.expressions(e, key='nope')", "return self.expressions(sqls=[e.this], bogus=1)", "return self.expressions(None, None, [e.this])")]
[gen(b, unsupported_level=lvl) for b in ("self.unsupported('nope'); return 'x'",) for lvl in (sg.ErrorLevel.IGNORE, sg.ErrorLevel.WARN, sg.ErrorLevel.RAISE, sg.ErrorLevel.IMMEDIATE)]
[gen(b, pretty=p) for b in ("return self.sep()", "return self.sep(' AND ')", "return self.seg('x')", "return self.seg('x', sep='')", "return self.indent('a' + chr(10) + 'b', level=1, pad=0)", "return self.indent('a' + chr(10) + 'b', skip_first=True, skip_last=True)", "return self.wrap(e.this)", "return self.wrap('q')", "return self.wrap(exp.select('1'))", "return self.normalize_func('Abc')") for p in (True, False)]
[gen(b) for b in ("return self.maybe_comment('s', e)", "return self.maybe_comment('s', comments=['c'])", "return self.maybe_comment('s', e, ['d'], True)", "return self.maybe_comment('s')")]
[gen(b) for b in ("return self.column_sql(e) + '!'", "return super(type(self), self).column_sql(e)", "return self.identifier_sql(e.this)", "return self.function_fallback_sql(exp.Abs(this=e.this.copy()))", "return self.binary(exp.Add(this=e.this.copy(), expression=e.this.copy()), '##')", "return self.op_expressions('OP', exp.Tuple(expressions=[e.this.copy()]), flat=True)", "return self.naked_property(exp.EngineProperty(this=e.this.copy()))", "return self.prepend_ctes(exp.select('1').with_('w', 'SELECT 2'), 'body')", "return self.query_modifiers(exp.select('1').where('1').limit(1), 'S', 'T')", "return self.query_modifiers(exp.select('1'))")]
gen("raise KeyError('k')"), gen("return 1"), gen("return self.sql(1)"), gen("return self.sql(0) + self.sql(False)")
def method_override(name, body, sql):
    namespace = {}
    exec("def method(self, expression):\\n    " + body, {"exp": exp}, namespace)
    Custom = type("Custom", (sg.Dialect,), {"Generator": type("Generator", (sg.Dialect.generator_class,), {name: namespace["method"]})})
    return err(lambda: sg.parse_one(sql).sql(dialect=Custom))
[method_override(n, "return 'S:' + super(type(self), self)." + n + "(expression)", s) for n, s in (("literal_sql", "SELECT 1, 'a'"), ("add_sql", "SELECT a + b"), ("select_sql", "SELECT a FROM t"), ("column_sql", "SELECT t.a"), ("anonymous_sql", "SELECT f(x)"), ("cast_sql", "SELECT CAST(a AS INT)"), ("datatype_sql", "SELECT CAST(a AS DECIMAL(1, 2))"), ("cte_sql", "WITH x AS (SELECT 1) SELECT * FROM x"))]
"""

PARSERS = """
def parse(functions, sql, **kwargs):
    class Custom(sg.Dialect):
        class Parser(sg.Dialect.parser_class):
            FUNCTIONS = {**sg.Dialect.parser_class.FUNCTIONS, **functions}
    return err(lambda: sg.parse_one(sql, read=Custom, **kwargs).sql())
def boom(args):
    raise KeyError("k")
def deep(args):
    raise RecursionError("deep")
[parse({"F": f}, "SELECT F(a, 1)") for f in (lambda args: exp.Abs(this=args[0]), lambda args: exp.Add(this=args[0], expression=args[1]), boom, deep)]
class Flags(sg.Dialect):
    DATE_PART_MAPPING = {**sg.Dialect.DATE_PART_MAPPING, "DD": "MONTH"}
    SUPPORTS_FORWARD_ALIAS_REFS = True
    PREFER_PROJECTION_ALIASES_IN_DOT_PATHS = True
sg.parse_one("SELECT DATE_PART(DD, x)", read=Flags).sql(), sg.parse_one("SELECT EXTRACT(dd FROM x)", read=Flags).sql(Flags)
"""

ATHENA = """
from unittest import mock
cls = sg.Dialect.get_or_raise("athena").tokenizer_class
original = cls.tokenize
def plain(self, sql):
    return original(self, sql)
def broken(self, sql):
    raise sg.TokenError("nope")
def crash(self, sql):
    raise KeyError("k")
def patched(f, sql):
    with mock.patch.object(cls, "tokenize", f):
        return err(lambda: sg.parse_one(sql, read="athena").sql("athena"))
[patched(f, s) for f in (plain, broken, crash) for s in ("SELECT 1", "DROP TABLE t", "CREATE TABLE t (a INT)")]
"""


# Lines that every later case of their table needs
SHARED = ("def ", "class ", "from ", " ", "@", "S = ", "names = ", "cls = ", "original = ", "a = importlib", "s = importlib", "j = importlib", "d = importlib", "ts = ", "a, b = ", "tok = ", "T = ", "sqls = ", "dialects = ", "serde = ", "jsonpath = ", "trie = ", "schema = ", "import random", "r = ", "heads = ", "dates = ", "times = ", "zones = ", "texts ", "settings = ", "many = ", "qualify = ", "series = ", "ddl = ", "typed = ", "marks = ")


TRANSFORM_TREES = """
def T(names, x, read="", write=""):
    fs = [getattr(transforms, n) for n in names.split()]
    def go():
        node = p(x, read=read) if isinstance(x, str) else x.copy()
        for f in fs: node = f(node)
        return node.sql(write), node
    return err(go)
[T("unnest_generate_date_array_using_recursive_cte", s) for s in ("SELECT * FROM UNNEST(GENERATE_DATE_ARRAY('2020-01-01', '2020-02-01'))", "SELECT * FROM UNNEST(GENERATE_DATE_ARRAY('2020-01-01', '2020-02-01', 1))", "SELECT * FROM UNNEST(GENERATE_DATE_ARRAY('2020-01-01', '2020-02-01', INTERVAL 1 DAY)) AS t(d), UNNEST(GENERATE_DATE_ARRAY('2021-01-01', '2021-02-01', INTERVAL '2' MONTH))", "SELECT UNNEST(GENERATE_DATE_ARRAY('2020-01-01', '2020-02-01', INTERVAL 1 DAY))")]
[T("unnest_generate_series", x) for x in (e.table_("a"), e.Table(this=e.GenerateSeries(start=e.Literal.number(1), end=e.Literal.number(2))), e.Unnest(expressions=[e.column("a")]), e.Unnest(expressions=[e.GenerateSeries(start=e.Literal.number(1))]))]
[T("eliminate_distinct_on", s) for s in ("SELECT DISTINCT ON (a) * FROM t", "SELECT DISTINCT ON (a) t.*, b FROM t", "SELECT DISTINCT ON (a) a + 1, b AS a, \\"C\\" FROM t ORDER BY a DESC", "SELECT DISTINCT a FROM t")]
[T("eliminate_qualify", s, "snowflake") for s in ("SELECT a FROM t", "SELECT * FROM t QUALIFY ROW_NUMBER() OVER () = 1", "SELECT a, b AS x, 1 AS y FROM t QUALIFY x > 1 AND y = 1 AND z = SUM(x) OVER (PARTITION BY x)", "SELECT a.b FROM t QUALIFY b = 1")]
[T("unqualify_columns", s) for s in ("SELECT a.b.c.d, t.x, e.f.* FROM t", "SELECT t.a FROM t WHERE t.a IN (SELECT u.a FROM u)")]
[T("unqualify_unnest", s) for s in ("SELECT u.a, x.u.b FROM t, UNNEST(y) AS u", "SELECT a FROM UNNEST(y) AS u(a)")]
[T("unqualify_pivot_fields", s) for s in ("SELECT * FROM t PIVOT (SUM(a) FOR t.b IN ('x', 'y'))", "SELECT * FROM t UNPIVOT (v FOR t.b IN (t.x))")]
[T("unnest_to_explode", s) for s in ("SELECT * FROM UNNEST(x)", "SELECT * FROM UNNEST(x, y)", "SELECT * FROM UNNEST(x) AS t(a)", "SELECT * FROM UNNEST(x) WITH ORDINALITY AS t(a, b)", "SELECT * FROM t CROSS JOIN UNNEST(x)", "SELECT * FROM t CROSS JOIN UNNEST(x) AS u", "SELECT * FROM t CROSS JOIN UNNEST(x) AS u(a, b, c)", "SELECT * FROM t CROSS JOIN LATERAL UNNEST(x) AS u(a)", "SELECT * FROM t CROSS JOIN LATERAL (SELECT 1)", "SELECT * FROM t CROSS JOIN UNNEST(x, y) AS u(a, b)", "SELECT * FROM t LEFT JOIN u ON 1")]
[T("add_within_group_for_percentiles", s) for s in ("SELECT PERCENTILE_CONT(x)", "SELECT PERCENTILE_CONT(x, 0.5)", "SELECT PERCENTILE_DISC(x, 0.5)")]
[T("remove_within_group_for_percentiles", x) for x in ("SELECT SUM(a) WITHIN GROUP (ORDER BY b)", e.WithinGroup(this=e.PercentileCont(this=e.Literal.number(1))), e.WithinGroup(this=e.PercentileCont(this=e.Literal.number(1)), expression=e.column("a")))]
[T("add_recursive_cte_column_names", x) for x in ("WITH RECURSIVE t AS (SELECT 1 AS a, 2 UNION SELECT 3), u(x) AS (SELECT 1), v AS (VALUES (1)) SELECT 1", e.With(recursive=True))]
[T("pushdown_alias_column_names", x) for x in (e.CTE(alias=e.TableAlias(this=e.to_identifier("t"), columns=[e.to_identifier("a")])), e.CTE(this=e.column("x"), alias=e.TableAlias(columns=[e.to_identifier("a")])), e.CTE(this=e.select("*").from_("u"), alias=e.TableAlias(columns=[e.to_identifier("a")])), e.CTE(this=e.select("b", "c AS d"), alias=e.TableAlias(columns=[e.to_identifier("a")])))]
[T("eliminate_semi_and_anti_joins eliminate_full_outer_join", s) for s in ("SELECT * FROM a SEMI JOIN b USING (x)", "SELECT * FROM a FULL JOIN b USING (x, y)", "SELECT * FROM a FULL JOIN b ON a.x = b.x FULL JOIN c ON 1", "SELECT 1 FULL JOIN b ON 1")]
[T("move_ctes_to_top_level", s) for s in ("SELECT * FROM (WITH x AS (SELECT 1) SELECT * FROM x) AS y", "WITH a AS (WITH b AS (SELECT 1) SELECT * FROM b) SELECT * FROM a", "WITH z AS (SELECT 1) SELECT * FROM (WITH RECURSIVE x AS (SELECT 1) SELECT * FROM x) AS y", "SELECT * FROM (WITH x AS (SELECT 1) SELECT 1) AS a, (WITH w AS (SELECT 1) SELECT 1) AS b")]
[T("ensure_bools", s) for s in ("SELECT CASE WHEN 1 THEN 2 END, CASE x WHEN 1 THEN 2 END, IF(a, 1, 0), NOT b FROM t WHERE c AND CAST(d AS BOOLEAN) HAVING 0", "SELECT 1 WHERE EXISTS(SELECT 1) OR x IN (1)")]
[T("move_schema_columns_to_partitioned_by", s, "hive") for s in ("CREATE TABLE t AS SELECT 1", "CREATE TABLE t (a INT) PARTITIONED BY (a)", "CREATE TABLE t (a INT) PARTITIONED BY (b INT)", "CREATE TABLE t (a INT)", "CREATE VIEW v (a, b) PARTITIONED BY (a) AS SELECT 1", "CREATE TABLE t (a INT) PARTITIONED BY x", "CREATE SCHEMA s")]
[T("move_partitioned_by_to_schema_columns", s, "hive") for s in ("CREATE TABLE t (a INT) PARTITIONED BY (b INT)", "CREATE TABLE t PARTITIONED BY (b INT) AS SELECT 1", "CREATE TABLE t (a INT) PARTITIONED BY (b)", "CREATE TABLE t (a INT)", "CREATE TABLE t (a INT) PARTITIONED BY x")]
[T("eliminate_join_marks", s, "oracle") for s in ("SELECT * FROM a, b WHERE a.x = b.y (+)", "SELECT * FROM a, b WHERE (a.x = b.y (+)) AND a.z = 1", "SELECT * FROM a, b, c WHERE a.x = b.y (+) AND a.x = c.y (+)", "SELECT * FROM a, b WHERE a.x (+) = b.y (+)", "SELECT * FROM a, b WHERE a.x (+) = 1 OR a.y = 2", "SELECT * FROM a WHERE a.x (+) = 1", "SELECT * FROM a, b WHERE b.x (+) = 1 AND b.y (+) = a.y", "SELECT * FROM a, b WHERE a.x (+) = b.x", "SELECT * FROM (SELECT 1 FROM a, b WHERE a.x = b.y (+)) AS s WHERE 1", "SELECT * FROM a JOIN b ON 1 WHERE a.x = b.y (+)")]
[T("any_to_exists", s) for s in ("SELECT 1 FROM t WHERE a > ANY(x) AND b LIKE ANY(y) AND c = ANY(SELECT 1)", "SELECT 1")]
[T("eliminate_window_clause", s) for s in ("SELECT SUM(a) OVER w, SUM(b) OVER (w ORDER BY c) FROM t WINDOW w AS (PARTITION BY b), v AS (w ROWS UNBOUNDED PRECEDING)", "SELECT SUM(a) OVER v FROM t WINDOW v AS (w), w AS (ORDER BY 1)")]
[T("inherit_struct_field_names", s, "bigquery") for s in ("SELECT ARRAY(STRUCT(1 AS a, 2 AS b), STRUCT(3, 4), (5, 6), STRUCT(7), (8, 9, 10), STRUCT(11 AS c, 12), 13)", "SELECT ARRAY(STRUCT(1), STRUCT(2))", "SELECT ARRAY(STRUCT(1 AS a, 2 AS b), (5, 6), (7, 8, 9))")]
[T("struct_kv_to_alias unnest_with_offset", x) for x in (e.Struct(expressions=[e.PropertyEQ(this=e.to_identifier("a"), expression=e.Literal.number(1)), e.Literal.number(2)]), e.Struct(expressions=[e.PropertyEQ(this=e.Literal.string("a"), expression=e.Literal.number(1))]))]
"""


DIALECT_HELPERS = """
def H(sql, read, *writes, **opts):
    return [err(lambda: sg.transpile(sql, read=read, write=w, **opts)) for w in writes]
H("WITH RECURSIVE t AS (SELECT 1) SELECT * FROM t", "", "hive", "spark")
H("SELECT SUM(a) FILTER (WHERE b > 1), COUNT(DISTINCT c) FILTER (WHERE d), COUNT(*) FILTER (WHERE d), ARRAY_AGG(a ORDER BY b) FILTER (WHERE c) FROM t", "duckdb", "snowflake", "tsql", "doris", "bigquery", "mysql")
H("SELECT STRPOS(a, 'b'), LOCATE('b', a, 2), INSTR(a, 'b', 2, 3), CHARINDEX('b', a, 2)", "oracle", "snowflake", "mysql", "drill", "tsql", "oracle", "presto", "tableau", "sqlite", "hive", "exasol", "teradata", "duckdb", "clickhouse", "bigquery", "postgres")
H("SELECT INSTR(a, 'b', -1, 2)", "bigquery", "mysql", "presto", "snowflake", "duckdb", "postgres")
H("SELECT TIMESTAMP(x), TIMESTAMP(x, 'Europe/Paris'), TIMESTAMP('2020-01-01', y)", "bigquery", "postgres", "presto", "snowflake", "duckdb")
H("SELECT COUNT_IF(a > 1), COUNT_IF(DISTINCT a > 1) FROM t", "", "singlestore", "postgres", "sqlite", "duckdb", "redshift")
H("SELECT TRIM(LEADING 'x' FROM a COLLATE utf8), TRIM(BOTH FROM b), TRIM(c, 'y')", "postgres", "mysql", "trino", "hive", "postgres", "oracle", "duckdb", "clickhouse", "tsql")
H("SELECT CONCAT(a, b), CONCAT(c), CONCAT_WS('-', a, b), CONCAT_WS(x, a) FROM t", "", "redshift")
H("SELECT a || CONCAT(b, c), x * CONCAT(d, e)", "postgres", "redshift")
H("SELECT CONCAT_WS()", "", "redshift")
H("SELECT DATE_TRUNC('quarter', x), DATE_TRUNC(y, MONTH)", "bigquery", "mysql", "doris", "starrocks", "sqlite", "tsql", "oracle")
H("SELECT DATE_ADD(x, INTERVAL 1 DAY), DATE_SUB(CAST(x AS DATE), 2, MONTH), TIMESTAMP_ADD(x, INTERVAL y HOUR), DATEADD(week, 1, x)", "bigquery", "duckdb", "postgres", "redshift", "materialize")
H("SELECT LAST_DAY(x), LAST_DAY(x, WEEK(MONDAY)), DATE_DIFF(a, b, WEEK(SUNDAY)), DATE_TRUNC(x, ISOWEEK), DATE_TRUNC(x, WEEK)", "bigquery", "snowflake", "duckdb", "databricks", "redshift", "postgres", "presto")
H("SELECT ARRAY(SELECT u FROM UNNEST(x) AS u WHERE u > 1), FILTER(x, a -> a > 1)", "bigquery", "postgres", "bigquery")
H("SELECT FILTER(x, (a, i) -> i > 1), FILTER(x, y)", "spark", "postgres", "bigquery")
H("SELECT REPEAT('a', 3), LPAD(x, 3), CAST(x AS VARCHAR), SHA2(x), SHA2(x, 512)", "snowflake", "bigquery", "duckdb", "redshift")
H("SELECT SEQUENCE(1, 5), SEQUENCE(CAST('2020-01-01' AS DATE), CAST('2020-02-01' AS DATE), INTERVAL 1 WEEK), SEQUENCE(a, b, INTERVAL '1' DAY), SEQUENCE(CAST(a AS TIMESTAMP), b)", "spark", "presto", "hive", "spark", "trino")
H("SELECT SEQUENCE(1, CAST(x AS DATE)), SEQUENCE(CURRENT_DATE, y)", "presto", "spark", "presto")
H("SELECT EXPLODE(x) FROM t", "spark", "presto", "duckdb")
H("SELECT * FROM t LATERAL VIEW EXPLODE(x) u AS a LATERAL VIEW POSEXPLODE(y) v AS p, q LATERAL VIEW OUTER INLINE(z) w AS c, d", "spark", "presto", "duckdb", "trino")
H("SELECT * FROM t LATERAL VIEW INLINE(z) w", "spark", "presto", "duckdb")
H("SELECT x -> '$.a[0]', x ->> 'b', x -> 1, JSON_EXTRACT_PATH(x, 'a', '2'), x #> '{a,1}'", "postgres", "postgres", "duckdb", "mysql", "redshift")
H("SELECT TIMESTAMP_FROM_PARTS(d, t), TIMESTAMP_FROM_PARTS(1, 2, 3, 4, 5, 6), TIMESTAMP_NTZ_FROM_PARTS(d, t)", "snowflake", "snowflake", "duckdb")
H("SELECT TO_CHAR(x), STR_TO_DATE(x, '%Y'), UNIX_TO_TIME(x), ANY_VALUE(x), MAX_BY(a, b), APPROX_QUANTILE(x, 0.5)", "", "hive", "postgres", "oracle")
"""

SETTINGS = """
[err(lambda: sorted(sg.Dialect.get_or_raise("snowflake, " + v).settings.items())) for v in ("a=true", "a=false", "a", "a=x")]
[err(lambda: sg.Dialect.get_or_raise(v).version) for v in ("duckdb, version=1", "duckdb, version=1.2.3.4", "duckdb, version=a.b", "duckdb, version=1, version=2")]
[err(lambda: sg.transpile("SELECT 1; SELECT 2", read=v)) for v in ("mysql, normalization_strategy=CASE_INSENSITIVE", "mysql, normalization_strategy=nope")]
"""


def blocks(table):
    """One case per expression line, with the shared lines and the statement lines before it."""
    shared, own = [], []
    for line in table.strip().split("\n"):
        if line.startswith(SHARED):
            shared.append(line)
            continue
        own.append(line)
        try:
            compile(line, "", "eval")
        except SyntaxError:
            continue
        yield "\n".join(shared + own)
        own = []


TOKENIZERS = """
tok = lambda f: [(t.token_type.name, t.text) for t in f()]
T = sg.Tokenizer
sqls = ['"a" `b` [c]', "1_000 1abc", "b'x' x'1' 'a\\\\nb'", "SHOW TABLES", "DESCRIBE t", "CREATE EXTERNAL TABLE t (a INT)", "SELECT `a`, \\"b\\"", "ALTER TABLE t ADD c INT"]
[err(lambda: tok(lambda: T(dialect=d).tokenize(s))) for d in ("", "tsql", "mysql", "hive", "bigquery", "athena") for s in sqls]
[err(lambda: tok(lambda: T().tokenize(s))) for s in sqls]
[err(lambda: tok(lambda: sg.Dialect.get_or_raise(d).tokenize(s))) for d in ("athena", "tsql", "") for s in sqls + ["SHOW 'x", "SELECT 'x", "SHOW `x"]]
[err(lambda: tok(lambda: sg.Dialect.get_or_raise(d).tokenize(s))) for d in ("athena", "mysql") for s in sqls]
[err(lambda: tok(lambda: sg.Dialect.get_or_raise(d).tokenizer_class().tokenize(s))) for d in ("athena", "tsql", "hive") for s in sqls]
[err(lambda: tok(lambda: sg.Dialect.get_or_raise("tsql").tokenizer_class(dialect="bigquery").tokenize(s))) for s in sqls]
"""

CLASS_ATTRIBUTES = """
names = "ALIAS_POST_TABLESAMPLE INDEX_OFFSET WEEK_OFFSET NORMALIZE_FUNCTIONS NULL_ORDERING TIME_FORMAT DATE_FORMAT DATEINT_FORMAT TYPED_DIVISION SAFE_DIVISION CONCAT_COALESCE CONCAT_WS_COALESCE TABLESAMPLE_SIZE_IS_PERCENT LOG_BASE_FIRST ARRAY_AGG_INCLUDES_NULLS UNNEST_COLUMN_ONLY STRICT_STRING_CONCAT SUPPORTS_USER_DEFINED_TYPES VALID_INTERVAL_UNITS PSEUDOCOLUMNS BIT_START BYTE_START HEX_START UNICODE_START REGEXP_EXTRACT_DEFAULT_GROUP".split()
dialects = ["", "bigquery", "snowflake", "tsql", "hive", "duckdb", "postgres", "presto", "mysql", "spark", "redshift", "oracle"]
def plain(v): return sorted(v) if isinstance(v, (set, frozenset)) else v
[(d, n, err(lambda: plain(getattr(sg.Dialect.get_or_raise(d), n)))) for d in dialects for n in names]
"""

# every name `attributes.rs` answers for
DIALECT_NAMES = "athena bigquery clickhouse databricks doris dremio drill druid duckdb dune exasol fabric hive materialize mysql oracle postgres presto prql redshift risingwave singlestore snowflake solr spark spark2 sqlite starrocks tableau teradata trino tsql".split()
ATTRIBUTE_NAMES = """IDENTIFIER_START IDENTIFIER_END QUOTE_START QUOTE_END SUPPORTED_SETTINGS CREATABLES SUPPORTS_FORWARD_ALIAS_REFS PREFER_PROJECTION_ALIASES_IN_DOT_PATHS TIME_MAPPING FORMAT_MAPPING INVERSE_TIME_MAPPING DESCRIBE_QUALIFIER_PARSERS DATE_PART_MAPPING INITCAP_DEFAULT_DELIMITER_CHARS CHAR_CAST_MAPPING SIGNED_CAST_MAPPING STRING_TYPE_MAPPING IGNORE_RESPECT_NULLS_WINDOW_FUNCTIONS ALIAS_POST_TABLESAMPLE ALIAS_POST_VERSION ALTER_TABLE_ADD_REQUIRED_FOR_EACH_COLUMN ALTER_TABLE_DROP_REQUIRED_FOR_EACH_COLUMN ALTER_TABLE_SUPPORTS_CASCADE ANNOTATE_ALL_SCOPES ARRAY_FUNCS_PROPAGATES_NULLS ARRAY_REMOVE_PROPAGATES_NULLS ASCII_ONLY_NORMALIZATION BYTE_STRINGS_SUPPORT_ESCAPED_SEQUENCES BYTE_STRING_IS_BYTES_TYPE COALESCE_COMPARISON_NON_STANDARD CONCAT_COALESCE CONCAT_WS_COALESCE COPY_PARAMS_ARE_CSV DISABLES_ALIAS_REF_EXPANSION DPIPE_IS_STRING_CONCAT EXCLUDES_PSEUDOCOLUMNS_FROM_STAR EXPAND_ONLY_GROUP_ALIAS_REF FOLD_MIXED_TEMPORAL_COMPARISONS FORCE_EARLY_ALIAS_REF_EXPANSION GROUP_BY_POSITIONS HAS_DISTINCT_ARRAY_CONSTRUCTORS HEX_LOWERCASE HEX_STRING_IS_INTEGER_TYPE IDENTIFIERS_CAN_START_WITH_DIGIT INITCAP_SUPPORTS_CUSTOM_DELIMITERS INTERSECT_BINDS_TIGHTER_THAN_UNION_AND_EXCEPT JSON_EXTRACT_SCALAR_SCALAR_ONLY JSON_PATH_SINGLE_DOT_IS_WILDCARD NORMALIZE_NOT_NULL NUMBERS_CAN_BE_UNDERSCORE_SEPARATED ON_CONDITION_EMPTY_BEFORE_ERROR OUTER_COLUMNS_SHADOW_TABLE_ALIASES PREFER_CTE_ALIAS_COLUMN PRIORITIZE_NON_LITERAL_TYPES PROJECTION_ALIASES_SHADOW_SOURCE_NAMES PROMOTE_TO_INFERRED_DATETIME_TYPE QUERY_RESULTS_ARE_STRUCTS REGEXP_EXTRACT_MISSING_GROUP_RETURNS_EMPTY REGEXP_EXTRACT_NO_MATCH_RETURNS_NULL REGEXP_EXTRACT_POSITION_OVERFLOW_RETURNS_NULL REQUIRES_PARENTHESIZED_STRUCT_ACCESS SAFE_DIVISION SAFE_TO_ELIMINATE_DOUBLE_NEGATION STAR_ILIKE_BACKSLASH_ESCAPE STRICT_JSON_PATH_SYNTAX STRICT_STRING_CONCAT STRINGS_SUPPORT_ESCAPED_SEQUENCES SUPPORTS_ALIAS_REFS_IN_JOIN_CONDITIONS SUPPORTS_COLUMN_JOIN_MARKS SUPPORTS_FIXED_SIZE_ARRAYS SUPPORTS_LIMIT_ALL SUPPORTS_NULL_TYPE SUPPORTS_ORDER_BY_ALL SUPPORTS_POSITIONAL_COLUMN_REFS SUPPORTS_STRUCT_STAR_EXPANSION SUPPORTS_UPDATE_OR SUPPORTS_USER_DEFINED_TYPES SUPPORTS_VALUES_DEFAULT TABLESAMPLE_SIZE_IS_PERCENT TABLES_REFERENCEABLE_AS_COLUMNS TABLE_ALIASES_SHADOW_COLUMN_NAMES TYPED_DIVISION UNNEST_COLUMN_ONLY UUID_IS_STRING_TYPE ARRAY_AGG_INCLUDES_NULLS LEAST_GREATEST_IGNORES_NULLS LOCKING_READS_SUPPORTED LOG_BASE_FIRST TRY_CAST_REQUIRES_STRING BIT_END BIT_START BYTE_END BYTE_START HEX_END HEX_START NORMALIZE_FUNCTIONS ORIGINAL_NAME_META_KEY UNICODE_END UNICODE_START CONVERT_FORMAT_MAPPING FORMAT_TIME_MAPPING INVERSE_JODA_TIME_MAPPING JODA_TIME_MAPPING MYSQL_INVERSE_TIME_MAPPING VECTOR_TYPE_ALIASES CREATABLE_KIND_MAPPING ESCAPED_SEQUENCES EXTRACT_DATE_PART_MAPPING IDENTIFIER_ESCAPED_SEQUENCES INVERSE_CREATABLE_KIND_MAPPING INVERSE_FORMAT_MAPPING INVERSE_VECTOR_TYPE_ALIASES UNESCAPED_SEQUENCES DATEINT_FORMAT DATE_FORMAT NULL_ORDERING TIME_FORMAT DATE_INTERVAL_DATE_UNITS PSEUDOCOLUMNS TABLE_PSEUDOCOLUMNS VALID_INTERVAL_UNITS INDEX_OFFSET REGEXP_EXTRACT_DEFAULT_GROUP WEEK_OFFSET""".split()


def plain(value):
    if isinstance(value, dict):
        return sorted(((plain(k), plain(v)) for k, v in value.items()), key=repr)
    if isinstance(value, (set, frozenset, tuple, list)):
        return sorted(map(plain, value), key=repr)
    return getattr(value, "__name__", getattr(value, "name", value))


def holders(package, dialect):
    found = importlib.import_module(package).Dialect.get_or_raise(dialect)
    return found, found.parser_class, found.generator_class

HELPER_FUNCTIONS = """
[helper.seq_get(s, i) for s in ([1, 2, 3], (), "ab", [None]) for i in (-4, -3, -1, 0, 1, 2, 9)]
[helper.csv(*a) for a in ((), ("a",), ("a", "", "b"), ("", ""))], helper.csv("a", "b", sep=" "), helper.csv("a", "", sep="")
[helper.camel_to_snake_case(s) for s in ("", "a", "A", "camelCase", "CamelCase", "HTTPServer", "a1B2", "x_Y", "éA")]
"""

NON_EXPRESSIONS = """
names = "unnest_generate_date_array_using_recursive_cte eliminate_distinct_on eliminate_qualify unqualify_unnest add_within_group_for_percentiles remove_within_group_for_percentiles add_recursive_cte_column_names pushdown_alias_column_names epoch_cast_to_ts eliminate_semi_and_anti_joins eliminate_full_outer_join unqualify_pivot_fields struct_kv_to_alias eliminate_join_marks any_to_exists inherit_struct_field_names unnest_to_explode".split()
[getattr(transforms, n)(v) for n in names for v in (5, "x", None)]
[transforms.explode_projection_to_unnest()(v) for v in (5, "x", None)]
[err(lambda: transforms.remove_unique_constraints(5)), err(lambda: transforms.move_schema_columns_to_partitioned_by("x"))]
importlib.import_module(sg.__name__ + ".generators.spark2")._unalias_pivot(5)
[err(lambda: transforms.unnest_with_offset(p("SELECT * FROM t CROSS JOIN UNNEST(x) AS u(a) WITH ORDINALITY", read="presto"), input_columns=c).sql()) for c in (("_u", "n"), ("t", "a"), ("", ""))]
[err(lambda: transforms.unnest_with_offset(p("SELECT * FROM UNNEST(x) WITH OFFSET AS n", read="bigquery"), require_alias=r, input_columns=("x", "n")).sql("bigquery")) for r in (True, False)]
"""

MISC = """
[err(lambda: p("x", into=k)) for k in (e.Add, e.Anonymous)]
[err(lambda: sg.parse("x", into=k)) for k in (e.Add,)]
err(lambda: e.maybe_parse("x", into=e.Add)), err(lambda: e.condition(None))
[e.Literal(this=v, is_string=False).to_py() for v in (float("nan"), 1.5)], err(lambda: e.Literal(this=float("inf"), is_string=False).to_py())
[err(lambda: n.to_py()) for n in (e.Boolean(this="x"), e.Boolean(this=1), e.Neg(this=e.true()), e.Neg(this=e.Literal(this=True, is_string=False)))]
serde = importlib.import_module(sg.__name__ + ".serde")
jsonpath = importlib.import_module(sg.__name__ + ".jsonpath")
[err(lambda: jsonpath.parse(s).sql()) for s in ("", "$[", "$.", "$['a", "$[?(", "a..b", "$[1:2:3]", "$[*]")]
[err(lambda: jsonpath.parse(s, dialect="bigquery").sql()) for s in ("$[", "$.a[", "[")]
trie = importlib.import_module(sg.__name__ + ".trie")
trie.in_trie(trie.new_trie(["cat"]), ""), trie.in_trie({}, []), trie.in_trie({"a": {}}, "")
schema = importlib.import_module(sg.__name__ + ".schema")
schema.nested_set({"a": 1}, [], 2), schema.nested_set({}, ("a", "b"), 2)
[e.convert(n, copy=c).sql() for n in (e.column("a"),) for c in (True, False)]
[err(lambda: e.to_table(s).sql()) for s in ("db.", "a b c d", "a.b c.", "..", "a b.c d", "x y z")]
err(lambda: e.alias_("x", "y", table=[e.to_identifier("c"), "d"]).sql())
[err(lambda: e.select("*").from_("t").join("u", join_type=j, on=o).sql()) for j, o in (("garbage ((", None), ("left", "(("), ("inner", ("a", "b = 1")))]
err(lambda: e.column("a").isin(query="((")), e.column("a").isin(query="SELECT 1").sql()
e.insert("SELECT 1", "t", columns=[e.to_identifier("a"), "b"], returning="*").sql()
e.values([(1, "x")], alias=e.to_identifier("v"), columns=[e.to_identifier("a"), "b"]).sql()
err(lambda: e.case("((")), e.case("x").when("1", "2").sql()
e.subquery("SELECT 1", e.to_identifier("s")).sql()
e.select("a").from_("t").ctas("u", properties={"format": "parquet", "x": 1}).sql("spark"), e.select("a").ctas("u", properties={}).sql()
e.func("abs", 1).sql(), e.column("a").div(2).sql(), (e.column("a") / 2).sql(), (2 / e.column("a")).sql()
[err(lambda: sg.parse_one("SELECT a", read="dax", schema=None).sql())]
[err(lambda: sg.Dialect.get_or_raise(s).settings) for s in ("mysql, a", "mysql, a=None", "snowflake, a=1, b=true, c", "dax, x=none")]
(lambda t: (t[0] == t[0], t[0] != t[1]))(sg.Tokenizer().tokenize("a b"))
"""

ALIAS_FLAGS = """
qualify = importlib.import_module(sg.__name__ + ".optimizer.qualify").qualify
dialects = ("", "postgres", "tsql", "clickhouse", "bigquery")
[qualify(p(s), schema={"t": {"a": "int", "x": "struct<y int>"}}, dialect=g, validate_qualify_columns=False).sql() for d in dialects for g in (d, sg.Dialect.get_or_raise(d)) for s in ("SELECT b + 1 AS c, a AS b FROM t", "SELECT t.a AS x, x.y AS z FROM t AS t")]
[(g.SUPPORTS_FORWARD_ALIAS_REFS, g.PREFER_PROJECTION_ALIASES_IN_DOT_PATHS) for g in map(sg.Dialect.get_or_raise, dialects)]
"""


class TestBindings(Cases, unittest.TestCase):
    def test_alias_flags(self):
        self.check_all(ALIAS_FLAGS)

    def test_tokenizers_table(self):
        self.check_all(TOKENIZERS)

    def test_every_class_attribute(self):
        compared = 0
        for dialect in ["", *DIALECT_NAMES]:
            for name in ATTRIBUTE_NAMES:
                for expected, got in zip(holders("sqlglot", dialect), holders("ferrosql", dialect)):
                    if hasattr(expected, name):
                        with self.subTest(dialect=dialect, name=name):
                            value = getattr(expected, name)
                            # of a table of parsers ferrosql has the names alone
                            value = list(value) if name == "DESCRIBE_QUALIFIER_PARSERS" else value
                            self.assertEqual(plain(getattr(got, name)), plain(value))
                        compared += 1
                        break
        self.assertGreater(compared, 3000)

    def test_attributes_table(self):
        self.check_all(CLASS_ATTRIBUTES)

    def test_helper_functions_table(self):
        self.check_all(HELPER_FUNCTIONS)

    def test_non_expressions_table(self):
        self.check_all(NON_EXPRESSIONS)

    def test_misc_table(self):
        self.check_all(MISC)


    def test_helpers(self):
        self.check_all(HELPERS)

    def test_errors(self):
        self.check_all(ERRORS)

    def test_attributes(self):
        self.check_all(ATTRIBUTES)

    def test_tokens(self):
        self.check_all(TOKENS)

    def test_anonymize(self):
        self.check_all(ANONYMIZE)

    def test_helper_module(self):
        self.check_all(HELPER_MODULE)

    def test_serde(self):
        self.check_all(SERDE)

    def test_jsonpath(self):
        self.check_all(JSONPATH)

    def test_diff(self):
        self.check_all(DIFF)

    def test_transform_errors(self):
        self.check_all(TRANSFORM_ERRORS)

    def test_overrides(self):
        self.check_all(OVERRIDES)

    def test_parsers(self):
        self.check_all(PARSERS)

    def test_athena(self):
        self.check_all(ATHENA)

    def test_transform_trees(self):
        self.check_all(TRANSFORM_TREES)

    def test_dialect_helpers(self):
        self.check_all(DIALECT_HELPERS)

    def test_settings(self):
        self.check_all(SETTINGS)

    def test_dialect_arguments(self):
        self.check_all(DIALECT_ARGUMENTS)

    def test_args(self):
        self.check_all(ARGS)

    def test_positions(self):
        self.check_all(POSITIONS)

    def test_scalars(self):
        self.check_all(SCALARS)

    def test_validation(self):
        self.check_all(VALIDATION)

    def test_subclasses(self):
        self.check_all(SUBCLASSES)

    def test_builders(self):
        self.check_all(BUILDERS)


def custom(package, transforms, **members):
    """A postgres dialect whose generator has `transforms` and `members`."""
    glot = importlib.import_module(package)
    postgres = type(glot.Dialect.get_or_raise("postgres"))
    generator = type("G", (postgres.generator_class,), {"TRANSFORMS": transforms, **members})
    return type("Custom", (postgres,), {"Generator": generator})


def boom(*_):
    raise ValueError("boom")


HELPER_CALLS = {
    "sql": lambda exp, col, query: lambda g, e: g.sql(col),
    "sql_key": lambda exp, col, query: lambda g, e: g.sql(e, "this"),
    "format_args": lambda exp, col, query: lambda g, e: g.format_args(col),
    "expressions": lambda exp, col, query: lambda g, e: g.expressions(sqls=[col]),
    "function_fallback_sql": lambda exp, col, query: lambda g, e: g.function_fallback_sql(exp.Upper(this=col.copy())),
    "op_expressions": lambda exp, col, query: lambda g, e: g.op_expressions("AND", exp.Tuple(expressions=[col.copy()])),
    "prepend_ctes": lambda exp, col, query: lambda g, e: g.prepend_ctes(query.copy(), "x"),
    "query_modifiers": lambda exp, col, query: lambda g, e: g.query_modifiers(query.copy(), "x"),
    "wrap": lambda exp, col, query: lambda g, e: g.wrap(col.copy()),
    "binary": lambda exp, col, query: lambda g, e: g.binary(exp.EQ(this=col.copy(), expression=col.copy()), "="),
    "naked_property": lambda exp, col, query: lambda g, e: g.naked_property(exp.Property(this=col.copy(), value=col.copy())),
    "no such method": lambda exp, col, query: lambda g, e: g.condition_sql(e),
}


class TestOverrideHelpers(unittest.TestCase):
    def outcomes(self, run):
        found = []
        for package in ("sqlglot", "ferrosql"):
            try:
                found.append(("ok", run(package)))
            except Exception as error:  # noqa: BLE001
                found.append(("error", type(error).__name__))
        return found

    def test_errors_of_helpers(self):
        for name, helper in HELPER_CALLS.items():

            def run(package, helper=helper):
                exp = importlib.import_module(package + ".expressions")
                query = importlib.import_module(package).parse_one("WITH c AS (SELECT a FROM t) SELECT a FROM t WHERE a")
                dialect = custom(package, {exp.Column: boom, exp.Where: helper(exp, exp.column("a"), query)})
                return exp.select("1").where("x").sql(dialect)

            with self.subTest(name):
                self.assertEqual(*self.outcomes(run))

    def test_generator_that_cannot_be_built(self):
        def run(package):
            exp = importlib.import_module(package + ".expressions")

            def init(*_, **__):
                raise KeyError("init")

            return exp.column("a").sql(custom(package, {exp.Column: lambda g, e: "x"}, __init__=init))

        self.assertEqual(*self.outcomes(run))


class TestBindingGuards(unittest.TestCase):
    """Refusals that sqlglot, being all Python, has no counterpart for."""

    def setUp(self):
        self.exp = importlib.import_module("ferrosql.expressions")
        self.glot = importlib.import_module("ferrosql")

    def test_generator_that_is_no_generator(self):
        dialect = custom("ferrosql", {self.exp.Column: lambda g, e: "x"}, __new__=lambda *_, **__: 5)
        with self.assertRaises(TypeError):
            self.exp.column("a").sql(dialect)

    def test_nested_override_limit(self):
        tree = self.exp.column("a")
        for _ in range(140):
            tree = self.exp.Paren(this=tree)
        with self.assertRaises(RecursionError):
            tree.sql(custom("ferrosql", {self.exp.Paren: lambda g, e: g.sql(e, "this")}))

    def test_helper_outside_an_override(self):
        with self.assertRaises(RuntimeError):
            self.glot.Dialect().generator_class().wrap(self.exp.column("a"))

    def test_private_arguments(self):
        node = self.exp.column("a")
        with self.assertRaises(ValueError):
            node._keys("nowhere")
        with self.assertRaises(RuntimeError):
            self.exp.Expr._register(int, "Nope")
        # a node that was never initialised can be dropped
        self.exp.Column.__new__(self.exp.Column)

    def test_private_functions_refuse_unknown_names(self):
        native = self.glot.ferrosql if hasattr(self.glot, "ferrosql") else importlib.import_module("ferrosql.ferrosql")
        row = ("NOPE", "x", 1, 1, 0, 0, [])
        for call in (
            lambda: native._anonymize("x", "nope", set()),
            lambda: native._anonymize_tokens([], "nope", set()),
            lambda: native._anonymize_tokens([row], "", set()),
            lambda: native._render("x", [], "nope"),
        ):
            with self.assertRaises(ValueError):
                call()
        with self.assertRaises(KeyError):
            self.exp._transform("nope", self.exp.column("a"))
        with self.assertRaises(ValueError):
            self.exp._binop(self.exp.column("a"), "Nope", 1)

    def test_transform_for_no_expression_class(self):
        with self.assertRaises(Exception):
            self.exp.column("a").sql(custom("ferrosql", {int: lambda g, e: "x"}))


if __name__ == "__main__":
    unittest.main()
