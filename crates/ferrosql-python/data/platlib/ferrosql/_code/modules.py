"""`ferrosql.serde`, `jsonpath`, `diff` and `helper`, over the functions of `ferrosql.expressions`."""

import enum
import functools
import inspect
import logging
import sys
import threading
import typing as t
import types
from dataclasses import dataclass
from importlib.machinery import ModuleSpec

exp = _parent.expressions


def _module(name, *functions, **members):
    """Adds `ferrosql.<name>`, and its parents."""
    full = f"ferrosql.{name}"
    module = sys.modules.get(full)
    if module is None:
        module = sys.modules[full] = types.ModuleType(full)
    parent, _, child = full.rpartition(".")
    if parent != "ferrosql" and parent not in sys.modules:
        _module(parent.removeprefix("ferrosql."))
    setattr(sys.modules.get(parent, ferrosql), child, module)
    vars(module).update({f.__name__: f for f in functions}, **members)
    return module


ferrosql = _parent


def _export(**members):
    """Puts names on the package: its `from .ferrosql import *` takes only `__all__`."""
    ferrosql.__all__ += [name for name in members if name not in ferrosql.__all__]
    vars(ferrosql).update(members)


class _Main:
    """Finds `ferrosql.__main__` for `python -m ferrosql`: the package has no Python files of its own."""

    @classmethod
    def find_spec(cls, name, path=None, target=None):
        return ModuleSpec(name, cls) if name == "ferrosql.__main__" else None

    @staticmethod
    def get_code(name):
        return compile(ferrosql._main, name, "exec")

    @staticmethod
    def create_module(spec):
        return None

    @classmethod
    def exec_module(cls, module):
        exec(cls.get_code(module.__name__), module.__dict__)


sys.meta_path.append(_Main)

# The builders `sqlglot` re-exports from `sqlglot.expressions`
_BUILDERS = (
    "alias_ and_ case cast column condition delete except_ find_tables from_ func insert intersect "
    "maybe_parse merge not_ or_ select subquery table_ to_column to_identifier to_table union"
)
_EXPRESSION_MODULES = (
    "aggregate array builders constraints core datatypes ddl dml functions json math properties query "
    "string temporal"
)
# What sqlglot's modules import from each other, so is reachable through them too
_REEXPORTS = {
    "expressions": "ErrorLevel ParseError Token TokenError",
    "generator": "ErrorLevel Generator TokenType UnsupportedError apply_index_offset csv exp format_time "
    "maybe_parse name_sequence seq_get",
    "parser": "ErrorLevel ParseError Parser Token TokenError TokenType Tokenizer TrieResult exp format_time "
    "highlight_sql in_trie new_trie seq_get walk_in_scope",
    "jsonpath": "ParseError Token TokenType Tokenizer exp",
    "optimizer.scope": "OptimizeError exp find_new_name seq_get",
    "schema": "Dialect SchemaError TrieResult dict_depth exp in_trie new_trie",
    "tokens": "new_trie",
    "time": "TrieResult in_trie new_trie",
    "dialects.dialect": "Generator ParseError Parser Token TokenError TokenType Tokenizer exp find_all_in_scope "
    "find_new_name flatten format_time is_int new_trie seq_get subsecond_precision",
    "parsers.base": "TokenType exp parser",
    "lineage": "SqlglotError exp maybe_parse",
}


# py: dialects/dialect.py::approx_count_distinct_sql
def approx_count_distinct_sql(self, expression):
    return self.func("APPROX_COUNT_DISTINCT", expression.this)


# py: dialects/dialect.py::if_sql
def if_sql(name="IF", false_value=None):
    return lambda self, expression: self.func(
        name, expression.this, expression.args.get("true"), expression.args.get("false") or false_value
    )


# py: dialects/dialect.py::arg_max_or_min_no_count
def arg_max_or_min_no_count(name):
    return lambda self, expression: self.func(name, expression.this, expression.expression)


# py: dialects/dialect.py::no_ilike_sql
def no_ilike_sql(self, expression):
    this, pattern = exp.Lower(this=expression.this), exp.Lower(this=expression.expression)
    return self.like_sql(exp.Like(this=this, expression=pattern, negate=expression.args.get("negate")))


# py: dialects/dialect.py::no_paren_current_date_sql
def no_paren_current_date_sql(self, expression):
    zone = self.sql(expression, "this")
    return f"CURRENT_DATE AT TIME ZONE {zone}" if zone else "CURRENT_DATE"


