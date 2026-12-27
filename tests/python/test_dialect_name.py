"""A user's dialect class is found by its name wherever a dialect string is accepted."""

import importlib

import pytest

from parity import ferrosql, sqlglot

SQL = "PICK a FROM t"
SPECS = ("picker", "picker, normalization_strategy=case_sensitive", "quacker", "drill", "pickr")


def _calls(lib):
    name = lib.__name__
    exp = lib.exp
    module = lambda path: importlib.import_module(f"{name}.{path}")
    schema, lineage = module("schema"), module("lineage")
    normalize = module("optimizer.normalize_identifiers").normalize_identifiers
    return {
        "get_or_raise": lambda s: lib.Dialect.get_or_raise(s).normalization_strategy.value,
        "parse_one": lambda s: lib.parse_one(SQL, read=s).sql(),
        "parse": lambda s: lib.parse(SQL, dialect=s)[0].sql(),
        "transpile": lambda s: lib.transpile(SQL, read=s, write=s),
        "sql": lambda s: lib.parse_one("SELECT a FROM t").sql(s),
        "tokenize": lambda s: [t.text for t in lib.tokenize(SQL, read=s)],
        "builders": lambda s: lib.select("x", dialect=s).from_("y", dialect=s).sql(),
        "to_table": lambda s: exp.to_table("x.y", dialect=s).sql(),
        "normalize": lambda s: normalize("Foo", dialect=s).sql(),
        "optimize": lambda s: module("optimizer").optimize(SQL, {"t": {"a": "int"}}, dialect=s).sql(),
        "schema": lambda s: schema.MappingSchema({"t": {"a": "int"}}, dialect=s).column_names("t"),
        "lineage": lambda s: lineage.lineage("a", SQL, dialect=s).name,
        "diff": lambda s: len(module("diff").diff(*[lib.parse_one(SQL, read=s) for _ in "ab"], dialect=s)),
        "execute": lambda s: module("executor").execute(SQL, tables={"t": [{"a": 1}]}, dialect=s).rows,
    }


def _outcomes(lib):
    # `Picker` derives from the base, `Quacker` from a built in, `Drill` takes a built in's name
    def custom():
        keywords = {**lib.Dialect.tokenizer_class.KEYWORDS, "PICK": lib.TokenType.SELECT}
        column = {lib.exp.Column: lambda self, e: f"<{e.name}>"}
        return {
            "Tokenizer": type("Tokenizer", (lib.Dialect.tokenizer_class,), {"KEYWORDS": keywords}),
            "Generator": type("Generator", (lib.Dialect.generator_class,), {"TRANSFORMS": column}),
        }

    type("Picker", (lib.Dialect,), custom())
    type("Drill", (lib.Dialect,), custom())
    type("Quacker", (type(lib.Dialect.get_or_raise("duckdb")),), {})

    found = {}
    for call, run in _calls(lib).items():
        for spec in SPECS:
            # ponytail: the core's executor takes a dialect's name, not its class's tokenizer
            if call == "execute" and spec != "quacker":
                continue
            try:
                found[call, spec] = run(spec)
            except Exception as error:  # noqa: BLE001
                found[call, spec] = type(error).__name__
    return found


def test_found_by_name_as_in_sqlglot():
    # The classes replace entries of the global registries, `drill` among them
    saved = [(lib.Dialect._classes, dict(lib.Dialect._classes)) for lib in (sqlglot, ferrosql)]
    try:
        assert _outcomes(ferrosql) == _outcomes(sqlglot)
        with pytest.raises(ValueError, match="Did you mean picker"):
            ferrosql.parse_one("SELECT 1", read="pickr")
    finally:
        for registry, before in saved:
            registry.clear()
            registry.update(before)


SETTINGS = (
    ("NORMALIZATION_STRATEGY", "UPPERCASE", "SELECT Foo FROM Bar"),
    ("NULL_ORDERING", "nulls_are_large", "SELECT a FROM t ORDER BY a"),
    ("NORMALIZE_FUNCTIONS", False, "SELECT myFunc(a) FROM t"),
    ("CONCAT_COALESCE", True, "SELECT CONCAT(a, b) FROM t"),
    ("INDEX_OFFSET", 1, "SELECT x[1] FROM t"),
    ("TYPED_DIVISION", True, "SELECT a / b FROM t"),
    ("SUPPORTS_NULL_TYPE", True, "SELECT NULL AS n"),
    ("IDENTIFIERS_CAN_START_WITH_DIGIT", True, "SELECT 1a FROM t"),
    ("NUMBERS_CAN_BE_UNDERSCORE_SEPARATED", True, "SELECT 1_000"),
)


@pytest.mark.parametrize("name,value,sql", SETTINGS)
def test_class_settings_as_in_sqlglot(name, value, sql):
    found = []
    for lib in (sqlglot, ferrosql):
        module = lambda path: importlib.import_module(f"{lib.__name__}.{path}")
        if name == "NORMALIZATION_STRATEGY":
            value = module("dialects.dialect").NormalizationStrategy(value)
        custom = type(f"Set_{name.lower()}", (lib.Dialect,), {name: value})
        schema = {"t": {"a": "int", "b": "int", "x": "array<int>", "1a": "int"}, "bar": {"foo": "int"}, "BAR": {"FOO": "int"}}
        results = []
        for dialect in (custom, custom.__name__.lower()):
            tree = lib.parse_one(sql, read=dialect)
            typed = module("optimizer.annotate_types").annotate_types(tree.copy(), dialect=dialect)
            results += [
                tree.sql(dialect),
                tree.sql("duckdb"),
                lib.parse_one(sql).sql(dialect),
                module("optimizer").optimize(tree, schema, dialect=dialect).sql(dialect),
                [projection.type.sql() for projection in typed.selects],
            ]
        found.append(results)
    assert found[1] == found[0]


