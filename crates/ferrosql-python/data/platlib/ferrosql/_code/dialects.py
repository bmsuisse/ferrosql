"""`ferrosql.dialects`: one class per dialect of the Rust core, which does all the work.

A class or instance is, to the core, the string in `_spec`, plus what `_overrides` collects
from a subclass's `Tokenizer`, `Parser` and `Generator`. Overriding the JSON path tokenizer is
not ported.
"""

import sys
import types
from enum import Enum
from importlib.metadata import entry_points


class NormalizationStrategy(str, Enum):
    LOWERCASE = "LOWERCASE"
    UPPERCASE = "UPPERCASE"
    CASE_SENSITIVE = "CASE_SENSITIVE"
    CASE_INSENSITIVE = "CASE_INSENSITIVE"
    CASE_INSENSITIVE_UPPERCASE = "CASE_INSENSITIVE_UPPERCASE"
    CASE_INSENSITIVE_EXCEPT_TABLES = "CASE_INSENSITIVE_EXCEPT_TABLES"


class _TrackedDict(dict):
    """Notifies the Rust fast path when user code mutates a built-in dialect registry or table."""

    def _changed(self, key=None):
        if "_BUILTIN" in globals():
            _mark_custom_dialect()

    def __setitem__(self, key, value):
        self._changed(key)
        super().__setitem__(key, value)

    def __delitem__(self, key):
        self._changed(key)
        super().__delitem__(key)

    def update(self, *args, **kwargs):
        self._changed()
        super().update(*args, **kwargs)

    def setdefault(self, key, default=None):
        if key not in self:
            self._changed(key)
        return super().setdefault(key, default)

    def pop(self, *args):
        self._changed()
        return super().pop(*args)

    def popitem(self):
        self._changed()
        return super().popitem()

    def clear(self):
        self._changed()
        super().clear()

    def __ior__(self, other):
        self._changed()
        return super().__ior__(other)


class _Registry(_TrackedDict):
    """The dialects by name: only a name which the core knows changes what that name means."""

    def _changed(self, key=None):
        if "_BUILTIN" in globals():
            _mark_custom_dialect(key)


# The core prints a strategy as its Rust variant name
_STRATEGIES = {s.value.replace("_", ""): s for s in NormalizationStrategy}
_CLASSES = _Registry()
# Whether a class attribute was assigned after its class was made: until then built in classes set none
_assigned = False


def _value(kind, value):
    if kind == "tokens":
        return {getattr(sys.modules["ferrosql"].TokenType, name) for name in value}
    if kind == "names":
        return set(value)
    if kind == "dtypes":
        return {expressions.DType[name]: text for name, text in value.items()}
    if kind == "kinds":
        return tuple(getattr(expressions, name) for name in value)
    if kind == "kind_set":
        return {getattr(expressions, name) for name in value}
    return value


def _flags(dialect):
    """The class attributes set on a dialect instance or on one of its classes."""
    cls = dialect if isinstance(dialect, type) else type(dialect)
    if not _assigned and _BUILTIN.get(cls._spec) is cls:
        if dialect is cls or not any(map(str.isupper, vars(dialect))):
            return {}
    classes = cls.__mro__ if dialect is cls else (dialect, *cls.__mro__)
    found = {name: value for c in reversed(classes) for name, value in vars(c).items() if name.isupper()}
    # `_AliasFlag` on the base class only reads the core's value back: it overrides nothing
    found = {name: value for name, value in found.items() if not hasattr(value, "__get__")}
    if "NORMALIZATION_STRATEGY" in found and dialect is not cls:
        found["NORMALIZATION_STRATEGY"] = dialect.normalization_strategy
    # As `_Dialect.__new__`, which looks at the class's own name
    if cls not in _BUILTIN.values() and cls.__name__.lower() not in ("dialect", "bigquery", "snowflake"):
        found["INITCAP_SUPPORTS_CUSTOM_DELIMITERS"] = False
    # A value the core already has changes nothing
    return {
        name: value
        for name, value in found.items()
        if (core := expressions._class_attribute(cls._spec, name)) is None or _value(*core) != value
    }


def _user_classes(cls):
    """A class and what it mixes in, without ferrosql's own, in the order of its MRO."""
    own = (object, expressions._Generator, _BaseTokenizer)
    return [c for c in cls.__mro__ if c not in own and not vars(c).get("_builtin")]


