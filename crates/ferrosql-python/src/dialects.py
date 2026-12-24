"""`ferrosql.dialects`: one class per dialect of the Rust core, which does all the work.

A class or instance is, to the core, the string in `_spec`, plus what `_overrides` collects
from a subclass's `Parser` and `Generator`. A subclass that overrides the tokenizer has no
`_spec`: that is not ported, so using it fails.
"""

from enum import Enum


class NormalizationStrategy(str, Enum):
    LOWERCASE = "LOWERCASE"
    UPPERCASE = "UPPERCASE"
    CASE_SENSITIVE = "CASE_SENSITIVE"
    CASE_INSENSITIVE = "CASE_INSENSITIVE"
    CASE_INSENSITIVE_UPPERCASE = "CASE_INSENSITIVE_UPPERCASE"
    CASE_INSENSITIVE_EXCEPT_TABLES = "CASE_INSENSITIVE_EXCEPT_TABLES"


# The core prints a strategy as its Rust variant name
_STRATEGIES = {s.value.replace("_", ""): s for s in NormalizationStrategy}
_CLASSES = {}
_UNPORTED_OVERRIDES = {"Tokenizer", "JSONPathTokenizer"}


class Parser:
    FUNCTIONS: dict = {}


class Generator(expressions._Generator):
    TRANSFORMS: dict = {}


class _Dialect(type):
    def __eq__(cls, other):
        if cls is other:
            return True
        if isinstance(other, str):
            return cls is cls.get(other)
        return isinstance(other, Dialect) and cls is type(other)

    def __hash__(cls):
        return hash(cls.__name__.lower())

    def __getitem__(cls, key):
        return _CLASSES[key]

    def get(cls, key, default=None):
        return _CLASSES.get(key, default)


class Dialect(metaclass=_Dialect):
    name = ""
    _spec = ""
    Parser = Parser
    Generator = Generator

    @classmethod
    def _overrides(cls):
        """What the core dispatches to Python, or `None` for a dialect of its own."""
        parser, generator = cls.Parser, cls.Generator
        if parser is Parser and generator is Generator:
            return None
        classes = [c for c in generator.__mro__ if issubclass(c, Generator) and c is not Generator]
        methods = {
            name[:-4]: value
            for c in reversed(classes)
            for name, value in vars(c).items()
            if name.endswith("_sql")
        }
        return parser.FUNCTIONS, generator, generator.TRANSFORMS, methods

    def __init_subclass__(cls, **kwargs):
        super().__init_subclass__(**kwargs)
        if _UNPORTED_OVERRIDES & vars(cls).keys():
            cls._spec = None
        _CLASSES[cls.__name__.lower()] = cls

    def __init__(self, **kwargs):
        if kwargs:
            settings = (f"{key}={getattr(value, 'value', value)}" for key, value in kwargs.items())
            self._spec = ", ".join([self.name, *settings])
        self.version, strategy = _settings(self)
        self.normalization_strategy = _STRATEGIES[strategy.upper()]

    def __eq__(self, other):
        return type(self) == other

    def __hash__(self):
        return hash(type(self))

    @classmethod
    def get_or_raise(cls, dialect):
        if not dialect:
            return cls()
        if isinstance(dialect, _Dialect):
            return dialect()
        if isinstance(dialect, Dialect):
            return dialect
        if not isinstance(dialect, str):
            raise ValueError(f"Invalid dialect type for '{dialect}': '{type(dialect)}'.")
        spec = str.__str__(dialect)
        _settings(spec)
        result = _CLASSES[spec.split(",")[0].strip() or "dialect"]()
        result._spec = spec
        result.version, strategy = _settings(spec)
        result.normalization_strategy = _STRATEGIES[strategy.upper()]
        return result

    def parse(self, sql, **opts):
        return _parse(sql, self, **opts)

    def parse_into(self, expression_type, sql, **opts):
        return _parse(sql, self, expression_type, **opts)

    def generate(self, expression, copy=True, **opts):
        return expression.sql(self, copy, **opts)

    def transpile(self, sql, **opts):
        return [s.sql(self, False, **opts) if s else "" for s in self.parse(sql)]

    def tokenize(self, sql):
        return Tokenizer(self).tokenize(sql)


_CLASSES[""] = _CLASSES["dialect"] = Dialect
for _name, _class_name in _dialects():
    if _name:
        globals()[_class_name] = _CLASSES[_name] = type(
            _class_name, (Dialect,), {"name": _name, "_spec": _name}
        )

Dialects = Enum(
    "Dialects",
    [(class_name.upper(), name) for name, class_name in _dialects()],
    type=str,
    module=__name__,
)