def test_a_built_in_class_changed_between_calls_as_in_sqlglot(monkeypatch):
    found = []
    for lib in (sqlglot, ferrosql):
        dialects = importlib.import_module(f"{lib.__name__}.dialects")
        instance = dialects.Trino()
        results = []
        for owner in (None, instance, dialects.Trino, dialects.Presto, lib.Dialect):
            if owner:
                monkeypatch.setattr(owner, "INDEX_OFFSET", 5 + len(results), raising=False)
            for dialect in ("trino", "presto", "", instance):
                results.append(lib.parse_one("SELECT x[9]", read=dialect).sql("duckdb"))
        monkeypatch.undo()
        results.append(lib.parse_one("SELECT x[9]", read="trino").sql("duckdb"))
        found.append(results)
    assert found[1] == found[0]


@pytest.mark.parametrize(
    "body",
    [{"TIME_MAPPING": {"yyyy": "%Y"}}, {"PSEUDOCOLUMNS": {"ROWNUM"}}, {"NULL_ORDERING": "nulls_are_first"}],
)
def test_class_settings_the_core_cannot_change_are_refused(body):
    custom = type("Refused", (ferrosql.Dialect,), body)
    with pytest.raises(NotImplementedError, match=next(iter(body))):
        ferrosql.parse_one("SELECT 1", read=custom)


@pytest.mark.parametrize("body", [{"INDEX_OFFSET": 1}, {"Generator": None}])
def test_execute_refuses_what_it_would_ignore(body):
    if "Generator" in body:
        column = {ferrosql.exp.Column: lambda self, e: e.name}
        body = {"Generator": type("Generator", (ferrosql.Dialect.generator_class,), {"TRANSFORMS": column})}
    custom = type("Executing", (ferrosql.Dialect,), body)
    executor = importlib.import_module("ferrosql.executor")
    for dialect in (custom, "executing"):
        with pytest.raises(NotImplementedError, match="execute"):
            executor.execute("SELECT a FROM t", tables={"t": [{"a": 1}]}, dialect=dialect)


FAST_PATH_SCRIPTS = (
    pytest.param(
        """
import ferrosql
from ferrosql import exp
from ferrosql.dialects import Postgres
Postgres.Parser.FUNCTIONS["MYFUNC"] = lambda args: exp.func("CUSTOM_MYFUNC", *args)
assert ferrosql.parse_one("SELECT MYFUNC(a)", read="postgres").sql() == "SELECT CUSTOM_MYFUNC(a)"
""",
        id="mutate_parser_functions",
    ),
    pytest.param(
        """
import ferrosql
from ferrosql import exp
from ferrosql.dialects import Postgres
Postgres.Generator.TRANSFORMS[exp.Column] = lambda self, e: f"<{e.name}>"
assert ferrosql.transpile("SELECT a FROM t", write="postgres") == ["SELECT <a> FROM t"]
""",
        id="mutate_generator_transforms",
    ),
    pytest.param(
        """
import ferrosql
from ferrosql.dialects import Postgres
Postgres.Generator.select_sql = lambda self, e: "CUSTOM SELECT"
assert ferrosql.transpile("SELECT a FROM t", write="postgres") == ["CUSTOM SELECT"]
""",
        id="replace_generator_method",
    ),
    pytest.param(
        """
import ferrosql
from ferrosql.dialects import Dialect
Dialect.INDEX_OFFSET = 5
e1 = ferrosql.parse_one("SELECT x[9]")
e2 = ferrosql.parse_one("SELECT x[9]", read="")
assert e1.find(ferrosql.exp.Bracket).args.get("source_offset") == 5
assert e2.find(ferrosql.exp.Bracket).args.get("source_offset") == 5
assert e1.sql("duckdb") == "SELECT x[9]"
assert e2.sql("duckdb") == "SELECT x[9]"
""",
        id="mutate_base_dialect_flag",
    ),
    pytest.param(
        """
import ferrosql
from ferrosql.dialects import Dialect
class Custom(Dialect):
    class Generator(Dialect.generator_class):
        def select_sql(self, e):
            return "ALIASED"
Dialect.classes["custom_alias"] = Custom
assert ferrosql.transpile("SELECT 1", write="custom_alias") == ["ALIASED"]
""",
        id="assign_dialect_classes",
    ),
    pytest.param(
        """
import ferrosql
from ferrosql.dialects import Dialect, DuckDB
assert Dialect.get("duckdb") is DuckDB
assert "duckdb" in Dialect.classes
assert ferrosql.transpile("SELECT a FROM t", "duckdb", "databricks") == ["SELECT a FROM t"]
""",
        id="stock_builtin_lookup",
    ),
)


@pytest.mark.parametrize("script", FAST_PATH_SCRIPTS)
def test_fast_path_invalidation_in_fresh_process(script):
    import subprocess
    import sys

    run = subprocess.run([sys.executable, "-c", script], capture_output=True, text=True)
    assert run.returncode == 0, run.stderr
