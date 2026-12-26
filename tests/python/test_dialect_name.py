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
