"""expressions/, ast/, serde, diff, jsonpath and anonymize: tree operations from Python, against sqlglot."""

import importlib
import json
import re
import unittest

from parity import Differences, ferrosql, outcome, sqlglot  # noqa: F401

PACKAGES = ("sqlglot", "ferrosql")


class Host:
    def __str__(self):
        return "  host\n    value"

    __repr__ = __str__


def show(value):
    """Anything a tree operation returns, comparable across the two packages."""
    if isinstance(value, (list, tuple)):
        return [show(v) for v in value]
    if isinstance(value, dict):
        return {k: show(v) for k, v in value.items()}
    if hasattr(value, "arg_types"):
        return repr(value), value.sql()
    if value is None or isinstance(value, (bool, int, str)):
        return value
    return type(value).__name__, str(value)


def run(package, script):
    """`script` with the package's names in scope; the value of `out`."""
    scope = {
        "exp": importlib.import_module(f"{package}.expressions"),
        "parse": importlib.import_module(package).parse_one,
        "serde": importlib.import_module(f"{package}.serde"),
        "json": json,
        "Host": Host,
    }
    exec(script, scope)  # noqa: S102
    return re.sub(r"_id=\d+", "_id=N", str(show(scope["out"])))


NUMBERS = [
    "0", "1", "01", "1_000", "1.5", "0.0", "1e3", "1E-7", "0.000001", "0.0000001", "123456789012345678901234567890", "1.23456789012345678901234567890123",
    "9999999999999999999999999999.5", "99999999999999999999999999995", "1.0000000000000000000000000005", "1.0000000000000000000000000015", "nan", "NaN123", "snan", "inf", "-infinity", "1e999999999999999999999",
    "0e5", "-0.0", " 2 ", "+3", "abc", "1.2.3", "", ".5", "5.", "e5", "nanx",
]

