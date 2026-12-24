"""MappingSchema called directly, against sqlglot."""

import importlib
import unittest

from parity import Differences, outcome

PACKAGES = ("sqlglot", "ferrosql")

FLAT = {"x": {"a": "INT", "b": "VARCHAR(10)"}, "Y": {"C": "STRUCT<d INT, e ARRAY<TEXT>>"}}
NESTED = {"db": {"x": {"a": "INT"}, "y": {"b": "TEXT"}}, "other": {"x": {"c": "DATE"}}}
DEEP = {"c": {"db": {"x": {"a": "INT"}}}, "c2": {"db": {"x": {"a": "TEXT"}}}}

# (constructor keyword arguments, [(method, args, kwargs), ...])
CASES = [
    ({}, [("empty",), ("depth",), ("supported_table_args",), ("column_names", "x"), ("get_udf_type", "f()"),
          ("add_table", "x"), ("add_table", "y", {"a": "int"}), ("empty",), ("depth",), ("column_names", "y")]),
    ({"schema": FLAT}, [
        ("column_names", "x"), ("column_names", "X"), ("column_names", "y"), ("column_names", "nope"),
        ("column_names", "db.x"), ("get_column_type", "x", "a"), ("get_column_type", "x", "B"),
        ("get_column_type", "y", "c"), ("get_column_type", "x", "nope"), ("get_column_type", "nope", "a"),
        ("has_column", "x", "a"), ("has_column", "x", "z"), ("has_column", "nope", "a"),
        ("add_table", "z", "a: int, b :text:x"), ("column_names", "z"), ("add_table", "w", "a"),
        ("add_table", "w", ["p ", " q"]), ("column_names", "w"), ("add_table", "v", 1), ("add_table", "x"),
        ("add_table", "x", {"n": "int"}), ("column_names", "x"), ("add_table", "db.t", {"a": "int"}),
        ("add_table", "Db.T", {"a": "int"}), ("add_table", "db.t", {"a": "int"}, {"match_depth": False}),
        ("supported_table_args",), ("add_table", "u", {"A": "int"}, {"normalize": False}),
        ("column_names", "u"), ("column_names", "x", {"dialect": "snowflake"}),
        ("has_column", "x", "a", {"normalize": False}), ("add_table", "q", {"a": "int(("}),
        ("get_column_type", "q", "a"),
    ]),
    ({"schema": NESTED}, [
        ("depth",), ("supported_table_args",), ("column_names", "db.x"), ("column_names", "other.x"),
        ("column_names", "y"), ("column_names", "x"), ("column_names", "c.db.x"), ("get_column_type", "x", "a"),
        ("has_column", "x", "a"), ("column_names", "db.nope"), ("add_table", "x", {"a": "int"}),
        ('add_table', '"x"', {"a": "int"}), ("add_table", "new.y", {"z": "int"}), ("column_names", "y"),
    ]),
    ({"schema": DEEP}, [
        ("depth",), ("supported_table_args",), ("column_names", "c.db.x"), ("column_names", "db.x"),
        ("column_names", "x"), ("get_column_type", "db.x", "a"),
    ]),
    ({"schema": {"a": {"b": {"c": {"d": {"e": "int"}}}}}}, [("supported_table_args",), ("column_names", "d")]),
    ({"schema": {"x": {}}}, []),
    ({"schema": {"db": {"x": {}}}}, []),
    ({"schema": {"x": {"a": "int"}, "y": 1}}, []),
    ({"schema": {"x": {"a": "int"}, "y": {"z": {"a": "int"}}}}, []),
    ({"schema": {"db": {"x": {"a": "int"}}, "y": {"a": "int"}}}, []),
    ({"schema": {"x": {"a": {"b": "int"}}, "y": {"a": "int"}}}, [("column_names", "a.x")]),
    ({"schema": {"X": {"A": "int"}}, "normalize": False}, [("column_names", "X"), ("column_names", "x")]),
    ({"schema": {"X": {"a": "int"}}, "dialect": "snowflake"}, [
        ("column_names", "x"), ("column_names", '"X"'), ("get_column_type", "X", "A"),
    ]),
    ({"schema": FLAT, "visible": {"x": {"b"}}}, [
        ("column_names", "x", {"only_visible": True}), ("column_names", "x"),
        ("column_names", "y", {"only_visible": True}), ("visible",),
    ]),
    ({"udf_mapping": {"f": "INT", "G": "TEXT"}}, [
        ("get_udf_type", "f()"), ("get_udf_type", "g(1)"), ("get_udf_type", "h()"), ("get_udf_type", "db.f()"),
        ("get_udf_type", "1 + 1"), ("get_udf_type", "a.b"), ("udf_mapping",),
    ]),
    ({"udf_mapping": {"db": {"f": "INT"}, "e": {"f": "TEXT"}}}, [
        ("get_udf_type", "db.f()"), ("get_udf_type", "e.f()"), ("get_udf_type", "f()"), ("get_udf_type", "x.f()"),
        ("get_udf_type", "c.db.f()"),
    ]),
    ({"udf_mapping": {"F": "INT"}, "normalize": False}, [("get_udf_type", "F()"), ("get_udf_type", "f()")]),
    ({"schema": {"x": {"a": "int"}, "t": {"b": "text"}}}, [
        ("add_table", "y", ["a"]), ("mapping",), ("find", "nope", False), ("find", "y"),
        ("get_column_type", "y", "a"), ("has_column", "y", "a"),
    ]),
    ({"schema": FLAT}, [("find", "x"), ("find", "nope"), ("mapping",), ("normalize",), ("visible",)]),
    ({"schema": NESTED}, [("find", "y"), ("find", "x"), ("find", "db.x"), ("find", "nope.x")]),
]