# py: dialects/dialect.py::no_recursive_cte_sql
def no_recursive_cte_sql(self, expression):
    if expression.args.get("recursive"):
        self.unsupported("Recursive CTEs are unsupported")
        expression.set("recursive", False)
    return self.with_sql(expression)


# py: dialects/dialect.py::no_tablesample_sql
def no_tablesample_sql(self, expression):
    self.unsupported('TABLESAMPLE unsupported')
    return self.sql(expression.this)


# py: dialects/dialect.py::no_pivot_sql
def no_pivot_sql(self, expression):
    self.unsupported('PIVOT unsupported')
    return ""


# py: dialects/dialect.py::no_trycast_sql
def no_trycast_sql(self, expression):
    self.unsupported('TRY_CAST is unsupported. CAST may not return NULL on conversion failure.')
    return self.cast_sql(expression)


# py: dialects/dialect.py::no_comment_column_constraint_sql
def no_comment_column_constraint_sql(self, expression):
    self.unsupported('CommentColumnConstraint unsupported')
    return ""


# py: dialects/dialect.py::no_map_from_entries_sql
def no_map_from_entries_sql(self, expression):
    self.unsupported('MAP_FROM_ENTRIES unsupported')
    return ""


# py: dialects/dialect.py::struct_extract_sql
def struct_extract_sql(self, expression):
    return f"{self.sql(expression, 'this')}.{self.sql(exp.to_identifier(expression.expression.name))}"


# py: dialects/dialect.py::any_value_to_max_sql
def any_value_to_max_sql(self, expression):
    return self.func("MAX", expression.this)


# py: dialects/dialect.py::left_to_substring_sql
def left_to_substring_sql(self, expression):
    return self.sql(exp.Substring(this=expression.this, start=exp.Literal.number(1), length=expression.expression))


# py: dialects/dialect.py::right_to_substring_sql
def right_to_substring_sql(self, expression):
    start = exp.Length(this=expression.this) - exp.paren(expression.expression - 1)
    return self.sql(exp.Substring(this=expression.this, start=start))


# py: dialects/dialect.py::datestrtodate_sql
def datestrtodate_sql(self, expression):
    return self.sql(exp.cast(expression.this, exp.DType.DATE))


# py: dialects/dialect.py::min_or_least
def min_or_least(self, expression):
    return rename_func("LEAST" if expression.expressions else "MIN")(self, expression)


# py: dialects/dialect.py::max_or_greatest
def max_or_greatest(self, expression):
    return rename_func("GREATEST" if expression.expressions else "MAX")(self, expression)


# py: dialects/dialect.py::concat_ws_to_dpipe_sql
def concat_ws_to_dpipe_sql(self, expression):
    delim, *rest = expression.expressions
    joined = functools.reduce(lambda x, y: exp.DPipe(this=x, expression=exp.DPipe(this=delim, expression=y)), rest)
    return self.sql(joined)


# py: dialects/dialect.py::regexp_replace_sql
def regexp_replace_sql(self, expression):
    replacement = expression.args.get("replacement") or exp.Literal.string("")
    return self.func("REGEXP_REPLACE", expression.this, expression.expression, replacement)


# py: dialects/dialect.py::sha256_sql
def sha256_sql(self, expression):
    return self.func(f"SHA{expression.text('length') or '256'}", expression.this)


# py: dialects/dialect.py::sha2_digest_sql
def sha2_digest_sql(self, expression):
    return sha256_sql(self, expression)


# py: dialects/dialect.py::timestampdiff_sql
def timestampdiff_sql(self, expression):
    return self.func("TIMESTAMPDIFF", expression.unit, expression.expression, expression.this)


# py: dialects/dialect.py::length_or_char_length_sql
def length_or_char_length_sql(self, expression):
    return self.func("LENGTH" if expression.args.get("binary") else "CHAR_LENGTH", expression.this)


# py: dialects/dialect.py::to_number_with_nls_param
def to_number_with_nls_param(self, expression):
    return self.func("TO_NUMBER", expression.this, expression.args.get("format"), expression.args.get("nlsparam"))


# py: dialects/dialect.py::binary_from_function
def binary_from_function(expr_type):
    return lambda args: expr_type(this=exp.seq_get(args, 0), expression=exp.seq_get(args, 1))


