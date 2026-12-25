"""Corners of the annotator, simplify, normalize, canonicalize and the trees, against sqlglot."""

import importlib
import re
import unittest

from parity import Differences, ferrosql, outcome, sqlglot  # noqa: F401


def show(value):
    if isinstance(value, (list, tuple)):
        return [show(v) for v in value]
    if hasattr(value, "arg_types"):
        return repr(value)
    if value is None or isinstance(value, (bool, int, str)):
        return value
    return type(value).__name__, str(value)


def run(package, script):
    """`script` with the package's names in scope; the value of `out`."""
    module = lambda name: importlib.import_module(f"{package}.{name}")  # noqa: E731
    anonymize = module("anonymize").anonymize if package == "sqlglot" else importlib.import_module(package).anonymize
    scope = {
        "exp": module("expressions"), "parse": importlib.import_module(package).parse_one, "serde": module("serde"),
        "A": module("optimizer.annotate_types"), "annotate": module("optimizer.annotate_types").annotate_types,
        "schema": module("schema"), "diff": module("diff").diff,
        "S": module("optimizer.simplify").simplify, "normalize": module("optimizer.normalize").normalize,
        "canonicalize": module("optimizer.canonicalize").canonicalize, "anonymize": anonymize,
    }
    exec(script, scope)  # noqa: S102
    return re.sub(r"_id=\d+", "_id=N", str(show(scope["out"])))


ANNOTATOR = "A.TypeAnnotator(schema.ensure_schema({!r}))"
STRUCT = (
    "s = exp.DataType(this=exp.DType.STRUCT, nested=True, expressions=[exp.ColumnDef(this=exp.to_identifier('a')), "
    "exp.ColumnDef(this=exp.to_identifier('b'), kind=exp.DataType.build('int'))]); "
)
DOTS = (
    "col = exp.column('a'); col.meta['dot_parts'] = ['X', 'Y']; "
    "out = annotate(exp.select({}).from_('t'), schema={{'t': {{'a': '{}'}}}})"
)
PIVOT = "e = parse('SELECT * FROM t'); e.args['from_'].this.set('pivots', [{}]); out = annotate(e, schema={{'t': {{'a': 'int', 'c': 'int', 'd': 'text', 'k': 'int'}}}})"


def annotated(sql, dialect):
    return f"out = annotate(parse({sql!r}, read={dialect!r}), dialect={dialect!r})"