def _generator_flags(dialect):
    """The `Generator` class attributes that user code set, a subclass's over its base's."""
    found = {}
    spec = dialect._spec or ""
    base = spec.partition(",")[0]
    for c in reversed(dialect.generator_class.__mro__):
        own = vars(c)
        if own.get("_builtin"):
            # What user code changed on a built in class reaches the dialects which have it from there,
            # as far as sqlglot's class of the dialect does not set it itself
            changed = {**_MAPPINGS.get(c, {}), **{n: own[n] for n in own.get("_patched", ()) if n in own}}
            changed = {
                n: v
                for n, v in changed.items()
                if not _unchanged(c._spec, n, v) and (c._spec == base or n not in _OWN.get(base, "").split())
            }
        else:
            changed = own
        found.update((n, v) for n, v in changed.items() if n.isupper() and n in _GENERATOR_NAMES)
    # sqlglot makes one per generation: what `__init__` sets holds for the built in methods too
    if any("__init__" in vars(c) for c in _user_classes(dialect.generator_class)):
        made = vars(dialect.generator_class())
        found.update((n, v) for n, v in made.items() if n.isupper() and n in _GENERATOR_NAMES)
    return {name: value for name, value in found.items() if not _unchanged(dialect._spec, name, value)}


def _unchanged(spec, name, value):
    """Whether a generator attribute has this value already, so that setting it changes nothing."""
    if expressions._generator_flag(spec or "", name) is not None:
        return _is_core(expressions._generator_flag, spec, name, value)
    return _is_core(expressions._class_attribute, spec, name, value) or _is_sqlglot(spec, "Generator", name, value)


def _is_core(lookup, spec, name, value):
    """Whether the core has this value already."""
    core = lookup(spec or "", name)
    return core is not None and _value(*core) == value


def _check(cls, name, value):
    """Raises for an override which ferrosql's parser or generator would not see."""
    if isinstance(cls, _GeneratorClass):
        if name not in _GENERATOR_NAMES or name.isupper() and (
            expressions._generator_flag(cls._spec or "", name) is not None or _unchanged(cls._spec, name, value)
        ):
            return
    # The core never makes a parser of the class, so its `__init__` never runs
    elif name != "__init__":
        if name not in _PARSER_NAMES:
            return
        if name.isupper() and (
            _is_core(expressions._class_attribute, cls._spec, name, value)
            or _is_sqlglot(cls._spec, "Parser", name, value)
        ):
            return
    raise NotImplementedError(f"{cls.__name__}.{name} is not ported: ferrosql would ignore it")


def _is_sqlglot(spec, kind, name, value):
    """Whether sqlglot's class of the dialect has this scalar already."""
    for key in ((spec or "", kind), ("", kind)):
        found = _SCALARS.get(key, {})
        if name in found:
            return type(value) is type(found[name]) and value == found[name]
    return False


def _attribute(cls, spec, name):
    """A class attribute that the core holds."""
    found = expressions._class_attribute(spec or "", name) if name.isupper() else None
    if found is None:
        raise AttributeError(f"type object '{cls.__name__}' has no attribute '{name}'")
    return _value(*found)


class _Class(type):
    """The metaclass of the parsers and generators: `_spec` names the dialect they belong to."""

    def __init__(cls, *args):
        super().__init__(*args)
        if "_BUILTIN" in globals():
            for c in _user_classes(cls):
                for name, value in vars(c).items():
                    _check(cls, name, value)

    def __getattr__(cls, name):
        return _attribute(cls, cls._spec, name)

    def __setattr__(cls, name, value):
        if "_BUILTIN" in globals():
            _check(cls, name, value)
            if vars(cls).get("_builtin"):
                _mark_custom_dialect()
            if isinstance(cls, _GeneratorClass):
                patched = vars(cls).get("_patched")
                if patched is None:
                    patched = set()
                    super().__setattr__("_patched", patched)
                patched.add(name)
        super().__setattr__(name, value)

    def __delattr__(cls, name):
        if "_BUILTIN" in globals():
            if vars(cls).get("_builtin"):
                _mark_custom_dialect()
            patched = vars(cls).get("_patched")
            if patched is not None:
                patched.discard(name)
        super().__delattr__(name)


class Parser(metaclass=_Class):
    _spec = ""
    _builtin = True
    # Only what users add: the core has sqlglot's own entries
    FUNCTIONS: dict = _TrackedDict()

    def __init__(self, **opts):
        self._opts, self.errors = opts, []

    def expression(self, instance, token=None, comments=None):
        """Validates a node; `errors` collects what the error level does not raise."""
        self.errors.extend(expressions._validate(instance, self._spec, **self._opts))
        return instance


# The mappings read so far from built in generators, which user code may change in place
_MAPPINGS = {}


