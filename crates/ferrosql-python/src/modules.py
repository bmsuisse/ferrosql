"""`ferrosql.serde`, `jsonpath`, `diff` and `helper`, over the functions of `ferrosql.expressions`."""

import enum
import logging
import sys
import types
from dataclasses import dataclass

exp = _parent.expressions


def _module(name, *functions, **members):
    """Adds `ferrosql.<name>`, and its parents."""
    full = f"ferrosql.{name}"
    module = sys.modules.get(full)
    if module is None:
        module = sys.modules[full] = types.ModuleType(full)
        parent, _, child = full.rpartition(".")
        if parent != "ferrosql":
            _module(parent.removeprefix("ferrosql."))
        setattr(sys.modules.get(parent, ferrosql), child, module)
    vars(module).update({f.__name__: f for f in functions}, **members)
    return module


ferrosql = _parent


# Import paths of sqlglot. Called once the whole package exists.
def _aliases():
    ferrosql.exp = sys.modules["ferrosql.exp"] = exp
    errors = "ErrorLevel SqlglotError ParseError TokenError UnsupportedError OptimizeError SchemaError ExecuteError highlight_sql"
    _module("errors", **{name: getattr(ferrosql, name) for name in errors.split()})
    _module("tokens", **{name: getattr(ferrosql, name) for name in ("Token", "Tokenizer", "TokenType")})
    _module("dialects.postgres", Postgres=ferrosql.dialects.Postgres)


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


_module("diff", diff, **_EDITS)


# helper
_module(
    "helper",
    *(getattr(exp, name) for name in (
        "tsort", "name_sequence", "merge_ranges", "to_int", "find_new_name",
        "is_int", "is_float", "is_iso_date", "is_iso_datetime", "dict_depth", "is_iterable",
        "flatten", "split_num_words", "seq_get", "csv", "camel_to_snake_case",
    )),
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
