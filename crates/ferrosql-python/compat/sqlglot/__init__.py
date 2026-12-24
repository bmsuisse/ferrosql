"""Stand-in for `sqlglot`, so that sqlglot's own tests run against ferrosql.

Everything ferrosql does not offer is a placeholder that fails as soon as it is used.
"""

import importlib.abc
import importlib.util
import logging
import sys
import types

import ferrosql
from ferrosql import (
    Dialect,
    Dialects,
    ErrorLevel,
    ParseError,
    SqlglotError,
    TokenError,
    Tokenizer,
    TokenType,
    UnsupportedError,
    parse,
    parse_one,
    transpile,
)

expressions = exp = ferrosql.expressions
Expr, Expression = exp.Expr, exp.Expression

# The names `sqlglot` gives the builders of `sqlglot.expressions`
_ALIASES = {"alias": "alias_", "table": "table_"}


class _Missing(type):
    def __getattr__(cls, name):
        if name.startswith("__"):
            raise AttributeError(name)
        return _missing(f"{cls.__name__}.{name}")

    def __bool__(cls):
        raise NotImplementedError(cls.__name__)


def _missing(name):
    # An Exception subclass, so `assertRaises(Missing)` and `except Missing` stay valid.
    def refuse(self, *args, **kwargs):
        raise NotImplementedError(name)

    return _Missing(name, (Exception,), {"__init__": refuse})


class _Module(types.ModuleType):
    __path__: list = []

    def __getattr__(self, name):
        if name.startswith("__"):
            raise AttributeError(name)
        value = _missing(f"{self.__name__}.{name}")
        setattr(self, name, value)
        return value


class _Finder(importlib.abc.MetaPathFinder, importlib.abc.Loader):
    def find_spec(self, name, path=None, target=None):
        if name.startswith("sqlglot."):
            return importlib.util.spec_from_loader(name, self, is_package=True)

    def create_module(self, spec):
        return _Module(spec.name)

    def exec_module(self, module):
        pass


sys.meta_path.insert(0, _Finder())


def _module(name, **members):
    module = sys.modules[f"sqlglot.{name}"] = _Module(f"sqlglot.{name}")
    vars(module).update(members)
    parent, _, child = name.rpartition(".")
    setattr(sys.modules[f"sqlglot.{parent}" if parent else "sqlglot"], child, module)
    return module


sys.modules["sqlglot.expressions"] = sys.modules["sqlglot.expressions.core"] = exp
exp.core = exp

_module(
    "errors",
    **{name: getattr(ferrosql, name) for name in (
        "ErrorLevel", "ExecuteError", "OptimizeError", "ParseError", "SchemaError",
        "SqlglotError", "TokenError", "UnsupportedError", "highlight_sql",
    )},
    ANSI_UNDERLINE="\033[4m",
    ANSI_RESET="\033[0m",
)
_module("time", format_time=ferrosql.format_time, subsecond_precision=ferrosql.subsecond_precision)
_module("anonymize", anonymize=ferrosql.anonymize, render=ferrosql.render)
_module("tokens", Tokenizer=Tokenizer, TokenType=TokenType)

# The core logs through `ferrosql.parser.logger`, which tests patch as `sqlglot.parser.logger`
ferrosql.parser = _module("parser", logger=ferrosql.parser.logger, Parser=Dialect.Parser)
ferrosql.generator = _module(
    "generator", logger=ferrosql.generator.logger, Generator=Dialect.Generator
)
Parser, Generator = Dialect.Parser, Dialect.Generator


def _alias(name, source):
    """`sqlglot.<name>`, with what `ferrosql.<name>` has."""
    members = vars(sys.modules[f"ferrosql.{source}"])
    return _module(name, **{k: v for k, v in members.items() if not k.startswith("__")})


for _name in ("serde", "jsonpath", "diff", "helper", "schema"):
    _alias(_name, _name)
_module("optimizer")
for _name in ("annotate_types", "simplify", "normalize", "normalize_identifiers", "optimize_joins"):
    _module(f"optimizer.{_name}", **{
        k: v
        for k, v in vars(sys.modules[f"ferrosql.optimizer.{_name}"]).items()
        if not k.startswith("__")
    })

dialects = _module("dialects", **{k: v for k, v in vars(ferrosql.dialects).items() if k[0] != "_"})
_module("dialects.dialect", Dialect=Dialect, Dialects=Dialects,
        NormalizationStrategy=ferrosql.dialects.NormalizationStrategy)
for _value in list(vars(ferrosql.dialects).values()):
    if isinstance(_value, type) and issubclass(_value, Dialect) and _value is not Dialect:
        _module(f"dialects.{_value.name}", **{_value.__name__: _value})


def tokenize(sql, read=None, dialect=None):
    return Dialect.get_or_raise(read or dialect).tokenize(sql)


def __getattr__(name):
    if name.startswith("__"):
        raise AttributeError(name)
    if hasattr(exp, _ALIASES.get(name, name)):
        return getattr(exp, _ALIASES.get(name, name))
    return _missing(f"sqlglot.{name}")
