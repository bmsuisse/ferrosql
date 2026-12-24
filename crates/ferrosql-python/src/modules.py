"""The modules of `sqlglot` over the functions of `ferrosql.expressions`."""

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
        "is_int", "is_float", "is_iso_date", "is_iso_datetime",
    )),
    logger=logging.getLogger("ferrosql"),
)


# schema
class Schema:
    pass


class MappingSchema(exp._MappingSchema, Schema):
    @property
    def dialect(self):
        return ferrosql.Dialect.get_or_raise(self._dialect_name)


def ensure_schema(schema, **kwargs):
    if isinstance(schema, Schema):
        return schema
    return MappingSchema(schema, **kwargs)


_module("schema", Schema=Schema, MappingSchema=MappingSchema, ensure_schema=ensure_schema)


# optimizer
def annotate_types(
    expression,
    schema=None,
    expression_metadata=None,
    coerces_to=None,
    dialect=None,
    overwrite_types=True,
):
    if expression_metadata is not None or coerces_to is not None:
        raise NotImplementedError("annotate_types(expression_metadata=, coerces_to=)")
    schema = ensure_schema(schema, dialect=dialect)
    return exp._annotate_types(expression, schema, overwrite_types)


def simplify(expression, constant_propagation=False, coalesce_simplification=False, dialect=None):
    return exp._simplify(expression, constant_propagation, coalesce_simplification, dialect)


def normalize(expression, dnf=False, max_distance=128):
    return exp._normalize(expression, dnf, max_distance)


def normalized(expression, dnf=False):
    return exp.normalized_(expression, dnf)


def normalization_distance(expression, dnf=False, max_=float("inf")):
    return exp._normalization_distance(expression, dnf, max_)


def normalize_identifiers(expression, dialect=None, store_original_column_identifiers=False):
    return exp._normalize_identifiers(expression, dialect, store_original_column_identifiers)


def optimize_joins(expression):
    return exp._optimize_joins(expression)


for _name, _functions in (
    ("annotate_types", (annotate_types,)),
    ("simplify", (simplify,)),
    ("normalize", (normalize, normalized, normalization_distance)),
    ("normalize_identifiers", (normalize_identifiers,)),
    ("optimize_joins", (optimize_joins,)),
):
    _module(f"optimizer.{_name}", *_functions)
