"""sqlglot's names over the Rust port. Behaviour lives in the extension; this is glue."""

from enum import Enum

from ._ferrosql_core import (
    Expression,
    ParseError,
    SqlglotError,
    TokenError,
    UnsupportedError,
    parse_one,
    transpile,
)
from ._ferrosql_core import Generator as _Generator


class ErrorLevel(str, Enum):
    IGNORE = "IGNORE"
    WARN = "WARN"
    RAISE = "RAISE"
    IMMEDIATE = "IMMEDIATE"


class Parser:
    FUNCTIONS: dict = {}


class Generator(_Generator):
    TRANSFORMS: dict = {}


class Dialect:
    """Subclass it, `Parser` or `Generator` to override. `name` picks the built in dialect."""

    name = ""
    Parser = Parser
    Generator = Generator

    @classmethod
    def _overrides(cls):
        """The dicts the extension dispatches on."""
        classes = [c for c in cls.Generator.__mro__ if issubclass(c, Generator) and c is not Generator]
        methods = {
            name[:-4]: value
            for c in reversed(classes)
            for name, value in vars(c).items()
            if name.endswith("_sql")
        }
        return cls.name, cls.Parser.FUNCTIONS, cls.Generator, cls.Generator.TRANSFORMS, methods
