"""`ferrosql.schema` and `ferrosql.optimizer`, over the functions of `ferrosql.expressions`."""

import enum

ferrosql, exp = _parent, _parent.expressions


# schema
class Schema:
    pass


class MappingSchema(exp._MappingSchema, Schema):
    def __reduce__(self):
        # The names are normalized already, so they must not be again
        return _unpickle, (
            type(self),
            (self.mapping, self.visible, self._dialect_name, False, self.udf_mapping),
            self.normalize,
        )

    @property
    def dialect(self):
        return ferrosql.Dialect.get_or_raise(self._dialect_name)


def _unpickle(cls, arguments, normalize):
    schema = cls(*arguments)
    schema._set_normalize(normalize)
    return schema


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


def reorder_joins(expression):
    return exp._reorder_joins(expression)


def flatten(expression):
    return exp._flatten(expression)


def gen(expression, comments=False):
    if comments:
        raise NotImplementedError("gen(comments=True)")
    return exp._gen(expression)


def _name(value, dialect):
    if value is None or isinstance(value, str):
        return value
    return value.sql(dialect=dialect)


def qualify(
    expression,
    dialect=None,
    db=None,
    catalog=None,
    schema=None,
    expand_alias_refs=True,
    expand_stars=True,
    isolate_tables=False,
    qualify_columns=True,
    allow_partial_qualification=False,
    validate_qualify_columns=True,
    quote_identifiers=True,
    identify=True,
    canonicalize_table_aliases=False,
    on_qualify=None,
    sql=None,
    max_nodes=-1,
):
    return exp._qualify(
        expression,
        ensure_schema(schema, dialect=dialect),
        dialect,
        _name(db, dialect),
        _name(catalog, dialect),
        (expand_alias_refs, expand_stars, allow_partial_qualification),
        max_nodes,
        (isolate_tables, qualify_columns, validate_qualify_columns, quote_identifiers, identify),
        canonicalize_table_aliases,
        on_qualify,
        sql,
    )


def qualify_tables(
    expression,
    db=None,
    catalog=None,
    on_qualify=None,
    dialect=None,
    canonicalize_table_aliases=False,
):
    return exp._qualify_tables(
        expression,
        _name(db, dialect),
        _name(catalog, dialect),
        dialect,
        on_qualify,
        canonicalize_table_aliases,
    )


def qualify_columns(
    expression,
    schema,
    expand_alias_refs=True,
    expand_stars=True,
    infer_schema=None,
    allow_partial_qualification=False,
    max_nodes=-1,
):
    if infer_schema is not None:
        raise NotImplementedError("qualify_columns(infer_schema=)")
    return exp._qualify_columns(
        expression,
        ensure_schema(schema),
        expand_alias_refs,
        expand_stars,
        allow_partial_qualification,
        max_nodes,
    )


def quote_identifiers(expression, dialect=None, identify=True):
    return exp._quote_identifiers(expression, dialect, identify)


def validate_qualify_columns(expression, sql=None):
    return exp._validate_qualify_columns(expression, sql)


def qualify_outputs(scope_or_expression, dialect=None):
    if isinstance(scope_or_expression, Scope):
        if scope_or_expression.outer_columns:
            raise NotImplementedError("qualify_outputs of a scope with outer columns")
        scope_or_expression = scope_or_expression.expression
    exp._qualify_outputs(scope_or_expression, dialect)


def pushdown_cte_alias_columns(scope):
    exp._pushdown_cte_alias_columns(scope.ctes)


def isolate_table_selects(expression, schema=None, dialect=None):
    return exp._isolate_table_selects(expression, ensure_schema(schema, dialect=dialect))


def canonicalize(expression, dialect=None):
    return exp._canonicalize(expression, dialect)


class TypeAnnotator:
    def __init__(
        self,
        schema,
        expression_metadata=None,
        coerces_to=None,
        binary_coercions=None,
        overwrite_types=True,
    ):
        if any(x is not None for x in (expression_metadata, coerces_to, binary_coercions)):
            raise NotImplementedError("TypeAnnotator with its own metadata or coercions")
        self.schema = schema
        self.overwrite_types = overwrite_types

    def annotate(self, expression, annotate_scope=True):
        if not annotate_scope:
            raise NotImplementedError("TypeAnnotator.annotate(annotate_scope=False)")
        return exp._annotate_types(expression, self.schema, self.overwrite_types)

    def clear(self):
        pass