SCRIPTS = (
    [f"out = exp.Literal(this={n!r}, is_string=False).to_py()" for n in NUMBERS]
    + [f"out = exp.Neg(this=exp.Literal(this={n!r}, is_string=False)).to_py()" for n in NUMBERS]
    + [f"out = exp.Literal(this={n!r}, is_string=False).is_int" for n in NUMBERS]
    + [f"out = exp.Literal(this={v}, is_string={s}).to_py()" for v in ("1", "True", "-5", str(10**30), "None", "1.5") for s in (False, True)]
    + [f"out = exp.Boolean(this={v}).to_py()" for v in ("True", "1", str(10**30), "'x'", "None")]
    + [f"out = exp.Neg(this={v}).to_py()" for v in ("exp.Literal.string('a')", "exp.null()", "exp.Neg(this=exp.Literal.number(0))", "exp.Paren(this=exp.Literal.number(1))")]
    + [f"out = {e}.to_py()" for e in ("exp.null()", "exp.column('a')")]
    + [
        "out = exp.Expression().assert_is(exp.Column)",
        "out = exp.column('a').assert_is(exp.Column)",
        "out = exp.column('a').set_kwargs({'table': exp.to_identifier('t')})",
        "out = exp.to_identifier(exp.column('a'))",
        "out = exp.and_()", "out = exp.or_(None)", "out = exp.xor()",
        "out = exp.Dot.build([])", "out = exp.Dot.build([exp.to_identifier('a')])",
        "out = exp.column('a').parts", "out = exp.table_('a', 'b', 'c').parts", "out = parse('SELECT * FROM a.b.c.d').find(exp.Table).parts",
        "out = parse('a.b.c.d.e').parts", "out = parse('x').parts if False else exp.Dot(this=exp.Literal.number(1), expression=exp.to_identifier('a')).parts",
        "out = exp.Column().to_dot()", "out = parse('a.b.c.d.e.f').find(exp.Column).to_dot()", "out = parse('a.b').to_dot(include_dots=False)",
        "out = exp.Tuple(expressions=[exp.column('a')]).isin(unnest=exp.column('b'))", "out = exp.column('a').isin(unnest=exp.column('b'))",
        "out = exp.column('a').isin(query=parse('SELECT 1'))", "out = exp.Tuple().isin(1, query='SELECT 1')",
        "out = [exp.column('a').between(1, 2, symmetric=s) for s in (None, True, False)]",
        "out = exp.select('a').where().where('x', append=False).having()",
        "out = exp.select('a').from_('t').where('x').where('y').where('z', append=False)",
        "out = exp.var('')", "out = exp.var(exp.column('a'))", "out = exp.var('a')",
        "out = exp.to_identifier('a b')", "out = exp.parse_identifier('ab')", "out = exp.parse_identifier('a b')",
        "out = exp.merge(using=exp.Alias(this=exp.table_('s')), on='1', into='t', expressions=[])",
        "out = exp.merge('WHEN MATCHED THEN DELETE', using='s AS x', on='1', into='t', returning='*')",
        "out = exp.rename_table('a.b', 'c')", "out = exp.rename_column('t', 'a', 'b', exists=True)",
        "out = exp.replace_tables(parse('SELECT * FROM a.b, c(1), d'), {'a.b': 'x.y', 'c': 'z'}, copy=False)",
        "out = exp.replace_tables(parse('SELECT * FROM a'), {'a': 'x y z'})",
        "out = exp.expand(parse('SELECT * FROM a'), {'a': parse('SELECT 1 FROM b'), 'b': parse('SELECT 2')})",
        "out = exp.expand(parse('SELECT * FROM a'), {'a': exp.column('x')})",
        "out = exp.expand(exp.Select().from_(exp.Table()), {'a': parse('SELECT 1')})",
        # selects, names
        "out = [parse(s).named_selects for s in ('SELECT a, b AS c, 1 FROM t', 'SELECT 1 UNION SELECT 2 AS z', 'INSERT INTO t SELECT a FROM u', 'INSERT INTO t VALUES (1)', 'CREATE TABLE t AS SELECT a', 'CREATE TABLE t (a INT)', 'UPDATE t SET a = 1 RETURNING a, b', 'DELETE FROM t', 'PRAGMA x')]",
        "out = [parse(s).selects for s in ('SELECT a, b AS c FROM t', '(SELECT 1) UNION (SELECT 2)', 'DELETE FROM t RETURNING a')]",
        *[f"out = exp.{c}().selects" for c in ("Column", "Insert", "Create", "Union", "Subquery", "Unnest", "Lateral", "DerivedTableValue", "Values", "DML", "Explode", "Table", "VectorSearch")],
        *[f"out = exp.{c}().named_selects" for c in ("Column", "Insert", "Create", "Union", "Subquery", "Unnest", "Select", "Table")],
        "out = parse('SELECT * FROM VECTOR_SEARCH(TABLE a, \\'b\\', TABLE c)', read='bigquery').find(exp.VectorSearch).selects",
        "out = parse('SELECT * FROM VECTOR_SEARCH(TABLE a, \\'b\\', query_column_to_search => \\'x\\') AS v(x, y)', read='bigquery').find(exp.VectorSearch).selects",
        "out = exp.VectorSearch(query_table=exp.Kwarg(this=exp.var('a'), expression=exp.var('b'))).selects",
        "out = exp.VectorSearch(query_table=exp.table_('q')).selects",
        "out = parse('SELECT /*+ x */ * FROM a LEFT HASH JOIN b ON 1').args['joins'][0].hint",
        "out = exp.union('SELECT 1')", "out = exp.intersect('SELECT 1')", "out = exp.except_('SELECT 1')",
        "out = parse('((SELECT 1) UNION (SELECT 2)) UNION SELECT 3').select('b', copy=False)",
        "out = exp.Subquery(this=exp.column('a')).select('b')",
        "out = [parse(s).alias_or_name for s in ('SELECT 1', 'a AS b')] + [exp.From().alias_or_name, exp.Join().alias_or_name]",
        "out = [e.output_name for e in (exp.From(), exp.Bracket(this=exp.column('a'), expressions=[exp.Literal.number(1), exp.Literal.number(2)]), exp.Paren(), exp.Max(), exp.JSONExtract(expressions=[exp.column('a')]), exp.Bracket(this=exp.column('a'), expressions=[exp.column('b')]))]",
        "out = [exp.DataType.build(a).is_type(b) for a in ('int', 'array<int>', 'struct<a int>', 'x.y', 'decimal(1,2)') for b in ('int', 'array', 'array<int>', 'array<text>', 'struct<a int>', 'decimal', 'userdefined', 'x.y')]",
        "out = exp.DataType.build('foo', udt=True).is_type(exp.DType.USERDEFINED)",
        "out = [exp.DataType.build(d) for d in (exp.DType.INT, exp.to_identifier('x'), exp.column('a'))]",
        "out = exp.DataType.build(1)", "out = exp.DataType.build(None)",
        "out = exp.cast('a', 'int').is_type('int', 'text')", "out = exp.Cast().is_type('int')", "out = exp.Cast().to",
        # mutation
        "e = parse('f(a)'); e.append('expressions', exp.column('b')); e.append('new', 1); out = e",
        "e = parse('f(a, b, c)'); e.set('expressions', exp.column('z'), index=-1); e.set('expressions', None, index=0); e.set('expressions', [exp.column('p'), exp.column('q')], index=-9); out = e",
        "e = parse('f(a, b, c)'); e.set('expressions', None, index=9); e.set('expressions', exp.column('z'), index=1, overwrite=False); e.set('expressions', exp.column('w'), index=-3, overwrite=False); e.set('this', None, index=0); out = e",
        "e = parse('f(a, b)'); a = e.expressions[0]; a.replace(e); out = e",
        "e = parse('a + b'); out = [e.this.replace([exp.column('x'), exp.column('y')]), e]",
        "e = parse('f(a, b)'); out = [e.expressions[0].replace([exp.column('x'), exp.column('y')]), e]",
        "e = parse('a + b'); out = [e.this.replace(None), e, e.expression.pop(), e]",
        "e = parse('a + b'); out = [e.this.replace(e.this), e]",
        "e = exp.Interval(this=exp.Literal.string('1'), unit=exp.var('d')); out = [e, exp.TimeUnit(unit=exp.column('mm')), exp.DateAdd(this=exp.column('x'), expression=exp.Literal.number(1), unit=exp.column('t.d'))]",
        "out = parse('DATE_ADD(a, 1, qq)', read='snowflake').args",
        "out = parse('x + INTERVAL 1 DAY')",
        "out = exp.Alter(actions=[exp.column('a')]).actions", "out = parse('ALTER TABLE t DROP COLUMN a').actions",
        "out = exp.Array(expressions=[exp.column('a')]).name", "out = exp.VarMap().keys", "out = exp.VarMap().values", "out = exp.StarMap().values",
        # walks
        "e = parse('SELECT a, f(b, c + d) FROM t WHERE e'); out = [[n.sql() for n in e.walk(bfs=b)] for b in (True, False)] + [[n.sql() for n in e.walk(prune=lambda n: isinstance(n, exp.Func))], [n.sql() for n in e.find_all(exp.Column, bfs=False)], e.find(exp.Column).find_ancestor(exp.Select).sql(), e.find(exp.Column).depth, e.find(exp.Add).root().sql()]",
        "e = parse('f(a, b, c)'); out = [n.sql() for n in e.iter_expressions(reverse=True)] + [n.sql() for n in e.iter_expressions()]",
        "e = parse('f(a, b)'); out = []\nfor n in e.iter_expressions():\n    e.set('new', exp.column('z'))\n    out.append(n)",
        "e = parse('f(a, b)'); out = []\nfor n in e.walk():\n    out.append(n.sql())\n    if isinstance(n, exp.Anonymous): n.set('expressions', None)",
        "e = parse('f(a, b)'); out = []\nfor n in e.walk(bfs=False):\n    out.append(n.sql())\n    if isinstance(n, exp.Anonymous): n.set('expressions', None)",
        "e = exp.Anonymous(this='f', expressions=[1, exp.column('a'), 'x', exp.column('b')]); out = [list(e.iter_expressions()), list(e.iter_expressions(reverse=True)), list(e.walk())]",
        # repr / hash / eq
        "out = repr(exp.Literal.string('a\\n\\r\\t\\\\\\'\"\\x00\\x7f\\xa0\\u2028\\U000e0001\\U0001f600'))",
        "out = repr(exp.Anonymous(this='f', expressions=[[], [1, None, True, False], '  x\\n  y', Host(), 10**30, 1.5, exp.DType.INT]))",
        "out = repr(exp.Anonymous(this='f', expressions=[Host(), 'a']))",
        "out = repr(exp.Anonymous(this=Host()))",
        "e = exp.column('a'); e.add_comments(['c']); e.type = 'int'; out = repr(e)",
        "out = [hash(exp.Anonymous(this='f', expressions=[v])) == hash(exp.Anonymous(this='f', expressions=[w])) for v, w in ((True, 1), ('', 0), (False, 0), (-1, -2), (2**61 - 1, 0), (10**30, str(10**30)), ([1], [True]), (None, False))]",
        "out = [exp.Anonymous(this='f', expressions=[v]) == exp.Anonymous(this='f', expressions=[w]) for v, w in ((True, 1), ('', 0), (False, 0), (-1, -2), (None, False), ([1], [True]), (exp.DType.INT, 'INT'), (1, False))]",
        "h = Host(); out = [exp.Anonymous(this='f', expressions=[h]) == exp.Anonymous(this='f', expressions=[h]), bool(exp.Anonymous(this=h).this)]",
        # serde
        "e = parse('SELECT CAST(a AS STRUCT<x INT>) /* c */ FROM t'); e.meta['m'] = 1; e.selects[0].type = 'int'; out = [serde.dump(e), serde.load(serde.dump(e))]",
        "out = serde.load([])", "out = serde.load(None)",
        *[f"out = serde.load({payload})" for payload in (
            "[{'c': 'Nope'}]", "[{'c': 'sqlglot.expressions.core.Nope'}]", "[{'c': 'other.Column'}]", "[{'c': 'Column'}]", "[{'d': 'INT'}]", "[{'d': 'int'}]", "[{'v': 1}]",
            "[{'c': 'Column'}, {'c': 'Identifier'}]", "[{'c': 'Column'}, {'i': 0, 'c': 'Identifier'}]", "[{'c': 'Column'}, {'i': 0, 'k': 'this', 'c': 'Identifier'}]",
            "[{'c': 'Column'}, {'i': -2, 'k': 'this', 'c': 'Identifier'}]", "[{'c': 'Column'}, {'i': 7, 'k': 'this', 'v': 1}]", "[{'c': 'Column'}, {'i': -9, 'k': 'this', 'v': 1}]",
            "[{'v': 1}, {'i': 0, 'k': 'this', 'v': 1}]", "[{'c': 'Column'}, {'i': 0, 'k': 'alias', 'v': 1}]",
            "[{'c': 'Column', 't': [{'v': 1}]}]", "[{'c': 'Column', 't': [{'d': 'INT'}]}]", "[{'c': 'Column', 'm': {}}]", "[{'c': 'Column', 'o': ['x']}]",
        )],
        "e = parse('f(a, b)'); exp.replace_children(e, lambda n: n); out = e",
        "out = exp.DateAdd(this=exp.column('a'), expression=exp.Literal.number(1), unit=exp.var('mm')).interval()",
        "out = exp.column('a').to_s()",
        "e = parse('f(a, b, c)'); exp.replace_children(e, lambda n, x, y=None: [n, x.copy()] if n.name == 'a' else (y if n.name == 'b' else None), exp.column('p'), y=exp.column('q')); out = e",
        "e = parse('a + b'); exp.replace_children(e, lambda n: (exp.column('p'), exp.column('q'))); out = e",
        "e = parse('a + b'); exp.replace_children(e, lambda n: []); out = e",
        "out = [exp.DateSub(this=exp.column('a'), expression=exp.column('b')).interval(), exp.TimestampAdd(this=exp.column('a')).interval()]",
    ]
)


