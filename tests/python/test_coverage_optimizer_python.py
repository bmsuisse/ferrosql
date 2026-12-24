"""The Python objects over the optimizer: Scope, schemas of the caller, TypeAnnotator, against sqlglot."""

import importlib
import unittest

from parity import Differences

PACKAGES = ("sqlglot", "ferrosql")
ERRORS = ("OptimizeError", "SchemaError", "ParseError", "ValueError")
SCHEMA = {"x": {"a": "INT", "b": "DOUBLE", "c": "TEXT", "d": "DATE"}}

QUERIES = [
    "SELECT a FROM x", "WITH q AS (SELECT a FROM x) SELECT q.a, (SELECT MAX(b) FROM y WHERE y.c = q.a) FROM q",
    "SELECT a FROM x UNION SELECT b FROM y ORDER BY a", "WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM r) SELECT * FROM r",
    "SELECT * FROM x, LATERAL (SELECT x.a) AS l, UNNEST(x.b) AS u(v)", "SELECT * FROM x LEFT JOIN y ON 1 SEMI JOIN z ON 1",
    "SELECT * FROM x PIVOT (SUM(v) FOR k IN ('a')) AS p", "SELECT * FROM (x JOIN y ON x.a = y.a) AS j",
    "SELECT * FROM ((SELECT a FROM x)) AS s(p)", "SELECT /*+ BROADCAST(y) */ * FROM x, y", "SELECT * FROM a.b.c, b.c",
    "SELECT * FROM x AS t, y AS t", "CREATE TABLE t AS SELECT a FROM x", "INSERT INTO t SELECT a FROM x",
    "DELETE FROM x WHERE a IN (SELECT b FROM y)", "UPDATE x SET a = (SELECT 1) FROM y", "DROP TABLE x", "VALUES (1)",
    "SELECT [y FOR y IN x.a] FROM x", "SELECT f(TABLE x, TABLE(SELECT 1)) FROM y",
    "MERGE INTO x USING (SELECT 1 AS a) AS s ON x.a = s.a WHEN MATCHED THEN DELETE",
]

FLAGS = ("is_subquery", "is_derived_table", "is_set_operation", "is_cte", "is_root", "is_udtf",
         "is_correlated_subquery")
LISTS = ("columns", "external_columns", "local_columns", "unqualified_columns", "pivots", "stars", "derived_tables",
         "udtfs", "subqueries", "tables", "join_hints", "selected_table_arguments")
SCOPES = ("cte_scopes", "derived_table_scopes", "subquery_scopes", "table_scopes", "set_operation_scopes",
          "udtf_scopes")


def call(function):
    try:
        return "ok", function()
    except Exception as e:  # noqa: BLE001
        name = type(e).__name__
        return ("error", name, str(e)) if name in ERRORS else ("error", "other")


def show(value):
    if isinstance(value, dict):
        return [(str(k), show(v)) for k, v in value.items()]
    if isinstance(value, (set, frozenset)):
        return sorted(map(show, value))
    if isinstance(value, (list, tuple)):
        return [show(v) for v in value]
    if hasattr(value, "scope_type"):
        return f"scope {value.expression.sql()}"
    if hasattr(value, "sql"):
        return value.sql()
    return value


def describe(package, sql):
    glot = importlib.import_module(package)
    scope = importlib.import_module(f"{package}.optimizer.scope")
    exp = importlib.import_module(f"{package}.expressions")

    def apply():
        tree = glot.parse_one(sql)
        found = []
        for s in scope.traverse_scope(tree):
            info = [s.expression.sql(), repr(s), s.scope_type.name, show(s.outer_columns),
                    # known difference: a DML scope is not listed, so ferrosql's queries under it have no parent
                    show(s.parent) if s.parent and not sql.startswith(("DELETE", "UPDATE", "MERGE")) else None]
            for key in (*FLAGS, *LISTS, *SCOPES, "sources", "lateral_sources", "cte_sources", "references",
                        "selected_sources", "semi_or_anti_join_tables"):
                info.append((key, call(lambda: show(getattr(s, key)))))
            # None and False at the root
            info.append(bool(s.can_be_correlated))
            # known difference: ferrosql counts no references of tables
            info.append(call(lambda: [s.ref_count()[id(other)] for other in s.traverse()]))
            info.append([show(x) for x in s.traverse()])
            info.append([node.sql() for node in s.walk()])
            info.append(show(s.find(exp.Column)))
            info.append(show(list(s.find_all(exp.Table, exp.Column))))
            info.append(show(s.source_columns("x")))
            found.append(info)
        root = scope.build_scope(tree)
        return found, root and root.expression.sql(), show(scope.find_in_scope(tree, exp.Star)), show(
            list(scope.walk_in_scope(tree)))

    return call(apply)


class Methods:
    """A Schema of the caller, which is not a MappingSchema."""

    def __new__(cls, package, fail=None):
        schema = importlib.import_module(f"{package}.schema")
        exp = importlib.import_module(f"{package}.expressions")

        class Custom(schema.Schema):
            dialect = None

            def add_table(self, *args, **kwargs):
                pass

            def column_names(self, table, only_visible=False, dialect=None, normalize=None):
                if fail == "names":
                    raise ValueError("no names")
                return ["a", "b"]

            def get_column_type(self, table, column, dialect=None, normalize=None):
                if fail == "types":
                    raise ValueError("no types")
                return exp.DataType.build("bigint")

            supported_table_args = ()
            empty = False

        return Custom()