class _GeneratorClass(_Class, type(expressions._Generator)):
    def __getattr__(cls, name):
        found = expressions._generator_flag(cls._spec or "", name) if name.isupper() else None
        if found is None:
            return _attribute(cls, cls._spec, name)
        if found[0] != "dtypes":
            return _value(*found)
        mappings = _MAPPINGS.setdefault(next(c for c in cls.__mro__ if vars(c).get("_builtin")), {})
        if name not in mappings:
            mappings[name] = _TrackedDict(_value(*found))
        return mappings[name]


# What sqlglot's `Generator.__init__` sets
_OPTIONS = frozenset(
    "pretty identify normalize normalize_functions pad _indent unsupported_level max_unsupported "
    "leading_comma max_text_width comments dialect".split()
)


class Generator(expressions._Generator, metaclass=_GeneratorClass):
    _spec = ""
    _builtin = True
    TRANSFORMS: dict = _TrackedDict()

    def __getattr__(self, name):
        if name.isupper():
            # `None` outside a generation, where the class says it
            if (found := self._flag(name)) is None:
                return getattr(type(self), name)
            # A copy: a change in place would be lost, so it raises
            return types.MappingProxyType(_value(*found)) if found[0] == "dtypes" else _value(*found)
        raise AttributeError(f"'{type(self).__name__}' object has no attribute '{name}'")

    def __setattr__(self, name, value):
        # sqlglot's options of one generation, and its methods: the core would not see them
        if name in _OPTIONS or name.endswith("_sql") and callable(value) and hasattr(Generator, name):
            raise NotImplementedError(f"setting {type(self).__name__}.{name} is not ported: ferrosql would ignore it")
        if name.isupper() and name in _GENERATOR_NAMES:
            # A flag the core does not read may be given the value it has
            if expressions._generator_flag(self._spec, name) is not None or not _unchanged(self._spec, name, value):
                self._set_flag(name, value)
        super().__setattr__(name, value)


def _method(name):
    def method(self, expression):
        return self._method_sql(name, expression)

    return method


# `<key>_sql` of every expression class, so that `super()` and `self` reach the core's methods
for _name, _found in vars(expressions).items():
    if isinstance(_found, type) and issubclass(_found, expressions.Expr):
        setattr(Generator, f"{_found.key}_sql", _method(_name))


def _subclass(base, name, spec):
    """The `Parser`, `Generator` or `Tokenizer` of a built in dialect."""
    members = {"_spec": spec, "_builtin": True, "__module__": __name__}
    if hasattr(base, "FUNCTIONS"):
        members["FUNCTIONS"] = _TrackedDict()
    if hasattr(base, "TRANSFORMS"):
        members["TRANSFORMS"] = _TrackedDict()
    return type(name, (base,), members)


def _tokenizer_new(cls, dialect=None):
    return _BaseTokenizer.__new__(cls, cls._spec, dialect, _tables(cls) or None)


def _tables(cls):
    """The class attributes that user subclasses of a tokenizer set, the nearest class winning."""
    # What comes after ferrosql's class in the MRO is shadowed by sqlglot's own attributes
    first = next(i for i, c in enumerate(cls.__mro__) if vars(c).get("_builtin"))
    return {
        name: value
        for c in reversed(cls.__mro__[:first])
        for name, value in vars(c).items()
        if name.isupper()
    }


class _TokenizerClass(type):
    def __getattr__(cls, name):
        found = _tokenizer_attribute(cls._spec, name) if name.isupper() else None
        if found is None:
            raise AttributeError(f"type object '{cls.__name__}' has no attribute '{name}'")
        return found

    def __setattr__(cls, name, value):
        if "_BUILTIN" in globals() and vars(cls).get("_builtin"):
            _mark_custom_dialect()
        super().__setattr__(name, value)

    def __delattr__(cls, name):
        if "_BUILTIN" in globals() and vars(cls).get("_builtin"):
            _mark_custom_dialect()
        super().__delattr__(name)


class Tokenizer(_BaseTokenizer, metaclass=_TokenizerClass):
    _spec = ""
    _builtin = True
    __new__ = _tokenizer_new

    # A Python function, so that replacing or patching it works as with sqlglot's
    def tokenize(self, sql):
        return super().tokenize(sql)


_TOKENIZE = Tokenizer.tokenize