# known differences, all outside the core: not wired in the Python package, or an arg no class declares
KNOWN_SCRIPTS = [
    "out = serde.load([{'c': 'Column'}, {'i': 0, 'k': 'zzz', 'v': 1}])",
]


class TestTree(unittest.TestCase, Differences):
    def test_known_differences(self):
        for script in KNOWN_SCRIPTS:
            self.assertNotEqual(outcome(run, "ferrosql", script), outcome(run, "sqlglot", script))

    def test_scripts(self):
        for script in SCRIPTS:
            self.check(script, outcome(run, "sqlglot", script), outcome(run, "ferrosql", script))

    def test_diff(self):
        sql = [
            "SELECT a, b FROM t", "SELECT b, a, c FROM t WHERE x = 1", "SELECT a + b + c + d FROM t", "SELECT c + d + a + e FROM u",
            "SELECT TRUE, 1, x.y FROM t", "SELECT CAST(a AS INT) AS a, CAST(b AS TEXT) FROM t", "SELECT a FROM t JOIN u ON t.i = u.i", "x",
        ]

        def run_diff(package, source, target, matched, delta):
            module = importlib.import_module(f"{package}.diff")
            parse = importlib.import_module(package).parse_one
            source, target = parse(source), parse(target)
            kwargs = {"delta_only": delta}
            if matched == "columns":
                kwargs["matchings"] = list(zip(source.find_all(importlib.import_module(f"{package}.expressions").Column), target.find_all(importlib.import_module(f"{package}.expressions").Column)))
            elif matched == "foreign":
                kwargs["matchings"] = [(parse("zz"), target)]
            return [(type(e).__name__, show(vars(e) if not hasattr(e, "_fields") else e._asdict())) for e in module.diff(source, target, **kwargs)]

        for source in sql:
            for target in sql:
                for matched, delta in ((None, False), ("columns", True), ("foreign", False)):
                    case = (source, target, matched, delta)
                    self.check(case, outcome(run_diff, "sqlglot", *case), outcome(run_diff, "ferrosql", *case))

    def test_jsonpath(self):
        paths = [
            "$", "$.a.b", "a:b", "$..a", "$..*", "$.*", "$.", "$..", "$[0]", "$[-1]", "$[-]", "$[]", "$[,1]", "$[1,]", "$[1,2,'a']", "$[1:2:3]", "$[:]", "$[::2]",
            "$['a']", '$["a b"]', "$[*]", "$[?(@.a > 1)]", "$[(@.length-1)]", "$[?(", "$[(", "$[1", "$[1 2]", "$[99999999999999999999]", "$[-00099999999999999999999]", "$[1.5]", "$[1e3]",
            "$.`a b`", '$."a"', "$.a b c", "a b", "$ a", "$.a]", "$)", "$,", "@", "$.a-b", "$.[0]", "$.0", "*", "$.a..[0]", "'x'", '"x"', "$[a]", "é.ü[0]", "$['é'].ü w",
        ]

        def run_path(package, path, dialect):
            kwargs = {"dialect": dialect} if dialect else {}
            tree = importlib.import_module(f"{package}.jsonpath").parse(path, **kwargs)
            return repr(tree), tree.sql(dialect)

        for path in paths:
            for dialect in (None, "bigquery", "clickhouse", "snowflake", "nope"):
                case = (path, dialect)
                self.check(case, outcome(run_path, "sqlglot", *case), outcome(run_path, "ferrosql", *case))

    def test_anonymize(self):
        sql = [
            "SELECT secret_col, 'it''s', 12345, 1.5e10, -7 FROM my_table AS a -- note", "SELECT /* a /* nested */ b */ x FROM \"Quoted Name\"",
            "SELECT X'AB', B'10', N'x', r'\\d', $$body$$, $tag$body$tag$", "SELECT * FROM t WHERE d = DATE '2024-01-01' AND t = TIMESTAMP '2024-01-01 10:00:00.5'",
            "SELECT 'unterminated", "SELECT /* unterminated", "SELECT 0, 00, 007, 0.0, 1., .5, 100000000000000000000000000000", "SELECT `a`, [b] FROM c.d.e",
            "SELECT COUNT(*), my_udf(a), IF(a, 1, 2) FROM t", "SELECT {'a': 1}, @var, :param, ? FROM t", "#!hash\nSELECT 1 # c", "",
            "SELECT 'a@b.com', 'https://x.y/z?q=1', 'C:\\\\path', '12-34', '  ', ''", "SELECT 9, 99, 999, 9.99, 1e-9, 1_000", "SELECT '{{ jinja }}' FROM {{ tbl }}",
        ] + [f"SELECT {', '.join(f'col_{i}' for i in range(40))} FROM t", f"SELECT {', '.join(str(i % 10) for i in range(120))}"]

        def run_anonymize(package, sql, dialect):
            module = importlib.import_module(package)
            anonymize = module.anonymize.anonymize if package == "sqlglot" else module.anonymize
            tokens = anonymize(sql, dialect)
            return [(t.token_type.name, t.text, t.line, t.col, t.start, t.end, list(t.comments)) for t in tokens] if isinstance(tokens, list) else tokens

        for text in sql:
            for dialect in ("", "mysql", "bigquery", "snowflake", "postgres", "tsql", "clickhouse", "databricks"):
                case = (text, dialect)
                self.check(case, outcome(run_anonymize, "sqlglot", *case), outcome(run_anonymize, "ferrosql", *case))


if __name__ == "__main__":
    unittest.main()