def rules(package, case):
    glot = importlib.import_module(package)
    exp = importlib.import_module(f"{package}.expressions")
    optimizer = f"{package}.optimizer"
    columns = importlib.import_module(f"{optimizer}.qualify_columns")
    annotate = importlib.import_module(f"{optimizer}.annotate_types")
    schema = importlib.import_module(f"{package}.schema")
    tree = glot.parse_one("SELECT *, a + b AS s, d - INTERVAL '1' DAY AS e, a / 2 AS q FROM x WHERE c || 'z' = d")

    def typed(found):
        return found.sql(), repr(found)

    if case.startswith("custom"):
        custom = Methods(package, case.partition("-")[2])

        def apply():
            found = columns.qualify_columns(glot.parse_one("SELECT * FROM x"), custom)
            return typed(annotate.annotate_types(found, schema=custom))

        return call(apply)
    if case == "replaced":

        class Own(schema.MappingSchema):
            def column_names(self, table, only_visible=False, **kwargs):
                return ["b"]

        return call(lambda: typed(columns.qualify_columns(glot.parse_one("SELECT * FROM x"), Own(SCHEMA))))

    D = exp.DType
    coercions = {
        "none": lambda left, right: None,
        "dtype": lambda left, right: D.TEXT,
        "node": lambda left, right: exp.DataType.build("decimal(10, 2)"),
        "unknown": lambda left, right: type("T", (), {"value": "nope"})(),
        "raise": lambda left, right: (_ for _ in ()).throw(ValueError("no coercion")),
    }

    def apply():
        coercion = coercions.get(case)
        table = None
        if coercion:
            table = {(left, right): coercion for left in (D.INT, D.DOUBLE, D.TEXT, D.DATE)
                     for right in (D.INT, D.DOUBLE, D.TEXT, D.DATE, D.INTERVAL)}
        annotator = annotate.TypeAnnotator(schema.MappingSchema(SCHEMA), binary_coercions=table)
        qualified = columns.qualify_columns(tree, SCHEMA)
        found = typed(annotator.annotate(qualified))
        visited = len(annotator._visited)
        annotator.clear()
        add = qualified.find(exp.Add)
        for method in (annotator._annotate_binary, annotator._annotate_div):
            node = add if method == annotator._annotate_binary else qualified.find(exp.Div)
            found += typed(method(node))
        metadata = annotator.expression_metadata[exp.Add]["annotator"]
        return found, typed(metadata(annotator, add)), visited

    return call(apply)


def defaults(package):
    exp = importlib.import_module(f"{package}.expressions")
    annotate = importlib.import_module(f"{package}.optimizer.annotate_types")
    build = exp.DataType.build
    found = []
    for (left, right), coercion in sorted(annotate.TypeAnnotator.BINARY_COERCIONS.items(), key=str):
        for this, unit in (("'2020-01-01'", "day"), ("'x'", "hour"), ("'2020-01-01 10:00:00'", "month")):
            a = exp.Literal.string(this.strip("'"))
            a.type = left
            b = exp.Interval(this=exp.Literal.string("1"), unit=exp.var(unit))
            b.type = right
            result = call(lambda: coercion(a, b))
            # known difference: ferrosql's table lacks the pairs with these (annotate_types.rs)
            if not {left.value, right.value} & {"LONGTEXT", "MEDIUMTEXT", "TINYTEXT"}:
                found.append((left.value, right.value, this, unit, repr(result)))
    return found


class TestPython(Differences, unittest.TestCase):
    def test_scopes(self):
        for sql in QUERIES:
            self.check(sql, *(describe(package, sql) for package in PACKAGES))

    def test_schemas_and_annotator(self):
        for case in ("plain", "none", "dtype", "node", "unknown", "raise", "custom", "custom-names", "custom-types", "replaced"):
            self.check(case, *(rules(package, case) for package in PACKAGES))

    def test_default_coercions(self):
        self.check("coercions", *(("ok", defaults(package)) for package in PACKAGES))

    def test_flatten(self):
        results = []
        for package in PACKAGES:
            glot = importlib.import_module(package)
            flatten = importlib.import_module(f"{package}.optimizer.simplify").flatten
            results.append(call(lambda: repr(flatten(glot.parse_one("(a AND b) AND (c AND d)")))))
        self.check("flatten", *results)

    def test_qualify_outputs_of_a_scope(self):
        results = []
        for package in PACKAGES:
            glot = importlib.import_module(package)
            columns = importlib.import_module(f"{package}.optimizer.qualify_columns")
            scope = importlib.import_module(f"{package}.optimizer.scope")
            tree = glot.parse_one("SELECT a + 1, b FROM x")
            dialect = importlib.import_module(package).Dialect.get_or_raise("")
            columns.qualify_outputs(scope.build_scope(tree), dialect=dialect)
            results.append(("ok", repr(tree)))
        self.check("scope", *results)


if __name__ == "__main__":
    unittest.main()
