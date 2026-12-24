"""`ferrosql.schema` and `ferrosql.optimizer`, over the functions of `ferrosql.expressions`."""

import enum
import inspect

ferrosql, exp = _parent, _parent.expressions


# schema
class Schema:
    pass


class MappingSchema(exp._MappingSchema, Schema):
    # Pickling replays the calls: `multiprocessing` pickles on a thread of its own, which must not
    # touch the Rust object.
    def __new__(cls, *args, **kwargs):
        self = super().__new__(cls, *args, **kwargs)
        self._calls = (args, kwargs, [])
        return self

    def add_table(self, table, *args, **kwargs):
        super().add_table(table, *args, **kwargs)
        # As SQL, so that the schema does not keep the query of the node alive
        if not isinstance(table, str):
            table = table.sql(dialect=self._dialect_name)
        self._calls[2].append(((table, *args), kwargs))

    def __reduce__(self):
        return _unpickle, (type(self), *self._calls)

    @property
    def dialect(self):
        return ferrosql.Dialect.get_or_raise(self._dialect_name)


def _unpickle(cls, args, kwargs, added):
    schema = cls(*args, **kwargs)
    for table_args, table_kwargs in added:
        schema.add_table(*table_args, **table_kwargs)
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
        (_name(db, dialect), _name(catalog, dialect)),
        (expand_alias_refs, expand_stars, allow_partial_qualification, max_nodes),
        (
            isolate_tables,
            qualify_columns,
            validate_qualify_columns,
            quote_identifiers,
            identify,
            canonicalize_table_aliases,
        ),
        (on_qualify, sql),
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
    allow_partial_qualification=False,
    dialect=None,
    max_nodes=-1,
):
    return exp._qualify_columns(
        expression,
        ensure_schema(schema, dialect=dialect),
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


def merge_subqueries(
    expression, leave_tables_isolated=False, max_copy_factor=8, min_copy_budget=1000
):
    return exp._merge_subqueries(
        expression, leave_tables_isolated, max_copy_factor, min_copy_budget
    )


def pushdown_predicates(expression, dialect=None):
    return exp._pushdown_predicates(expression, dialect)


def pushdown_projections(expression, journal=None):
    if journal is not None:
        raise NotImplementedError("pushdown_projections(journal=)")
    return exp._tree_rule("pushdown_projections", expression)


def eliminate_ctes(expression, journal=None):
    if journal is not None:
        raise NotImplementedError("eliminate_ctes(journal=)")
    return exp._tree_rule("eliminate_ctes", expression)


def eliminate_joins(expression):
    return exp._tree_rule("eliminate_joins", expression)


def eliminate_subqueries(expression):
    return exp._tree_rule("eliminate_subqueries", expression)


def unnest_subqueries(expression):
    return exp._tree_rule("unnest_subqueries", expression)


def canonicalize_internal_names(expression):
    return exp._tree_rule("canonicalize_internal_names", expression)


# optimizer.py. The loop is here because `rules` may hold any Python callable.
RULES = (
    qualify,
    pushdown_projections,
    normalize,
    unnest_subqueries,
    pushdown_predicates,
    optimize_joins,
    eliminate_subqueries,
    merge_subqueries,
    eliminate_joins,
    eliminate_ctes,
    quote_identifiers,
    annotate_types,
    canonicalize,
    simplify,
)


def optimize(
    expression,
    schema=None,
    db=None,
    catalog=None,
    dialect=None,
    rules=RULES,
    sql=None,
    copy=True,
    **kwargs,
):
    possible_kwargs = {
        "db": db,
        "catalog": catalog,
        "schema": ensure_schema(schema, dialect=dialect),
        "dialect": dialect,
        "sql": sql,
        "isolate_tables": True,
        "quote_identifiers": False,
        **kwargs,
    }
    if isinstance(expression, str):
        optimized = ferrosql.parse_one(expression, dialect=dialect)
    else:
        optimized = expression.copy() if copy else expression
    for rule in rules:
        parameters = inspect.getfullargspec(rule).args
        optimized = rule(
            optimized, **{p: possible_kwargs[p] for p in parameters if p in possible_kwargs}
        )
    return optimized


# scope
class ScopeType(enum.Enum):
    ROOT = enum.auto()
    SUBQUERY = enum.auto()
    DERIVED_TABLE = enum.auto()
    CTE = enum.auto()
    SET_OPERATION = enum.auto()
    UDTF = enum.auto()


_LAZY = frozenset(
    (
        "columns",
        "external_columns",
        "local_columns",
        "unqualified_columns",
        "pivots",
        "references",
        "_selected_sources",
    )
)


class Scope:
    """A snapshot of one scope of the core: it does not follow later changes of the tree."""

    def __getattr__(self, name):
        if name not in _LAZY:
            raise AttributeError(name)
        if "columns" in vars(self):
            raise AttributeError(name)
        root, at, scopes = self._origin
        members = exp._scope_members(root, at)
        if "_selected_sources" in members:
            members["_selected_sources"] = {
                name: (node, scopes[source] if isinstance(source, int) else source)
                for name, (node, source) in members["_selected_sources"].items()
            }
        vars(self).update(members)
        return getattr(self, name)

    @property
    def selected_sources(self):
        found = getattr(self, "_selected_sources", None)
        if found is None:
            raise self._error
        return found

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

    for at, (scope, members) in enumerate(zip(scopes, found)):
        members["_origin"] = (expression, at, scopes)
        members["scope_type"] = ScopeType[members["scope_type"]]
        if members["parent"] is not None:
            members["parent"] = scopes[members["parent"]]
        for key in ("sources", "lateral_sources", "cte_sources"):
            members[key] = {name: resolve(source) for name, source in members[key].items()}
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
    ("canonicalize_internal_names", (canonicalize_internal_names,)),
    ("eliminate_ctes", (eliminate_ctes,)),
    ("eliminate_joins", (eliminate_joins,)),
    ("eliminate_subqueries", (eliminate_subqueries,)),
    ("merge_subqueries", (merge_subqueries,)),
    ("pushdown_predicates", (pushdown_predicates,)),
    ("pushdown_projections", (pushdown_projections,)),
    ("unnest_subqueries", (unnest_subqueries,)),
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

_module("optimizer.optimizer", optimize, RULES=RULES)
_module("optimizer", *_SCOPE, optimize, RULES=RULES)


def _is_reorderable(joins):
    return exp._is_reorderable(joins)


class Simplifier:
    """The rules of sqlglot's `Simplifier` offered so far."""

    def __init__(self, dialect=None, annotate_new_expressions=True):
        self.dialect = dialect
        self.annotate_new_expressions = annotate_new_expressions

    def simplify_startswith(self, expression):
        return exp._simplify_startswith(expression, self.dialect, self.annotate_new_expressions)


_module("optimizer.optimize_joins", _is_reorderable)
_module("optimizer.simplify", Simplifier=Simplifier)
_module("schema", exp.nested_set)