# py: dialects/dialect.py::_Dialect._try_load
def _try_load(key):
    """Registers the dialect `key`: a built in one, else a plugin's entry point."""
    if key in _CLASSES:
        return
    if key in _BUILTIN:
        dict.__setitem__(_CLASSES, key, _BUILTIN[key])
        return
    try:
        found = entry_points()
        # Before Python 3.10 entry points are a dict
        if hasattr(found, "select"):
            plugins = found.select(group="sqlglot.dialects", name=key)
        else:
            plugins = [ep for ep in found.get("sqlglot.dialects", []) if ep.name == key]
        for plugin in plugins:
            loaded = plugin.load()
            if isinstance(loaded, type) and issubclass(loaded, Dialect):
                _CLASSES.setdefault(key, loaded)
                return
    except ImportError:
        pass


def _is_shipped(cls):
    return cls is Dialect or cls in _BUILTIN.values()


class _Dialect(type):
    _classes = _CLASSES

    def __eq__(cls, other):
        if cls is other:
            return True
        if isinstance(other, str):
            return cls is cls.get(other)
        return isinstance(other, Dialect) and cls is type(other)

    def __hash__(cls):
        return hash(cls.__name__.lower())

    def __getitem__(cls, key):
        _try_load(key)
        return _CLASSES[key]

    def __getattr__(cls, name):
        return _attribute(cls, cls._spec, name)

    def __setattr__(cls, name, value):
        global _assigned
        # `_flags` ignores descriptors
        if name.isupper() and not hasattr(value, "__get__"):
            _assigned = True
        if "_BUILTIN" in globals() and _is_shipped(cls):
            _mark_custom_dialect()
        super().__setattr__(name, value)

    def __delattr__(cls, name):
        if "_BUILTIN" in globals() and _is_shipped(cls):
            _mark_custom_dialect()
        super().__delattr__(name)

    def get(cls, key, default=None):
        _try_load(key)
        return _CLASSES.get(key, default)

    @property
    def classes(cls):
        for key in _BUILTIN:
            _try_load(key)
        return _CLASSES


class Dialect(metaclass=_Dialect):
    name = ""
    _spec = ""
    Parser = parser_class = Parser
    Generator = generator_class = Generator
    Tokenizer = tokenizer_class = Tokenizer

    def __getattr__(self, name):
        return _attribute(type(self), self._spec, name)

    @classmethod
    def _overrides(cls):
        """What the core dispatches to Python, or `None` if nothing is overridden."""
        parser, generator = cls.parser_class, cls.generator_class
        classes = [c for c in generator.__mro__ if issubclass(c, Generator)]
        patched = any(name.endswith("_sql") for c in classes for name in vars(c).get("_patched", ()))
        # The bases of ferrosql's own classes are its own too, and hold nothing the rest looks for
        own = "_builtin" in vars(generator) and "_builtin" in vars(cls.tokenizer_class)
        if (
            own
            and not patched
            and cls._spec != "athena"
            and not (parser.FUNCTIONS or generator.TRANSFORMS)
        ):
            return None
        # What user code defines or set, a mixin's too, where no class before it in the MRO has the name
        methods, mro = {}, generator.__mro__
        for at, c in enumerate(mro):
            own = vars(c)
            if c in (object, expressions._Generator):
                continue
            for name in own.get("_patched", ()) if own.get("_builtin") else own:
                if name.endswith("_sql") and name in own and not any(name in vars(first) for first in mro[:at]):
                    methods.setdefault(name[:-4], own[name])
        functions, transforms = parser.FUNCTIONS, generator.TRANSFORMS
        tables = _tables(cls.tokenizer_class)
        base = next(c for c in cls.tokenizer_class.__mro__ if vars(c).get("_builtin"))
        if tables and base._spec != cls._spec:
            raise NotImplementedError("a Tokenizer that does not derive from the dialect's is not ported")
        # Athena tokenizes through other tokenizers, which the core runs itself unless replaced
        tokenizer = cls.tokenizer_class
        if cls._spec != "athena" or tokenizer.tokenize is _TOKENIZE:
            tokenizer = None
        if not (tables or functions or transforms or methods or tokenizer):
            return None
        return tables, functions, generator, transforms, methods, tokenizer

    def __init_subclass__(cls, **kwargs):
        super().__init_subclass__(**kwargs)
        own = vars(cls)
        if "JSONPathTokenizer" in own and not vars(own["JSONPathTokenizer"]).get("_builtin"):
            raise NotImplementedError("overriding JSONPathTokenizer is not ported")
        # `Dialect.Parser` in the body wins over the base's, as in `_Dialect.__new__`
        for attribute, holder in (
            ("Tokenizer", "tokenizer_class"),
            ("Parser", "parser_class"),
            ("Generator", "generator_class"),
        ):
            if attribute in own:
                setattr(cls, holder, own[attribute])
        _CLASSES[cls.__name__.lower()] = cls

    def parser(self, **opts):
        return self.parser_class(**opts)

    def generator(self, **opts):
        return self.generator_class(**opts)

    def __init__(self, **kwargs):
        cls = type(self)
        self._spec, self.version, strategy, self.settings = _settings(
            cls._spec, kwargs, cls.SUPPORTED_SETTINGS
        )
        # The class's own strategy, unless the settings give one
        if kwargs.get("normalization_strategy") is None:
            strategy = next(
                (vars(c)["NORMALIZATION_STRATEGY"] for c in cls.__mro__ if "NORMALIZATION_STRATEGY" in vars(c)),
                strategy,
            )
        self.normalization_strategy = _STRATEGIES[str.upper(strategy).replace("_", "")]

    def __eq__(self, other):
        return type(self) == other

    def __hash__(self):
        return hash(type(self))

    @classmethod
    def get_or_raise(cls, dialect):
        """Look up a dialect in the global dialect registry and return it if it exists.

        Args:
            dialect: The target dialect. If this is a string, it can be optionally followed by
                additional key-value pairs that are separated by commas and are used to specify
                dialect settings, such as whether the dialect's identifiers are case-sensitive.

        Example:
            >>> from sqlglot.dialects.dialect import Dialect
            >>> dialect = Dialect.get_or_raise("duckdb")
            >>> dialect = Dialect.get_or_raise("mysql, normalization_strategy = case_sensitive")

        Returns:
            The corresponding Dialect instance.
        """
        if not dialect:
            return cls()
        if isinstance(dialect, _Dialect):
            return dialect()
        if isinstance(dialect, Dialect):
            return dialect
        if not isinstance(dialect, str):
            raise ValueError(f"Invalid dialect type for '{dialect}': '{type(dialect)}'.")
        name, kwargs = _split_spec(str.__str__(dialect))
        found = Dialect.get(name or "dialect")
        if found is None:
            _unknown_dialect(name, sorted({*_BUILTIN, *_CLASSES} - {"", "dialect"}))  # raises
        return found(**kwargs)

    def parse(self, sql, **opts):
        return _parse(sql, self, **opts)

    def parse_into(self, expression_type, sql, **opts):
        return _parse(sql, self, expression_type, **opts)

    def generate(self, expression, copy=True, **opts):
        return expression.sql(self, copy, **opts)

    def transpile(self, sql, **opts):
        return [s.sql(self, False, **opts) if s else "" for s in self.parse(sql)]

    def tokenize(self, sql):
        cls = type(self)
        if (
            self.tokenizer_class._builtin
            and self.tokenizer_class.tokenize is _TOKENIZE
            and not self.settings
            and self._spec == cls._spec
            and self._spec != "athena"
            and _BUILTIN.get(cls._spec) is cls
            and (found := _fast_tokenize(sql, self._spec)) is not None
        ):
            return found
        return self.tokenizer_class(dialect=self).tokenize(sql)