ERRORS = ("SchemaError", "ParseError", "ValueError")


def render(value):
    if isinstance(value, dict):
        return {key: render(v) for key, v in value.items()}
    if isinstance(value, set):
        return sorted(value)
    if isinstance(value, (list, tuple)):
        return [render(v) for v in value]
    return value if value is None or isinstance(value, (str, int, bool)) else repr(value)


def call(function):
    try:
        return "ok", render(function())
    except Exception as e:  # noqa: BLE001
        name = type(e).__name__
        return ("error", name, str(e)) if name in ERRORS else ("error", "other")


def run(package, kwargs, steps, table_nodes):
    schema = importlib.import_module(f"{package}.schema")
    exp = importlib.import_module(f"{package}.expressions")
    built = outcome(schema.MappingSchema, **kwargs)
    if built[0] == "error":
        return [call(lambda: schema.MappingSchema(**kwargs))]
    built, found = built[1], []
    for method, *args in steps:
        options = args.pop() if len(args) > 1 and isinstance(args[-1], dict) and method != "add_table" else {}
        if method == "add_table" and len(args) == 3:
            options = args.pop()
        if table_nodes and args and method != "get_udf_type":
            args = [exp.to_table(args[0]), *args[1:]]
            if method in ("get_column_type", "has_column"):
                args[1] = exp.column(args[1])
        elif table_nodes and method == "get_udf_type":
            args = [importlib.import_module(package).parse_one(args[0])]
        attribute = getattr(type(built), method, None)
        if callable(attribute):
            found.append((method, call(lambda: getattr(built, method)(*args, **options))))
        else:
            found.append((method, call(lambda: getattr(built, method))))
    return found


class TestSchema(Differences, unittest.TestCase):
    def test_methods(self):
        for table_nodes in (False, True):
            for kwargs, steps in CASES:
                expected, got = (run(package, kwargs, steps, table_nodes) for package in PACKAGES)
                for i, (a, b) in enumerate(zip(expected, got)):
                    if a[-1] != ("error", "other"):
                        self.check((table_nodes, kwargs, steps[i] if steps else None), ("ok", a), ("ok", b))
                self.check((table_nodes, kwargs, "count"), ("ok", len(expected)), ("ok", len(got)))


if __name__ == "__main__":
    unittest.main()