# py: dialects/dialect.py::build_timestamp_trunc
def build_timestamp_trunc(args):
    return exp.TimestampTrunc(this=exp.seq_get(args, 1), unit=exp.seq_get(args, 0), zone=exp.seq_get(args, 2))


# py: dialects/dialect.py::build_dayofweek_zero_based
def build_dayofweek_zero_based(args):
    return exp.DayOfWeek(this=exp.seq_get(args, 0), zero_based=True)


# py: dialects/dialect.py::build_replace_with_optional_replacement
def build_replace_with_optional_replacement(args):
    replacement = exp.seq_get(args, 2) or exp.Literal.string("")
    return exp.Replace(this=exp.seq_get(args, 0), expression=exp.seq_get(args, 1), replacement=replacement)


# py: dialects/dialect.py::week_offset_to_dow
def week_offset_to_dow(offset):
    return offset % 7 + 1


# py: dialects/dialect.py::is_parse_json
def is_parse_json(expression):
    return isinstance(expression, exp.ParseJSON) or (isinstance(expression, exp.Cast) and expression.is_type("json"))


_DIALECT_HELPERS = (
    approx_count_distinct_sql,
    if_sql,
    arg_max_or_min_no_count,
    no_ilike_sql,
    no_paren_current_date_sql,
    no_recursive_cte_sql,
    no_tablesample_sql,
    no_pivot_sql,
    no_trycast_sql,
    no_comment_column_constraint_sql,
    no_map_from_entries_sql,
    struct_extract_sql,
    any_value_to_max_sql,
    left_to_substring_sql,
    right_to_substring_sql,
    datestrtodate_sql,
    min_or_least,
    max_or_greatest,
    concat_ws_to_dpipe_sql,
    regexp_replace_sql,
    sha256_sql,
    sha2_digest_sql,
    timestampdiff_sql,
    length_or_char_length_sql,
    to_number_with_nls_param,
    binary_from_function,
    build_timestamp_trunc,
    build_dayofweek_zero_based,
    build_replace_with_optional_replacement,
    week_offset_to_dow,
    is_parse_json,
)

# py: dialects/dialect.py::UNESCAPED_SEQUENCES
_UNESCAPED_SEQUENCES = {
    "\\a": "\a",
    "\\b": "\b",
    "\\f": "\f",
    "\\n": "\n",
    "\\r": "\r",
    "\\t": "\t",
    "\\v": "\v",
    "\\\\": "\\",
}


# py: dialects/dialect.py::rename_func
def rename_func(name):
    """A generator method which writes a node as the function `name` of its args."""
    return lambda self, expression: self.func(name, *exp.flatten(expression.args.values()))


# The sqlglot release that is ported, `release` of upstream.json
_SQLGLOT_VERSION = "30.41.0"
_INSTALLING = threading.Lock()


class _Sqlglot(types.ModuleType):
    """The module `sqlglot` after `install_as_sqlglot`: `ferrosql` under that name."""

    __path__ = []  # only what is in `sys.modules` can be imported below it
    __version__ = _SQLGLOT_VERSION
    __version_tuple__ = tuple(map(int, _SQLGLOT_VERSION.split(".")))

    # The package, not the extension module that `ferrosql` is here
    def __getattr__(self, name):
        return getattr(sys.modules["ferrosql"], name)

    # Settings such as `sqlglot.pretty` are read by the core from the package
    def __setattr__(self, name, value):
        setattr(sys.modules["ferrosql"], name, value)

    def __delattr__(self, name):
        delattr(sys.modules["ferrosql"], name)

    def __dir__(self):
        return dir(sys.modules["ferrosql"])