def _module(name, **members):
    """Adds `ferrosql.<name>`, which the compat shim offers as `sqlglot.<name>`."""
    module = sys.modules.setdefault(f"ferrosql.{name}", types.ModuleType(f"ferrosql.{name}"))
    vars(module).update(members)


_CLASSES[""] = _CLASSES["dialect"] = Dialect
def _registered(spec):
    """The instance a spec names, or `None` where the core knows the name itself."""
    # A plain name needs no parsing
    if (found := _CLASSES.get(spec)) is not None and found is _BUILTIN.get(spec):
        return None
    name = _split_spec(spec)[0]
    if name in _BUILTIN and Dialect.get(name) is _BUILTIN[name]:
        return None
    return Dialect.get_or_raise(spec)


_module("parsers")
_module("parsers.base")
for _name, _class_name in _dialects():
    if not _name:
        continue
    _members = {"name": _name, "_spec": _name, "__module__": __name__}
    for _attr, _base in (("Parser", Parser), ("Generator", Generator), ("Tokenizer", Tokenizer)):
        _members[_attr] = _subclass(_base, f"{_class_name}{_attr}", _name)
    _members["tokenizer_class"] = _members["Tokenizer"]
    globals()[_class_name] = type(_class_name, (Dialect,), _members)
    _module(f"parsers.{_name}", **{f"{_class_name}Parser": _members["Parser"]})

# As in sqlglot, the registry starts with the base class alone and fills as dialects are asked for
_BUILTIN = dict(_CLASSES)
dict.clear(_CLASSES)
dict.__setitem__(_CLASSES, "", Dialect)

Dialects = Enum(
    "Dialects",
    [(class_name.upper(), name) for name, class_name in _dialects()],
    type=str,
    module=__name__,
)