ANNOTATE = (
    [
        # one annotator over trees that are moved between calls
        f"t = {ANNOTATOR.format({'t': {'a': 'int'}})}; e = parse('SELECT q.c, x FROM (SELECT a, NULL AS x FROM t) AS q(c, x) UNION SELECT 1, 2'); "
        "t.annotate(e); other = exp.select('1').where(exp.column('z')); other.where(e, copy=False); t.annotate(e); out = [other, e]",
        f"t = {ANNOTATOR.format({'t': {'a': 'int'}})}; e = parse('SELECT q.c, x FROM t AS q(c, x), (SELECT NULL AS y UNION SELECT a FROM t) AS s'); "
        "t.annotate(e); big = exp.Tuple(expressions=[e]); t.annotate(e); t.annotate(big); out = big",
        f"t = {ANNOTATOR.format({})}; e = parse('x + NULL'); t.annotate(e); e.set('this', parse('1')); e.set('expression', parse('2')); t.annotate(e); out = e",
        "out = annotate(parse('WITH t AS (SELECT 1 AS a, 2 AS b) SELECT * FROM t PIVOT(SUM(a) FOR b IN (1)) AS t'))",
        "out = annotate(parse('SELECT * FROM t UNPIVOT(v FOR (a, b) IN ((c, d)))'), schema={'t': {'c': 'int', 'd': 'text'}})",
        "out = annotate(parse('SELECT * FROM a PIVOT(SUM(x) FOR k IN (1)) UNPIVOT(v FOR n IN (z))'), schema={'a': {'x': 'int', 'k': 'int'}})",
        "out = annotate(parse('SELECT * FROM a UNPIVOT(v FOR k IN (x, nope))'), schema={'a': {'x': 'int', 'y': 'int'}})",
        "out = annotate(parse('SELECT * FROM a PIVOT(SUM(x) AS s FOR k IN (1, 2))'), schema={})",
        "out = annotate(parse('SELECT * FROM a PIVOT(MY(x) FOR k IN (1))'), schema={'a': {'x': 'int', 'k': 'int'}})",
    ]
    + [
        PIVOT.format(p)
        for p in (
            "exp.Pivot(unpivot=True, expressions=[exp.column('v')], fields=[exp.In(this=exp.column('k'))])",
            "exp.Pivot(unpivot=True, fields=[exp.In(this=exp.column('k'), expressions=[exp.column('c')])])",
            "exp.Pivot(expressions=[parse('SUM(a)')], fields=[exp.column('k')])",
            "exp.Pivot(expressions=[parse('SUM(a)'), parse('MAX(a)')], fields=[exp.In(this=exp.column('k'), expressions=[exp.Literal.number(1), exp.Literal.number(2)])], columns=[exp.to_identifier('z')])",
            "exp.Pivot(expressions=[exp.column('nope')], fields=[exp.In(this=exp.column('k'), expressions=[exp.Literal.number(1)])], columns=[exp.to_identifier('z'), exp.to_identifier('w')])",
        )
    ]
    + [
        "out = annotate(exp.Lambda(this=exp.to_identifier('a'), expressions=[exp.to_identifier('a')]))",
        "out = annotate(exp.Transform(this=parse('[1]'), expression=exp.Lambda(this=exp.to_identifier('a'), expressions=[exp.column('a')])))",
        "out = annotate(exp.ArraySort(this=parse('[1]'), expression=exp.Lambda(this=exp.column('a'), expressions=[exp.var('a'), exp.to_identifier('b')])))",
        annotated("TRANSFORM([STRUCT(1 AS b)], a -> a.b.c.d)", "spark"),
        annotated("TRANSFORM([STRUCT(1 AS b)], x -> x.b + f(x).b)", "spark"),
        annotated("TRANSFORM([1], x -> y.x)", "duckdb"),
    ]
    # JSON and struct fields reached through dots
    + [DOTS.format(columns, kind) for kind in ("json", "int") for columns in ("col", "exp.Dot(this=col, expression=exp.Anonymous(this='f'))")]
    + [
        "e = parse('SELECT a.b.c FROM t'); col = e.find(exp.Column); col.meta['dot_parts'] = ['B', 'C']; "
        "e.set('expressions', [exp.Dot(this=exp.Dot(this=col.copy(), expression=exp.Anonymous(this='f')), expression=exp.Literal.number(1))]); out = annotate(e, schema={'t': {'b': 'json'}})",
        DOTS.format("exp.Dot(this=exp.Dot(this=col, expression=exp.to_identifier('x')), expression=exp.to_identifier('y'))", "struct<x struct<y int>>"),
        "out = [annotate(parse(s, read='bigquery'), dialect='bigquery') for s in ('-1.5 / CAST(x AS FLOAT64)', 'CAST(x AS FLOAT64) / -1.5', '(-(1.5)) / CAST(x AS NUMERIC)', 'CAST(x AS NUMERIC) / (1.5)')]",
        f"e = exp.Div(this=exp.Literal.number(1), expression=exp.Literal.number(2)); {ANNOTATOR.format({})}._annotate_div(e); out = e",
        "out = [annotate(exp.Literal.number(s), dialect=d) for s in ('999999999999999999999999999999999999999999', '-999999999999999999999999999999999999999999', str(2**127), str(2**128 - 1)) for d in ('', 'spark', 'bigquery')]",
        "out = [annotate(parse(s, read='duckdb'), dialect='duckdb') for s in ('STRUCT_PACK(a := 1)[1]', 'CAST(x AS STRUCT(a INT, b TEXT))[-1]', 'CAST(x AS STRUCT(a INT, b TEXT))[- -1]')]",
        "out = [annotate(parse(s, read=d), dialect=d) for d in ('', 'spark', 'bigquery', 'snowflake') for s in ('CAST(x AS STRUCT<INT, TEXT>)[1]', 'CAST(x AS STRUCT<a INT, b TEXT>)[-(-1)]', 'CAST(x AS STRUCT<a INT, b TEXT>)[99]')]",
        "out = [annotate(exp.Struct(expressions=[e])) for e in (exp.PivotAlias(this=exp.Literal.number(1), alias=exp.to_identifier('z')), exp.Dot(this=exp.column('a'), expression=exp.to_identifier('f')), exp.Dot(this=exp.column('a'), expression=exp.Anonymous(this='f')), exp.Alias(this=exp.Literal.number(1), alias=exp.to_identifier('z')))]",
        "out = [annotate(exp.Extract(this=exp.var(p), expression=exp.column('a'))) for p in ('DATETIME', 'TIME', 'DATE', 'datetime', 'YEAR')]",
        "out = [annotate(exp.WithinGroup(this=exp.PercentileDisc(this=exp.Literal.number(1)), expression=o)) for o in (None, exp.Order(expressions=[]), exp.Order(expressions=[exp.Ordered(this=exp.Literal.number(1))]))]",
        # struct fields without a type
        STRUCT + "out = annotate(exp.StarMap(this=exp.cast(exp.column('a'), s)))",
        STRUCT + "out = annotate(exp.ToMap(this=exp.cast(exp.column('a'), s)))",
        STRUCT + "e = exp.select('a', 'b').from_(exp.Unnest(expressions=[exp.cast(exp.column('x'), exp.DataType(this=exp.DType.ARRAY, expressions=[s], nested=True))], alias=exp.TableAlias(this=exp.to_identifier('u')))); out = annotate(e, dialect='bigquery')",
        "out = [annotate(parse(f'SELECT c FROM t LATERAL VIEW {f} v AS c', read='spark'), dialect='spark', schema={'t': {'a': 'int', 's': 'array<struct<x:int>>'}}) for f in ('INLINE(s)', 'my_udf(a)', 'EXPLODE(nope)')]",
        "e = parse('SELECT a FROM (SELECT b AS a) AS s'); A.TypeAnnotator(schema.ensure_schema({})).annotate(e, annotate_scope=False); out = e",
        annotated("SELECT -(CAST(x AS UInt16)), -(CAST(x AS UInt64)), -(CAST(x AS Nullable(UInt32))), -(CAST(x AS UInt128))", "clickhouse"),
        annotated("SELECT x IN (((SELECT 1))), ((SELECT CAST(1 AS UInt8)))", "clickhouse"),
        annotated("SELECT (SELECT 1, 2), -y", "clickhouse"),
    ]
    + [annotated("SELECT CAST(a AS UNSIGNED) + 1, 1 - CAST(a AS UNSIGNED), CAST(a AS UBIGINT) * CAST(b AS INT)", d) for d in ("mysql", "doris", "singlestore", "starrocks")]
    + [
        annotated(s, "bigquery")
        for s in (
            "SELECT ARRAY(SELECT AS STRUCT z AS a, 1 AS b)", "SELECT ARRAY(SELECT AS STRUCT z)", "SELECT ARRAY(SELECT AS VALUE STRUCT(1 AS a))", "SELECT ARRAY(SELECT AS STRUCT 1, 2)",
            "SELECT ARRAY_CONCAT([NULL], ['a'])", "SELECT ARRAY_CONCAT([STRUCT(NULL AS a)], [STRUCT(1 AS a)])", "SELECT COALESCE([NULL], [1])",
        )
    ]
    + [
        annotated(s, d)
        for d in ("duckdb", "snowflake", "spark", "databricks", "hive", "redshift")
        for s in ("SELECT ARRAY_CONCAT(ARRAY(NULL), ARRAY('a'))", "SELECT ARRAY_CAT(ARRAY_CONSTRUCT(NULL), ARRAY_CONSTRUCT(1))", "SELECT DECODE(x, 1, 2)", "SELECT DECODE(x, 1, 2, 3)")
    ]
)

