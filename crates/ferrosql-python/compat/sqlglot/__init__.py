"""Stand-in for `sqlglot`, so that sqlglot's own tests run against ferrosql.

Everything ferrosql does not offer is a placeholder that fails as soon as it is used.
"""

import importlib.abc
import importlib.util
import sys
import types

from ferrosql import (
    ErrorLevel,
    Expression,
    ParseError,
    SqlglotError,
    TokenError,
    Tokenizer,
    TokenType,
    UnsupportedError,
    format_time,
    highlight_sql,
    parse_one,
    subsecond_precision,
    transpile,
)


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

errors = sys.modules["sqlglot.errors"] = _Module("sqlglot.errors")
for _name in ("ErrorLevel", "ParseError", "SqlglotError", "TokenError", "UnsupportedError"):
    setattr(errors, _name, globals()[_name])
errors.highlight_sql = highlight_sql
errors.ANSI_UNDERLINE, errors.ANSI_RESET = "\033[4m", "\033[0m"

time = sys.modules["sqlglot.time"] = _Module("sqlglot.time")
time.format_time, time.subsecond_precision = format_time, subsecond_precision

tokens = sys.modules["sqlglot.tokens"] = _Module("sqlglot.tokens")
tokens.Tokenizer, tokens.TokenType = Tokenizer, TokenType


def __getattr__(name):
    if name.startswith("__"):
        raise AttributeError(name)
    if name == "exp":
        return importlib.import_module("sqlglot.expressions")
    return _missing(f"sqlglot.{name}")