def install_as_sqlglot():
    """Makes `import sqlglot` and `sqlglot.*` give ferrosql's modules.

    Call it before anything imports sqlglot, as at the start of a program. Packages which use
    private names of sqlglot or subclass its parser do not work: see the book.

    Raises:
        ImportError: sqlglot is imported already, whose classes would not mix with ferrosql's.
    """
    with _INSTALLING:
        found = sys.modules.get("sqlglot")
        if isinstance(found, _Sqlglot):
            return
        if found is not None:
            raise ImportError("sqlglot is imported already: call ferrosql.install_as_sqlglot() before that")
        root = _Sqlglot("sqlglot")
        root.__dict__["__spec__"] = ModuleSpec("sqlglot", None, is_package=True)
        for name, module in list(sys.modules.items()):
            package, _, path = name.partition(".")
            if package == "ferrosql" and path and not path.startswith(("_", "ferrosql")):
                # `find_spec` refuses a module without one
                if module.__spec__ is None:
                    module.__spec__ = ModuleSpec(name, None)
                sys.modules[f"sqlglot.{path}"] = module
        # sqlglot's home of `Resolver`; not a `ferrosql` module, each of which has a type stub
        resolver = sys.modules["ferrosql.optimizer.qualify_columns"]
        sys.modules["sqlglot.optimizer.resolver"] = sys.modules["ferrosql.optimizer"].resolver = resolver
        # Last: another thread which finds `sqlglot` imports from it at once
        sys.modules["sqlglot"] = root


# Import paths of sqlglot. Called once the whole package exists.
def _aliases():
    errors = "ErrorLevel SqlglotError ParseError TokenError UnsupportedError OptimizeError SchemaError ExecuteError highlight_sql"
    _module("errors", **{name: getattr(ferrosql, name) for name in errors.split()})
    _module("tokens", **{name: getattr(ferrosql, name) for name in ("Token", "Tokenizer", "TokenType")})
    _module("time", ferrosql.format_time, ferrosql.subsecond_precision)
    dialects = ferrosql.dialects
    for name, class_name in ferrosql._dialects():
        if name:
            _module(f"dialects.{name}", **{class_name: getattr(dialects, class_name)})
    _module(
        "dialects.dialect",
        rename_func,
        *_DIALECT_HELPERS,
        Dialect=dialects.Dialect,
        Dialects=dialects.Dialects,
        NormalizationStrategy=dialects.NormalizationStrategy,
        DialectType=t.Union[str, dialects.Dialect, t.Type[dialects.Dialect], None],
        UNESCAPED_SEQUENCES=types.MappingProxyType(_UNESCAPED_SEQUENCES),
    )
    # Type aliases of sqlglot's annotations
    exp.ExpOrStr = t.Union[str, exp.Expr]
    exp.IntoType = t.Union[str, t.Type[exp.Expr], t.Collection[t.Union[str, t.Type[exp.Expr]]]]
    exp.DATA_TYPE = t.Union[str, exp.Identifier, exp.Dot, exp.DataType, exp.DType]
    exp.UNWRAPPED_QUERIES = (exp.Select, exp.SetOperation)
    # `dialects.py` made these, without their parent attributes
    for name in sorted(n for n in sys.modules if n.startswith("ferrosql.parsers")):
        _module(name.removeprefix("ferrosql."))

    # All of sqlglot's `expressions.<name>` are the one flat module here
    sys.modules["ferrosql.exp"] = exp
    for name in _EXPRESSION_MODULES.split():
        sys.modules[f"ferrosql.expressions.{name}"] = exp
        # `array` is already the builder of that name, as in sqlglot
        vars(exp).setdefault(name, exp)

    schema = sys.modules["ferrosql.schema"]
    builders = {name.removesuffix("_") if name in ("alias_", "table_") else name: getattr(exp, name)
                for name in _BUILDERS.split()}
    _export(
        install_as_sqlglot=install_as_sqlglot,
        exp=exp,
        Expr=exp.Expr,
        Parser=dialects.Dialect.Parser,
        Generator=dialects.Dialect.Generator,
        Schema=schema.Schema,
        MappingSchema=schema.MappingSchema,
        logger=logging.getLogger("sqlglot"),
        **builders,
    )

    shared = {
        **vars(exp),
        **vars(sys.modules["ferrosql.trie"]),
        **vars(sys.modules["ferrosql.optimizer.scope"]),
        **vars(ferrosql),
        "exp": exp,
    }
    for target, names in _REEXPORTS.items():
        _module(target, **{name: shared[name] for name in names.split()})


# serde
def dump(expression):
    return exp._dump(expression)


def load(payloads):
    return exp._load(payloads)


_module("serde", dump, load)


# jsonpath
def parse(path, dialect=None):
    return exp._jsonpath(path, dialect)


_module("jsonpath", parse)


# diff
@dataclass(frozen=True)
class Insert:
    expression: exp.Expr


@dataclass(frozen=True)
class Remove:
    expression: exp.Expr


@dataclass(frozen=True)
class Move:
    source: exp.Expr
    target: exp.Expr