BEYOND = "999999999999999999999999999999999999999999"

SIMPLIFY = [
    f"out = S(parse('{s}'))"
    for s in (
        f"1 - {BEYOND}", f"{BEYOND} + -{BEYOND}", f"-{BEYOND} + 5", f"{BEYOND} * 0", f"-{BEYOND} * -3", f"{BEYOND} - {BEYOND}0", f"-{BEYOND} - -{BEYOND}",
        f"{BEYOND} > 1", f"-{BEYOND} < -1.5", f"0.0 < {BEYOND}", f"x > {BEYOND} AND x > 1", f"x = {BEYOND} AND x < 0", f"CAST({BEYOND} AS INT) = 1", f"{BEYOND} / 2",
        "1000000000000000000000000000000000000000 - 1", "1234567890123456789012345678901.5 / 1.0", "123456789012345678901234567890123.5 / 3",
        "x = 1 AND x IS 2", "x IS 1 AND x IS 2", "NOT ((NULL))",
    )
] + [
    "out = S(exp.Is(this=exp.Literal.number(1), expression=exp.Literal.number(1), negate=True))",
    "out = S(parse(\"c + INTERVAL '1' foo = CAST('2024-01-01' AS DATE)\"))",
    "out = S(parse(\"c + INTERVAL 'x' DAY = CAST('2024-01-01' AS DATE)\"))",
    "out = S(parse(\"DATE_TRUNC('month', c) = CAST('x' AS DATE)\"))",
    "out = S(parse(\"DATE_TRUNC('month', CAST('2024-05-05' AS TEXT))\"))",
    "out = S(exp.DateTrunc(this=exp.cast('2024-05-05', 'date'), unit=exp.var('month'), zone='x'))",
    "out = S(exp.And(this=exp.column('x')))",
    "out = S(exp.Is(this=exp.column('a'), expression=exp.Not(this=exp.null())))",
    "out = S(exp.DPipe(this=exp.column('a'), expression=exp.DPipe(this=exp.Literal.string('b'), expression=exp.Literal.string('c'))))",
    "out = S(exp.DateAdd(this=exp.column('x'), unit=exp.var('day')))",
    "out = S(exp.EQ(this=exp.DateAdd(this=exp.column('x')), expression=exp.cast('2024-01-01', 'date')))",
    "out = [S(exp.and_(exp.Pos(this=v), exp.column('a'))) for v in (exp.DType.INT, exp.Var(this=exp.DType.INT), [exp.DType.INT, 'x'])]",
    "out = S(exp.and_(exp.Pow(this=exp.DType.INT, expression=exp.DType.TEXT), exp.column('a')))",
    "class H:\n    def __str__(self): return 'h'\n    __repr__ = __str__\nout = S(exp.or_(exp.Anonymous(this='f', expressions=[H()]), exp.Anonymous(this='f', expressions=[H()])))",
    "out = S(exp.Add(this=exp.Literal(this=True, is_string=False), expression=exp.Literal.number(1)))",
    "out = [S(e) for e in (exp.Coalesce(), exp.If())]",
]

