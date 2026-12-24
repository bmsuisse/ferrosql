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
    rows = exp._diff(source, target, matchings or [], delta_only, f, t, dialect)
    return [_EDITS[name](a) if b is None else _EDITS[name](a, b) for name, a, b in rows]


_module("diff", diff, **_EDITS)


# helper
_module(
    "helper",
    *(getattr(exp, name) for name in (
        "tsort", "name_sequence", "merge_ranges", "to_int", "find_new_name",
        "is_int", "is_float", "is_iso_date", "is_iso_datetime", "dict_depth", "is_iterable",
        "flatten", "split_num_words",
    )),
    logger=logging.getLogger("sqlglot"),
)


# trie
class TrieResult(enum.Enum):
    FAILED = enum.auto()
    PREFIX = enum.auto()
    EXISTS = enum.auto()


def in_trie(trie, key):
    found, sub = exp._in_trie(trie, key)
    return TrieResult(found), sub


_module("trie", exp.new_trie, in_trie, TrieResult=TrieResult)