@dataclass(frozen=True)
class Update:
    source: exp.Expr
    target: exp.Expr


@dataclass(frozen=True)
class Keep:
    source: exp.Expr
    target: exp.Expr


_EDITS = {cls.__name__: cls for cls in (Insert, Remove, Move, Update, Keep)}


def diff(source, target, matchings=None, delta_only=False, f=None, t=None, dialect=None):
    """Returns the list of changes between the source and the target expressions.

    Examples:
        >>> from sqlglot import parse_one
        >>> diff(parse_one("a + b"), parse_one("a + c"))  # doctest: +SKIP
        [...]

    Args:
        source: the source expression.
        target: the target expression against which the diff should be calculated.
        matchings: the list of pre-matched node pairs which is used to help the algorithm's
            heuristics produce better results for subtrees that are known by a caller to be matching.
            Note: expression references in this list must refer to the same node objects that are
            referenced in the source / target trees.
        delta_only: excludes all `Keep` nodes from the diff.
        kwargs: additional arguments to pass to the ChangeDistiller instance.

    Returns:
        the list of Insert, Remove, Move, Update and Keep objects for each node in the source and the
        target expression trees. This list represents a sequence of steps needed to transform the source
        expression tree into the target one.
    """
    rows = exp._diff(source, target, matchings or [], delta_only, f, t, dialect)
    return [_EDITS[name](a) if b is None else _EDITS[name](a, b) for name, a, b in rows]


class _CallableModule(types.ModuleType):
    """`sqlglot.diff` is the function; here it stays the module too, so `ferrosql.diff.Insert` works."""

    def __call__(self, *args, **kwargs):
        return diff(*args, **kwargs)


_module("diff", diff, **_EDITS).__class__ = _CallableModule


# py: helper.py::AutoName
class AutoName(enum.Enum):
    """An Enum whose values are the names of its members."""

    def _generate_next_value_(name, _start, _count, _last_values):
        return name


def ensure_list(value):
    if value is None:
        return []
    return list(value) if isinstance(value, (list, tuple)) else [value]


def ensure_collection(value):
    if value is None:
        return []
    return value if exp.is_iterable(value) else [value]


def first(it):
    """The first element of an iterable, a set included."""
    return next(i for i in it)


def subclasses(module_name, classes, exclude=set()):
    """The subclasses of `classes` in the module, but those in `exclude`."""
    found = inspect.getmembers(
        sys.modules[module_name],
        lambda obj: inspect.isclass(obj) and issubclass(obj, classes) and obj not in exclude,
    )
    return [obj for _, obj in found]


# helper
_module(
    "helper",
    ensure_list,
    ensure_collection,
    first,
    subclasses,
    *(getattr(exp, name) for name in (
        "tsort", "name_sequence", "merge_ranges", "to_int", "find_new_name",
        "is_int", "is_float", "is_iso_date", "is_iso_datetime", "dict_depth", "is_iterable",
        "flatten", "split_num_words", "seq_get", "csv", "camel_to_snake_case",
    )),
    AutoName=AutoName,
    logger=logging.getLogger("sqlglot"),
)


# trie
class TrieResult(enum.Enum):
    FAILED = enum.auto()
    PREFIX = enum.auto()
    EXISTS = enum.auto()


def in_trie(trie, key):
    """Checks whether a key is in a trie.

    Examples:
        >>> in_trie(new_trie(["cat"]), "bob")
        (<TrieResult.FAILED: 1>, {'c': {'a': {'t': {0: True}}}})

        >>> in_trie(new_trie(["cat"]), "ca")
        (<TrieResult.PREFIX: 2>, {'t': {0: True}})

        >>> in_trie(new_trie(["cat"]), "cat")
        (<TrieResult.EXISTS: 3>, {0: True})

    Args:
        trie: The trie to be searched.
        key: The target key.

    Returns:
        A pair `(value, subtrie)`, where `subtrie` is the sub-trie we get at the point
        where the search stops, and `value` is a TrieResult value that can be one of:

        - TrieResult.FAILED: the search was unsuccessful
        - TrieResult.PREFIX: `value` is a prefix of a keyword in `trie`
        - TrieResult.EXISTS: `key` exists in `trie`
    """
    found, sub = exp._in_trie(trie, key)
    return TrieResult(found), sub


_module("trie", exp.new_trie, in_trie, TrieResult=TrieResult)