NORMALIZE = [
    f"out = normalize({e}, dnf={dnf})"
    for dnf in (False, True)
    for e in (
        "exp.or_(exp.and_('a', 'b'), exp.Between(this=exp.column('x')))", "exp.Between(this=exp.column('x'))",
        "exp.Or(this=exp.And(this=exp.column('a'), expression=exp.column('b')), expression=exp.column('x'))",
        "exp.or_(exp.and_(exp.Anonymous(this=1), 'b'), 'c')",
        "exp.and_('x', exp.or_(exp.and_(exp.Anonymous(this=1), 'b'), 'c'), dialect='')", "parse('a OR (b OR (c AND c))')", "parse('(a AND a) OR (b AND b)')", "parse('a OR b OR (c AND (d OR NOT d))')",
    )
]

CANONICALIZE = [
    f"out = canonicalize(parse({sql!r}, read={d!r}), dialect={d!r})"
    for d in ("", "mysql", "redshift")
    for sql in ("SELECT TIMESTAMP('2024-01-01')", "SELECT TIMESTAMP(x) FROM t", "TIMESTAMP(x, 'UTC')", "DATE_ADD(x, 1, 'day')", "SELECT DATE_TRUNC('month', x) FROM t", "a = b", "a BETWEEN 1 AND 2")
] + [
    f"out = canonicalize(annotate(parse({sql!r}, read={d!r}), schema={{'t': {{'d': 'date', 'x': 'text', 'a': 'datetime'}}}}, dialect={d!r}), dialect={d!r})"
    for d in ("", "redshift", "tsql")
    for sql in ("SELECT d = 'x', a > 'y' FROM t", "SELECT TIMESTAMP(x), TIMESTAMP(d) FROM t")
] + [
    f"out = canonicalize({e})"
    for e in ("exp.Timestamp(this=exp.Literal.string('a'))", "exp.DateAdd()", "exp.DateTrunc()", "exp.EQ(this=exp.column('x'))", "exp.Between(this=exp.column('x'))")
]