# scope
class ScopeType(enum.Enum):
    ROOT = enum.auto()
    SUBQUERY = enum.auto()
    DERIVED_TABLE = enum.auto()
    CTE = enum.auto()
    SET_OPERATION = enum.auto()
    UDTF = enum.auto()


class Scope:
    """A snapshot of one scope of the core: it does not follow later changes of the tree."""

    @property
    def selected_sources(self):
        if "_error" in vars(self):
            raise self._error
        return self._selected_sources

    def walk(self, prune=None):
        return walk_in_scope(self.expression, prune)

    def find(self, *expression_types):
        return find_in_scope(self.expression, *expression_types)

    def find_all(self, *expression_types):
        return find_all_in_scope(self.expression, *expression_types)

    def source_columns(self, source_name):
        return [column for column in self.columns if column.table == source_name]

    @property
    def is_subquery(self):
        return self.scope_type == ScopeType.SUBQUERY

    @property
    def is_derived_table(self):
        return self.scope_type == ScopeType.DERIVED_TABLE

    @property
    def is_set_operation(self):
        return self.scope_type == ScopeType.SET_OPERATION

    @property
    def is_cte(self):
        return self.scope_type == ScopeType.CTE

    @property
    def is_root(self):
        return self.scope_type == ScopeType.ROOT

    @property
    def is_udtf(self):
        return self.scope_type == ScopeType.UDTF

    @property
    def is_correlated_subquery(self):
        return bool(self.can_be_correlated and self.external_columns)

    def __repr__(self):
        return f"Scope<{self.expression.sql()}>"

    def traverse(self):
        stack, result = [self], []
        while stack:
            scope = stack.pop()
            result.append(scope)
            stack.extend(scope.cte_scopes)
            stack.extend(scope.set_operation_scopes)
            stack.extend(scope.table_scopes)
            stack.extend(scope.subquery_scopes)
        yield from reversed(result)


def traverse_scope(expression):
    found = exp._traverse_scope(expression)
    scopes = [Scope() for _ in found]

    def resolve(source):
        return scopes[source] if isinstance(source, int) else source

    for scope, members in zip(scopes, found):
        members["scope_type"] = ScopeType[members["scope_type"]]
        if members["parent"] is not None:
            members["parent"] = scopes[members["parent"]]
        for key in ("sources", "lateral_sources", "cte_sources"):
            members[key] = {name: resolve(source) for name, source in members[key].items()}
        if "_selected_sources" in members:
            members["_selected_sources"] = {
                name: (node, resolve(source))
                for name, (node, source) in members["_selected_sources"].items()
            }
        for key in members:
            if key.endswith("_scopes"):
                members[key] = [scopes[at] for at in members[key]]
        vars(scope).update(members)
    return scopes


def build_scope(expression):
    scopes = traverse_scope(expression)
    return scopes[-1] if scopes else None


def walk_in_scope(expression, prune=None, include_udtfs=False):
    if prune is not None or include_udtfs:
        raise NotImplementedError("walk_in_scope(prune=, include_udtfs=)")
    yield from exp._walk_in_scope(expression)


def find_all_in_scope(expression, *expression_types, include_udtfs=False):
    for node in walk_in_scope(expression, include_udtfs=include_udtfs):
        if isinstance(node, expression_types):
            yield node


def find_in_scope(expression, *expression_types):
    return next(find_all_in_scope(expression, *expression_types), None)


_SCOPE = (Scope, build_scope, find_all_in_scope, find_in_scope, traverse_scope, walk_in_scope)

for _module_name, _functions in (
    ("annotate_types", (annotate_types, TypeAnnotator)),
    ("canonicalize", (canonicalize,)),
    ("isolate_table_selects", (isolate_table_selects,)),
    ("normalize", (normalize, normalized, normalization_distance)),
    ("normalize_identifiers", (normalize_identifiers,)),
    ("optimize_joins", (optimize_joins, reorder_joins)),
    ("qualify", (qualify,)),
    (
        "qualify_columns",
        (
            qualify_columns,
            quote_identifiers,
            validate_qualify_columns,
            qualify_outputs,
            pushdown_cte_alias_columns,
        ),
    ),
    ("qualify_tables", (qualify_tables,)),
    ("scope", (*_SCOPE, ScopeType)),
    ("simplify", (simplify, gen, flatten)),
):
    _module(f"optimizer.{_module_name}", *_functions)

_module("optimizer", *_SCOPE)