TREES = [
    "out = exp.func('foo', x=1)", "out = exp.func('foo')",
    "p = exp.Pivot(unpivot=True, expressions=[exp.to_identifier('v')], fields=[exp.column('k')]); out = p.output_columns(['a'])",
    "out = exp.Pivot(fields=[], expressions=[]).output_columns(['a'])",
    "out = [exp.DataType.build(a).is_type(b) for a in ('INTERVAL DAY', 'INTERVAL DAY TO SECOND') for b in ('INTERVAL DAY', 'INTERVAL HOUR', 'INTERVAL')]",
    "out = [exp.Literal(this=True, is_string=False).to_py(), exp.Boolean().to_py(), exp.Neg(this=exp.Literal(this=True, is_string=False)).to_py()]",
    "out = serde.dump(exp.Expression())",
    "out = serde.load([{'c': 'Column'}, {'i': 0, 'k': 'zzz', 'v': 1}, {'i': 0, 'k': 'zzz', 'v': 2}])",
    "out = [exp.JSONPath(expressions=e).sql(d) for e in (['.a'], [exp.JSONPathRoot(), '.b', 'c d'], [exp.JSONPathRoot(), exp.JSONPathKey(this='a'), 'x']) for d in ('', 'mysql', 'bigquery', 'tsql')]",
    "out = exp.JSONPath(expressions=[exp.JSONPathRoot(), exp.column('a')]).sql()",
    "out = [exp.JSONPath(expressions=[exp.JSONPathRoot(), exp.JSONPathKey(this='a')]).sql(d) for d in ('redshift', 'snowflake', 'doris', 'spark')]",
    "out = [exp.JSONPathFilter(this='a').sql(d) for d in ('', 'tsql', 'snowflake')]",
    "out = [exp.JSONPath(expressions=[exp.JSONPathRoot(), exp.JSONPathSubscript(this=\"a'b\")]).sql(d) for d in ('', 'bigquery', 'snowflake', 'redshift', 'tsql', 'spark', 'clickhouse', 'duckdb', 'postgres')]",
    "out = [type(e).__name__ for e in diff(parse('SELECT f(1)'), exp.Select())]",
] + [
    f"r = anonymize({sql!r}, {d!r}); out = [(t.text, t.line, t.col) for t in r] if isinstance(r, list) else r"
    for d in ("", "postgres", "snowflake", "clickhouse")
    for sql in (
        "SELECT 1\n  ,'abc", "SELECT\n /* x", "SELECT " + "1" * 4500, "SELECT " + "1." + "2" * 4500 + "e3", "/* a /* b */", "SELECT /* a /* b /* c",
        "$t$abc$t$", "$$abc$$", "$a$$a$", "SELECT $abc$x$abc$",
    )
]


BRACKET = "out = annotate(exp.Bracket(this=parse('CAST(x AS STRUCT<a INT>)'), expressions=[exp.Literal.number(0)], offset={}), dialect='spark')"


def _ann(sql, schema, dialect=""):
    return f"out = annotate(parse({sql!r}, read={dialect!r}), dialect={dialect!r}, schema={schema!r})"


S = {"t": {"a": "int", "c": "int", "d": "text", "k": "int"}}

# sqlglot crashes on some of these, which `check` skips
REST = [
    BRACKET.format(True),
    BRACKET.format(False),
    "d = diff(exp.Boolean(this=True), exp.Boolean(this=1), delta_only=True); out = [type(e).__name__ for e in d]",
    "out = annotate(exp.Paren(this=exp.Subquery(this=parse('SELECT CAST(1 AS UInt8)', read='clickhouse'))), dialect='clickhouse')",
    "out = annotate(parse('SELECT ((SELECT CAST(1 AS UInt8))), -((x))', read='clickhouse'), dialect='clickhouse')",
 _ann("SELECT t.x, t.k FROM UNNEST([1]) AS t PIVOT(SUM(x) FOR k IN (1))", {}),
 _ann("SELECT q.x, q._col_0 FROM LATERAL (SELECT 1) AS q PIVOT(SUM(x) FOR k IN (1))", {}),
 _ann("WITH w AS (SELECT 1 AS a) SELECT z.v FROM zz AS z PIVOT(SUM(a) FOR k IN (1))", {}),
 PIVOT.format("exp.Pivot(unpivot=True, expressions=[exp.column('v')], fields=[exp.In(expressions=[exp.column('c')])])").replace("SELECT * FROM t","SELECT t.v, t.k FROM t"),
 PIVOT.format("exp.Pivot(unpivot=True, fields=[exp.In(this=exp.column('k'), expressions=[exp.column('c')])])").replace("SELECT * FROM t","SELECT t.k, t.a FROM t"),
 PIVOT.format("exp.Pivot(expressions=[parse('SUM(a)')], fields=[exp.column('k')])").replace("SELECT * FROM t","SELECT t.k, t.a FROM t"),
 PIVOT.format("exp.Pivot(expressions=[parse('SUM(a)'), parse('MAX(a)'), parse('MIN(a)')], fields=[exp.In(this=exp.column('k'), expressions=[exp.Literal.number(1)])], columns=[exp.to_identifier('z')])").replace("SELECT * FROM t","SELECT t.z, t.a FROM t"),
 _ann("SELECT t.c, t.\"1\" FROM t PIVOT(SUM(a) FOR k IN (1))", S),
 _ann("SELECT t.zz, t.\"1\" FROM t PIVOT(SUM(nope) FOR k IN (1))", S),
 _ann("SELECT u.a FROM TABLE(f(1)) AS u", {}),
 _ann("SELECT u.a FROM TABLE(f(1)) AS u(a)", {}, 'snowflake'),
 _ann("SELECT u.a FROM (VALUES (x)) AS u(a)", {}),
 _ann("SELECT u.a FROM UNNEST(x) AS u(a)", {}),
 "from_ = exp.table_('t'); u = exp.Unnest(expressions=[exp.cast('x', exp.DataType(this=exp.DType.ARRAY, expressions=[exp.DataType(this=exp.DType.STRUCT, nested=True, expressions=[exp.ColumnDef(this=exp.to_identifier('a')), exp.ColumnDef(this=exp.to_identifier('b'), kind=exp.DataType.build('int'))])], nested=True))], alias=exp.TableAlias(this=exp.to_identifier('u'))); out = annotate(exp.select('u.a', 'u.b').from_(u), dialect='bigquery')",
 "e = parse('SELECT a FROM t'); col = e.find(exp.Column); col.meta['dot_parts'] = ['P','Q','R']; e.set('expressions', [exp.Dot(this=col.copy(), expression=exp.Anonymous(this='f'))]); out = annotate(e, schema={'t': {'a': 'json'}})",
 "e = parse('SELECT a FROM t'); col = e.find(exp.Column); col.meta['dot_parts'] = ['P','Q','R']; e.set('expressions', [exp.Dot(this=col.copy(), expression=exp.Literal.number(1))]); out = annotate(e, schema={'t': {'a': 'json'}})",
 "e = parse('SELECT a FROM t'); col = e.find(exp.Column); col.meta['dot_parts'] = ['P','Q','R']; e.set('expressions', [exp.Dot(this=col.copy())]); out = annotate(e, schema={'t': {'a': 'json'}})",
 "out = annotate(exp.Add(this=exp.Literal.number(1)))",
 "out = annotate(exp.Struct(expressions=[exp.Add(this=exp.Literal.number(1))]))",
 "out = annotate(exp.Bracket(this=parse('CAST(x AS STRUCT<a INT, b TEXT>)'), expressions=[exp.Literal(this='-1', is_string=False)]), dialect='spark')",
 "out = annotate(exp.Bracket(this=parse('CAST(x AS STRUCT<a INT, b TEXT>)'), expressions=[exp.Literal(this='+1', is_string=False)]), dialect='duckdb')",
 "out = annotate(exp.ToMap(this=exp.cast('a', 'int')))",
 "out = annotate(exp.StarMap(this=parse('STRUCT(1 AS a)')))",
 _ann("SELECT CAST(a AS UBIGINT) + CAST(b AS INT) FROM t", {}, 'mysql'),
 _ann("SELECT a + 1, a + b FROM t", {'t':{'a':'ubigint','b':'int'}}, 'mysql'),
 _ann("SELECT ARRAY_CONCAT(CAST(NULL AS ARRAY<INT>), [1]), COALESCE([CAST(NULL AS STRING)], [1]), COALESCE(NULL, 1)", {}, 'bigquery'),
 _ann("SELECT ARRAY_CONCAT([NULL], [[1]]), ARRAY_CONCAT([], [1])", {}, 'bigquery'),
 _ann("SELECT -(x), -(CAST(y AS UInt8))", {}, 'clickhouse'),
 _ann("SELECT ((SELECT CAST(1 AS UInt8))) + 1", {}, 'clickhouse'),
 _ann("SELECT -(f(1))", {}, 'clickhouse'),
 _ann("SELECT ARRAY(SELECT AS STRUCT CAST(1 AS INT64) AS a)", {}, 'bigquery'),
 _ann("SELECT ARRAY(SELECT AS STRUCT 1)", {}, 'bigquery'),
 _ann("SELECT ARRAY(SELECT AS STRUCT x AS a FROM t)", {}, 'bigquery'),
 _ann("SELECT ARRAY(SELECT AS VALUE STRUCT(1 AS a, 2 AS b))", {}, 'bigquery'),
 "out = S(parse(\"x + INTERVAL '1' DAY = CAST('bad' AS DATE)\"))",
 "out = S(parse(\"x + INTERVAL 'y' DAY = CAST('2024-01-01' AS DATE)\"))",
 "out = S(parse(\"DATE_TRUNC('month', x) = '2024-01-01'\"))",
 "out = S(parse(\"DATE_TRUNC('month', x) BETWEEN CAST('2024-01-01' AS TEXT) AND '2024-02-01'\"))",
 "out = S(parse(\"CAST(x AS DATE) + INTERVAL '1' DAY > CAST('2024-01-01' AS DATE)\"))",
 "out = S(exp.Is(this=exp.Literal.number(1), expression=exp.Not(this=exp.Literal.number(1))))",
 "out = S(exp.Is(this=exp.column('x'), expression=exp.Not(this=exp.true())))",
 "out = S(exp.or_(exp.Anonymous(this=exp.DType.INT), exp.Anonymous(this=exp.DType.INT), 'a'))",
 "out = S(exp.or_(exp.Anonymous(this=1.5), 'a'))",
 "out = S(exp.or_(exp.Anonymous(this=True), 'a'))",
 "out = S(exp.and_(exp.Pos(this=exp.DType.INT), exp.Pos(this=exp.DType.INT), 'a'))",
 "out = canonicalize(exp.DateTrunc(this=exp.column('x'), unit=exp.var('day')))",
 "out = canonicalize(exp.DateAdd(this=exp.column('x')))",
 "out = canonicalize(parse('CAST(\\'2024-01-01\\' AS DATE) < \\'2024-13-45\\''))",
 "out = canonicalize(annotate(parse(\"CAST('2024' AS DATE) = 'x'\")))",
 "out = normalize(exp.Or(this=exp.And(this=exp.column('a'), expression=exp.column('b'))))",
]


class TestEdges(unittest.TestCase, Differences):
    def compare(self, scripts):
        for script in scripts:
            self.check(script, outcome(run, "sqlglot", script), outcome(run, "ferrosql", script))

    def test_annotate(self):
        self.compare(ANNOTATE)

    def test_simplify(self):
        self.compare(SIMPLIFY)

    def test_normalize(self):
        self.compare(NORMALIZE)

    def test_canonicalize(self):
        self.compare(CANONICALIZE)

    def test_rest(self):
        self.compare(REST)

    def test_trees(self):
        self.compare(TREES)


if __name__ == "__main__":
    unittest.main()
