"""`ferrosql.schema` and `ferrosql.optimizer`, over the functions of `ferrosql.expressions`."""

import collections
import enum
import inspect
import logging
import sys
import typing as t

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

    @property
    def _find_cache(self):
        return _Cache(self, "find")

    @property
    def _normalized_table_cache(self):
        return _Cache(self, "normalized_table")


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


class _Cache:
    """`_find_cache` or `_normalized_table_cache`, which the core holds."""

    def __init__(self, schema, name):
        self.schema, self.name = schema, name

    def __len__(self):
        return self.schema._cache_len(self.name)

    def clear(self):
        self.schema._cache_clear(self.name)


class _AliasFlag:
    """A class flag of a dialect that `qualify` reads from the object, so that it can be patched."""

    def __init__(self, index):
        self.index = index

    def __get__(self, dialect, owner=None):
        return exp._alias_flags(owner if dialect is None else dialect)[self.index]


# Called once `ferrosql.dialects` exists, which is after this module
def _install_alias_flags(dialect):
    # Bypass `_Dialect.__setattr__` so module init does not trip `_mark_custom_dialect`.
    type.__setattr__(dialect, "SUPPORTS_FORWARD_ALIAS_REFS", _AliasFlag(0))
    type.__setattr__(dialect, "PREFER_PROJECTION_ALIASES_IN_DOT_PATHS", _AliasFlag(1))


# optimizer/journal.py, whose journal is a list of the caller
def record(journal, node, arg_key):
    value = node.args.get(arg_key)
    journal.append((node, arg_key, list(value) if type(value) is list else value))


def revert(journal, start=0):
    for node, arg_key, value in reversed(journal[start:]):
        node.set(arg_key, value)
    del journal[start:]


class Python:
    """`executor/python.py::Python`, as far as its `generate` goes."""

    def generate(self, expression):
        return exp._python_code(expression)


def find_tables(expression):
    """Find all tables referenced in a query."""
    return exp._find_tables(expression)


exp.find_tables = find_tables
_module("executor.python", Python=Python)


# optimizer
def annotate_types(
    expression,
    schema=None,
    expression_metadata=None,
    coerces_to=None,
    dialect=None,
    overwrite_types=True,
):
    """Infers the types of an expression, annotating its AST accordingly.

    Example:
        >>> import sqlglot
        >>> schema = {"y": {"cola": "SMALLINT"}}
        >>> sql = "SELECT x.cola + 2.5 AS cola FROM (SELECT y.cola AS cola FROM y AS y) AS x"
        >>> annotated_expr = annotate_types(sqlglot.parse_one(sql), schema=schema)
        >>> annotated_expr.expressions[0].type.this  # Get the type of "x.cola + 2.5 AS cola"
        <DType.DOUBLE: 'DOUBLE'>

    Args:
        expression: Expr to annotate.
        schema: Database schema.
        expression_metadata: Maps expression type to corresponding annotation function.
        coerces_to: Maps expression type to set of types that it can be coerced into.
        dialect: The dialect to consult when constructing a Schema object, if needed.
        overwrite_types: Re-annotate the existing AST types.

    Returns:
        The expression annotated with types.
    """
    if expression_metadata is not None or coerces_to is not None:
        raise NotImplementedError("annotate_types(expression_metadata=, coerces_to=)")
    schema = ensure_schema(schema, dialect=dialect)
    return exp._annotate_types(expression, schema, overwrite_types)


def simplify(expression, constant_propagation=False, coalesce_simplification=False, dialect=None):
    """Rewrite sqlglot AST to simplify expressions.

    Example:
        >>> import sqlglot
        >>> expression = sqlglot.parse_one("TRUE AND TRUE")
        >>> simplify(expression).sql()
        'TRUE'

    Args:
        expression: expression to simplify
        constant_propagation: whether the constant propagation rule should be used
        coalesce_simplification: whether the simplify coalesce rule should be used.
            This rule tries to remove coalesce functions, which can be useful in certain analyses but
            can leave the query more verbose.
    Returns:
        sqlglot.Expr: simplified expression
    """
    return exp._simplify(expression, constant_propagation, coalesce_simplification, dialect)


def normalize(expression, dnf=False, max_distance=128):
    """Rewrite sqlglot AST into conjunctive normal form or disjunctive normal form.

    Example:
        >>> import sqlglot
        >>> expression = sqlglot.parse_one("(x AND y) OR z")
        >>> normalize(expression, dnf=False).sql()
        '(x OR z) AND (y OR z)'

    Args:
        expression: expression to normalize
        dnf: rewrite in disjunctive normal form instead.
        max_distance (int): the maximal estimated distance from cnf/dnf to attempt conversion
    Returns:
        sqlglot.Expr: normalized expression
    """
    return exp._normalize(expression, dnf, max_distance)


def normalized(expression, dnf=False):
    """Checks whether a given expression is in a normal form of interest.

    Example:
        >>> from sqlglot import parse_one
        >>> normalized(parse_one("(a AND b) OR c OR (d AND e)"), dnf=True)
        True
        >>> normalized(parse_one("(a OR b) AND c"))  # Checks CNF by default
        True
        >>> normalized(parse_one("a AND (b OR c)"), dnf=True)
        False

    Args:
        expression: The expression to check if it's normalized.
        dnf: Whether to check if the expression is in Disjunctive Normal Form (DNF).
            Default: False, i.e. we check if it's in Conjunctive Normal Form (CNF).
    """
    return exp.normalized_(expression, dnf)


def normalization_distance(expression, dnf=False, max_=float("inf")):
    """The difference in the number of predicates between a given expression and its normalized form.

    This is used as an estimate of the cost of the conversion which is exponential in complexity.

    Example:
        >>> import sqlglot
        >>> expression = sqlglot.parse_one("(a AND b) OR (c AND d)")
        >>> normalization_distance(expression)
        4

    Args:
        expression: The expression to compute the normalization distance for.
        dnf: Whether to check if the expression is in Disjunctive Normal Form (DNF).
            Default: False, i.e. we check if it's in Conjunctive Normal Form (CNF).
        max_: stop early if count exceeds this.

    Returns:
        The normalization distance.
    """
    return exp._normalization_distance(expression, dnf, max_)


def normalize_identifiers(expression, dialect=None, store_original_column_identifiers=False):
    """Normalize identifiers by converting them to either lower or upper case,
    ensuring the semantics are preserved in each case (e.g. by respecting
    case-sensitivity).

    This transformation reflects how identifiers would be resolved by the engine corresponding
    to each SQL dialect, and plays a very important role in the standardization of the AST.

    It's possible to make this a no-op by adding a special comment next to the
    identifier of interest:

        SELECT a /* sqlglot.meta case_sensitive */ FROM table

    In this example, the identifier `a` will not be normalized.

    Note:
        Some dialects (e.g. DuckDB) treat all identifiers as case-insensitive even
        when they're quoted, so in these cases all identifiers are normalized.

    Known limitation:
        Engines that preserve case expose it as data, i.e., as output column names, so normalizing
        can change what a statement produces. E.g., `CREATE TABLE t AS SELECT 1 AS Foo` materializes
        a `foo` column in DuckDB after this transformation, instead of `Foo`.

    Example:
        >>> import sqlglot
        >>> expression = sqlglot.parse_one('SELECT Bar.A AS A FROM "Foo".Bar')
        >>> normalize_identifiers(expression).sql()
        'SELECT bar.a AS a FROM "Foo".bar'
        >>> normalize_identifiers("foo", dialect="snowflake").sql(dialect="snowflake")
        'FOO'

    Args:
        expression: The expression to transform.
        dialect: The dialect to use in order to decide how to normalize identifiers.
        store_original_column_identifiers: Whether to store the original column identifiers in
            the meta data of the expression in case we want to undo the normalization at a later point.

    Returns:
        The transformed expression.
    """
    return exp._normalize_identifiers(expression, dialect, store_original_column_identifiers)


def optimize_joins(expression):
    """Removes cross joins if possible and reorder joins based on predicate dependencies.

    Example:
        >>> from sqlglot import parse_one
        >>> optimize_joins(parse_one("SELECT * FROM x CROSS JOIN y JOIN z ON x.a = z.a AND y.a = z.a")).sql()
        'SELECT * FROM x JOIN z ON x.a = z.a AND TRUE JOIN y ON y.a = z.a'
    """
    return exp._optimize_joins(expression)


def reorder_joins(expression):
    return exp._reorder_joins(expression)


def flatten(expression):
    return exp._flatten(expression)


def gen(expression, comments=False):
    return exp._gen(expression, comments)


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
    """Rewrite sqlglot AST to have normalized and qualified tables and columns.

    This step is necessary for all further SQLGlot optimizations.

    Example:
        >>> import sqlglot
        >>> schema = {"tbl": {"col": "INT"}}
        >>> expression = sqlglot.parse_one("SELECT col FROM tbl")
        >>> qualify(expression, schema=schema).sql()
        'SELECT "tbl"."col" AS "col" FROM "tbl" AS "tbl"'

    Args:
        expression: Expr to qualify.
        db: Default database name for tables.
        catalog: Default catalog name for tables.
        schema: Schema to infer column names and types.
        expand_alias_refs: Whether to expand references to aliases.
        expand_stars: Whether to expand star queries. This is a necessary step
            for most of the optimizer's rules to work; do not set to False unless you
            know what you're doing!
        isolate_tables: Whether to isolate table selects.
        qualify_columns: Whether to qualify columns.
        allow_partial_qualification: Whether to allow partial qualification.
        validate_qualify_columns: Whether to validate columns.
        quote_identifiers: Whether to run the quote_identifiers step.
            This step is necessary to ensure correctness for case sensitive queries.
            But this flag is provided in case this step is performed at a later time.
        identify: If True, quote all identifiers, else only necessary ones.
        canonicalize_table_aliases: Whether to use canonical aliases (_0, _1, ...) for all sources
            instead of preserving table names.
        on_qualify: Callback after a table has been qualified.
        sql: Original SQL string for error highlighting. If not provided, errors will not include
            highlighting. Requires that the expression has position metadata from parsing.
        max_nodes: Maximum AST size allowed during alias expansion; -1 disables the limit.

    Returns:
        The qualified expression.
    """
    schema = ensure_schema(schema, dialect=dialect)
    return exp._qualify(
        expression,
        schema,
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
        (
            on_qualify,
            sql,
            # Looked up in the module, where a test replaces it
            sys.modules["ferrosql.optimizer.qualify_columns"].TypeAnnotator(schema),
        ),
    )


def qualify_tables(
    expression,
    db=None,
    catalog=None,
    on_qualify=None,
    dialect=None,
    canonicalize_table_aliases=False,
):
    """Rewrite sqlglot AST to have fully qualified tables. Join constructs such as
    (t1 JOIN t2) AS t will be expanded into (SELECT * FROM t1 AS t1 CROSS JOIN t2 AS t2) AS t.

    Examples:
        >>> import sqlglot
        >>> expression = sqlglot.parse_one("SELECT 1 FROM tbl")
        >>> qualify_tables(expression, db="db").sql()
        'SELECT 1 FROM db.tbl AS tbl'
        >>>
        >>> expression = sqlglot.parse_one("SELECT 1 FROM (t1 JOIN t2) AS t")
        >>> qualify_tables(expression).sql()
        'SELECT 1 FROM (SELECT * FROM t1 AS t1 CROSS JOIN t2 AS t2) AS t'

    Args:
        expression: Expr to qualify
        db: Database name
        catalog: Catalog name
        on_qualify: Callback after a table has been qualified.
        dialect: The dialect to parse catalog and schema into.
        canonicalize_table_aliases: Whether to use canonical aliases (_0, _1, ...) for all sources
            instead of preserving table names. Defaults to False.

    Returns:
        The qualified expression.
    """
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
    """Rewrite sqlglot AST to have fully qualified columns.

    Example:
        >>> import sqlglot
        >>> schema = {"tbl": {"col": "INT"}}
        >>> expression = sqlglot.parse_one("SELECT col FROM tbl")
        >>> qualify_columns(expression, schema).sql()
        'SELECT tbl.col AS col FROM tbl'

    Args:
        expression: Expr to qualify.
        schema: Database schema.
        expand_alias_refs: Whether to expand references to aliases.
        expand_stars: Whether to expand star queries. This is a necessary step
            for most of the optimizer's rules to work; do not set to False unless you
            know what you're doing!
        allow_partial_qualification: Whether to allow partial qualification.

    Returns:
        The qualified expression.

    Notes:
        - A source may carry a chain of (UN)PIVOT operators; each one is resolved against
          the output of the one before it, and the last one's alias names the result
        - Alias expansion requires known source columns when an input column could shadow
          the alias. An unresolved collision raises an OptimizeError.
    """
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


def _default_coercion(left, right):
    found = exp._binary_coercion(left, right)
    return exp.DType(found) if isinstance(found, str) else found


class TypeAnnotator(exp._TypeAnnotator):
    BINARY_COERCIONS = {
        (exp.DType(left), exp.DType(right)): _default_coercion
        for left, right in exp._binary_coercion_pairs()
    }

    def __init__(
        self,
        schema,
        expression_metadata=None,
        coerces_to=None,
        binary_coercions=None,
        overwrite_types=True,
    ):
        if expression_metadata is not None or coerces_to is not None:
            raise NotImplementedError("TypeAnnotator(expression_metadata=, coerces_to=)")
        self.schema = schema
        self.overwrite_types = overwrite_types
        self.binary_coercions = binary_coercions or None

    def _step(self, step, expression):
        coercions = self.binary_coercions and {
            (left.value, right.value): None if function is _default_coercion else function
            for (left, right), function in self.binary_coercions.items()
        }
        self._run(step, expression, self.schema, self.overwrite_types, coercions)
        return expression

    @property
    def expression_metadata(self):
        """`EXPRESSION_METADATA`, of which the core offers each class's `annotator`."""
        return _Metadata()

    def annotate(self, expression, annotate_scope=True):
        return self._step("annotate" if annotate_scope else "expression", expression)

    def annotate_scope(self, scope):
        self._step("scope", scope.expression)

    def _annotate_binary(self, expression):
        return self._step("binary", expression)

    def _annotate_div(self, expression):
        return self._step("div", expression)


class _Metadata:
    def __getitem__(self, cls):
        def annotator(annotator, expression):
            return annotator._step("node", expression)

        return {"annotator": annotator}


def merge_subqueries(
    expression, leave_tables_isolated=False, max_copy_factor=8, min_copy_budget=1000
):
    """Rewrite sqlglot AST to merge derived tables into the outer query.

    This also merges CTEs if they are selected from only once.

    Example:
        >>> import sqlglot
        >>> expression = sqlglot.parse_one("SELECT a FROM (SELECT x.a FROM x) CROSS JOIN y")
        >>> merge_subqueries(expression).sql()
        'SELECT x.a FROM x CROSS JOIN y'

    If `leave_tables_isolated` is True, this will not merge inner queries into outer
    queries if it would result in multiple table selects in a single query:
        >>> expression = sqlglot.parse_one("SELECT a FROM (SELECT x.a FROM x) CROSS JOIN y")
        >>> merge_subqueries(expression, leave_tables_isolated=True).sql()
        'SELECT a FROM (SELECT x.a FROM x) CROSS JOIN y'

    Inspired by https://dev.mysql.com/doc/refman/8.0/en/derived-table-optimization.html

    Args:
        expression (sqlglot.Expr): expression to optimize
        leave_tables_isolated (bool):
        max_copy_factor: see `CopyBudget.MAX_COPY_FACTOR`; `None` disables the copy budget.
        min_copy_budget: see `CopyBudget.MIN_COPY_BUDGET`.
    Returns:
        sqlglot.Expr: optimized expression
    """
    return exp._merge_subqueries(
        expression, leave_tables_isolated, max_copy_factor, min_copy_budget
    )


def pushdown_predicates(expression, dialect=None):
    """Rewrite sqlglot AST to pushdown predicates in FROMS and JOINS

    Example:
        >>> import sqlglot
        >>> sql = "SELECT y.a AS a FROM (SELECT x.a AS a FROM x AS x) AS y WHERE y.a = 1"
        >>> expression = sqlglot.parse_one(sql)
        >>> pushdown_predicates(expression).sql()
        'SELECT y.a AS a FROM (SELECT x.a AS a FROM x AS x WHERE x.a = 1) AS y WHERE TRUE'

    Args:
        expression (sqlglot.Expr): expression to optimize
    Returns:
        sqlglot.Expr: optimized expression
    """
    return exp._pushdown_predicates(expression, dialect)


def pushdown_projections(expression, journal=None):
    """Remove unused projections and CTEs while preserving all outermost outputs.

    The expression must be qualified, with projection stars expanded. An unresolved
    projection star raises OptimizeError before any changes are made.

    Example:
        >>> import sqlglot
        >>> sql = "SELECT y.a AS a FROM (SELECT x.a AS a, x.b AS b FROM x) AS y"
        >>> expression = sqlglot.parse_one(sql)
        >>> pushdown_projections(expression).sql()
        'SELECT y.a AS a FROM (SELECT x.a AS a FROM x) AS y'

    Args:
        expression: the expression to optimize, mutated in place.
        journal: if given, records every mutation so that `revert(journal)` undoes this rule.

    Returns:
        The optimized expression.
    """
    if journal is not None:
        return exp._journaled("pushdown_projections", expression, journal)
    return exp._tree_rule("pushdown_projections", expression)


class ProjectionReachability(t.NamedTuple):
    """Which root outputs reach each scope and output column, as bitsets."""

    scopes: list
    live: dict
    selections: dict
    is_agg: dict
    group_by_ordinals: dict
    set_names: dict


class _Reachability(ProjectionReachability):
    # what was analyzed, for `prune_projections`
    _origin = None


def _bits(words):
    return sum(word << (64 * i) for i, word in enumerate(words))


def projection_reachability(expression, whole_query=False):
    """Find which scopes and projections each outermost output reaches through dependencies."""
    rows = exp._projection_reachability(expression, whole_query)
    result = _Reachability([], {}, {}, {}, {}, {})
    result._origin = (expression, whole_query)
    result.scopes.extend(traverse_scope(expression) if rows else ())
    for scope, (live, selections, is_agg, ordinals, names) in zip(result.scopes, rows):
        result.live[scope] = _bits(live)
        result.selections[scope] = [_bits(words) for words in selections]
        for found, value in ((result.is_agg, is_agg), (result.group_by_ordinals, ordinals), (result.set_names, names)):
            if value is not None:
                found[scope] = value
    return result


def prune_projections(reachability, root, journal=None, remove_ctes=True):
    """Prune the analyzed tree to what is reachable from root output index `root`."""
    expression, whole_query = reachability._origin
    exp._prune_projections(expression, whole_query, root, remove_ctes, journal)


def eliminate_ctes(expression, journal=None):
    """Remove unused CTEs from an expression.

    Example:
        >>> import sqlglot
        >>> sql = "WITH y AS (SELECT a FROM x) SELECT a FROM z"
        >>> expression = sqlglot.parse_one(sql)
        >>> eliminate_ctes(expression).sql()
        'SELECT a FROM z'

    Args:
        expression (sqlglot.Expr): expression to optimize
    Returns:
        sqlglot.Expr: optimized expression
    """
    if journal is not None:
        return exp._journaled("eliminate_ctes", expression, journal)
    return exp._tree_rule("eliminate_ctes", expression)


def eliminate_joins(expression):
    """Remove unused joins from an expression.

    This only removes joins when we know that the join condition doesn't produce duplicate rows.

    Example:
        >>> import sqlglot
        >>> sql = "SELECT x.a FROM x LEFT JOIN (SELECT DISTINCT y.b FROM y) AS y ON x.b = y.b"
        >>> expression = sqlglot.parse_one(sql)
        >>> eliminate_joins(expression).sql()
        'SELECT x.a FROM x'

    Args:
        expression: expression to optimize

    Returns:
        The optimized expression
    """
    return exp._tree_rule("eliminate_joins", expression)


def eliminate_subqueries(expression):
    """Rewrite derived tables as CTES, deduplicating if possible.

    Example:
        >>> import sqlglot
        >>> expression = sqlglot.parse_one("SELECT a FROM (SELECT * FROM x) AS y")
        >>> eliminate_subqueries(expression).sql()
        'WITH y AS (SELECT * FROM x) SELECT a FROM y AS y'

    This also deduplicates common subqueries:
        >>> expression = sqlglot.parse_one("SELECT a FROM (SELECT * FROM x) AS y CROSS JOIN (SELECT * FROM x) AS z")
        >>> eliminate_subqueries(expression).sql()
        'WITH y AS (SELECT * FROM x) SELECT a FROM y AS y CROSS JOIN y AS z'

    Args:
        expression (sqlglot.Expr): expression
    Returns:
        sqlglot.Expr: expression
    """
    return exp._tree_rule("eliminate_subqueries", expression)


def unnest_subqueries(expression):
    """Rewrite sqlglot AST to convert some predicates with subqueries into joins.

    Convert scalar subqueries into cross joins.
    Convert correlated or vectorized subqueries into a group by so it is not a many to many left join.

    Example:
        >>> import sqlglot
        >>> expression = sqlglot.parse_one("SELECT * FROM x AS x WHERE (SELECT SUM(y.a) AS a FROM y AS y WHERE x.a = y.a) = 1 ")
        >>> unnest_subqueries(expression).sql()
        'SELECT * FROM x AS x LEFT JOIN (SELECT SUM(y.a) AS a, y.a AS _u_1 FROM y AS y WHERE TRUE GROUP BY y.a) AS _u_0 ON x.a = _u_0._u_1 WHERE _u_0.a = 1'

    Args:
        expression (sqlglot.Expr): expression to unnest
    Returns:
        sqlglot.Expr: unnested expression
    """
    return exp._tree_rule("unnest_subqueries", expression)


def canonicalize_internal_names(expression):
    """Rewrite a query to a canonical structural form.

    Preserves data-contract names (base-table names and columns, table-function columns,
    top-level output aliases) and canonicalizes internal names (table aliases, CTE/subquery
    names, internal column aliases) to sequential `_tN` / `_cN`. For set operations the
    top-level output is the leftmost leaf SELECT.

    Assumes the expression has already been processed by `qualify` (or equivalent),
    so that columns are bound to sources and aliases exist on every projection /
    subquery / CTE.

    Example:
        >>> import sqlglot
        >>> from sqlglot.optimizer.qualify import qualify
        >>> schema = {"src": {"c1": "INT", "c2": "INT"}}
        >>> canonicalize_internal_names(qualify(sqlglot.parse_one("WITH t AS (SELECT c1, c2 FROM c.db.src) SELECT * FROM t"), schema=schema)).sql()
        'WITH "_t1" AS (SELECT "_t0"."c1" AS "_c0", "_t0"."c2" AS "_c1" FROM "c"."db"."src" AS "_t0") SELECT "_t1"."_c0" AS "c1", "_t1"."_c1" AS "c2" FROM "_t1" AS "_t1"'
    """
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


# Reading a signature costs as much as a small rule
_PARAMETERS = {rule: inspect.getfullargspec(rule).args for rule in RULES}


_RULE_NAMES = {
    qualify: "qualify",
    pushdown_projections: "pushdown_projections",
    normalize: "normalize",
    unnest_subqueries: "unnest_subqueries",
    pushdown_predicates: "pushdown_predicates",
    optimize_joins: "optimize_joins",
    eliminate_subqueries: "eliminate_subqueries",
    merge_subqueries: "merge_subqueries",
    eliminate_joins: "eliminate_joins",
    eliminate_ctes: "eliminate_ctes",
    quote_identifiers: "quote_identifiers",
    annotate_types: "annotate_types",
    canonicalize: "canonicalize",
    simplify: "simplify",
    qualify_tables: "qualify_tables",
    qualify_columns: "qualify_columns",
    isolate_table_selects: "isolate_table_selects",
    normalize_identifiers: "normalize_identifiers",
}

_FAST_OPTIMIZE_KWARGS = frozenset(
    (
        "isolate_tables",
        "quote_identifiers",
        "identify",
        "validate_qualify_columns",
        "leave_tables_isolated",
    )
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
    if (
        not (kwargs.keys() - _FAST_OPTIMIZE_KWARGS)
        and (rules is RULES or all(rule in _RULE_NAMES for rule in rules))
        and isinstance(expression, (str, exp.Expr))
        and (isinstance(schema, Schema) or schema is None or type(schema) is dict)
    ):
        rule_names = None if rules is RULES else [_RULE_NAMES[rule] for rule in rules]
        fast = exp._optimize(
            expression,
            schema,
            dialect,
            (db, catalog, sql),
            (
                kwargs.get("isolate_tables", True),
                kwargs.get("quote_identifiers", False),
                kwargs.get("identify", True),
                kwargs.get("validate_qualify_columns", True),
                kwargs.get("leave_tables_isolated", False),
                copy,
            ),
            rule_names,
        )
        if fast is not None:
            return fast
    ensured_schema = ensure_schema(schema, dialect=dialect)
    if (
        not (kwargs.keys() - _FAST_OPTIMIZE_KWARGS)
        and (rules is RULES or all(rule in _RULE_NAMES for rule in rules))
        and isinstance(expression, (str, exp.Expr))
        and ensured_schema is not schema
    ):
        rule_names = None if rules is RULES else [_RULE_NAMES[rule] for rule in rules]
        fast = exp._optimize(
            expression,
            ensured_schema,
            dialect,
            (db, catalog, sql),
            (
                kwargs.get("isolate_tables", True),
                kwargs.get("quote_identifiers", False),
                kwargs.get("identify", True),
                kwargs.get("validate_qualify_columns", True),
                kwargs.get("leave_tables_isolated", False),
                copy,
            ),
            rule_names,
        )
        if fast is not None:
            return fast

    possible_kwargs = {
        "db": db,
        "catalog": catalog,
        "schema": ensured_schema,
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
        parameters = _PARAMETERS[rule] if rule in RULES else inspect.getfullargspec(rule).args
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

    def ref_count(self):
        root, at, scopes = self._origin
        found = exp._ref_count(root, at)
        return collections.defaultdict(
            int, {id(scopes[s] if isinstance(s, int) else s): count for s, count in found}
        )

    def is_null_extended(self, source_name):
        root, at, _ = self._origin
        return exp._is_null_extended(root, at, source_name)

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
    """Traverse an expression by its "scopes".

    "Scope" represents the current context of a Select statement.

    This is helpful for optimizing queries, where we need more information than
    the expression tree itself. For example, we might care about the source
    names within a subquery. Returns a list because a generator could result in
    incomplete properties which is confusing.

    Scopes are returned in depth-first post-order. For each scope, its descendants
    occupy consecutive entries in the returned list immediately before it. A scope
    is a descendant of another scope if following its `parent` links eventually
    reaches that other scope.

    Examples:
        >>> import sqlglot
        >>> expression = sqlglot.parse_one("SELECT a FROM (SELECT a FROM x) AS y")
        >>> scopes = traverse_scope(expression)
        >>> scopes[0].expression.sql(), list(scopes[0].sources)
        ('SELECT a FROM x', ['x'])
        >>> scopes[1].expression.sql(), list(scopes[1].sources)
        ('SELECT a FROM (SELECT a FROM x) AS y', ['y'])

    Args:
        expression: Expr to traverse

    Returns:
        A list of the created scope instances
    """
    found, listed = exp._traverse_scope(expression)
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
    return scopes[:listed]


def build_scope(expression):
    scopes = traverse_scope(expression)
    return scopes[-1] if scopes else None


# py: optimizer/resolver.py::Resolver
class Resolver:
    """Resolves the columns of one scope."""

    def __init__(self, scope, schema):
        self.scope, self.schema = scope, schema
        self._columns = {}

    def get_source_columns(self, name, only_visible=False):
        if (name, only_visible) not in self._columns:
            self._read([name], only_visible)
        return self._columns[name, only_visible]

    def _read(self, names, only_visible=False):
        """The columns of all the sources not read yet, in one traversal."""
        names = [name for name in names if (name, only_visible) not in self._columns]
        if names:
            root, at, _ = self.scope._origin
            found = exp._source_columns(root, at, self.schema, names, only_visible)
            self._columns.update(((name, only_visible), columns) for name, columns in zip(names, found))

    def get_source_columns_from_set_op(self, expression):
        root, at, _ = self.scope._origin
        return exp._set_op_columns(root, at, self.schema, expression)

    def get_table(self, column, source_columns=None):
        root, at, _ = self.scope._origin
        found = exp._resolve_table(root, at, self.schema, column, source_columns)
        return None if found is None else exp.to_identifier(found[0], quoted=found[1])

    def _all_source_columns(self):
        names = [*self.scope.selected_sources, *self.scope.lateral_sources]
        self._read(names)
        return {name: self._columns[name, False] for name in names}

    @property
    def all_columns(self):
        return {column for columns in self._all_source_columns().values() for column in columns}

    @property
    def has_unknown_sources(self):
        return any(not columns or "*" in columns for columns in self._all_source_columns().values())

    @property
    def select_aliases(self):
        expression = self.scope.expression
        if not isinstance(expression, exp.Select):
            return set()
        return {select.alias for select in expression.selects if isinstance(select, exp.Alias)}

    def outer_resolvers(self):
        found, scope = [], self.scope
        while scope.can_be_correlated and scope.parent:
            scope = scope.parent
            found.append(Resolver(scope, self.schema))
        return found


def walk_in_scope(expression, prune=None, include_udtfs=False):
    if prune is not None or include_udtfs:
        raise NotImplementedError("walk_in_scope(prune=, include_udtfs=)")
    yield from exp._walk_in_scope(expression)


def find_all_in_scope(expression, *expression_types, include_udtfs=False):
    if include_udtfs:
        raise NotImplementedError("walk_in_scope(prune=, include_udtfs=)")
    for node in exp._walk_in_scope(expression, expression_types):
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
    ("pushdown_projections", (pushdown_projections, projection_reachability, prune_projections, ProjectionReachability)),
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
            TypeAnnotator,
        ),
    ),
    ("qualify_tables", (qualify_tables,)),
    ("scope", (*_SCOPE, ScopeType)),
    ("simplify", (simplify, gen, flatten)),
):
    _module(f"optimizer.{_module_name}", *_functions)
_module("optimizer.journal", record, revert)
_module("optimizer.scope", logger=logging.getLogger("sqlglot"))

_module("optimizer.optimizer", optimize, RULES=RULES)
_module("optimizer", *_SCOPE, optimize, RULES=RULES)


def _is_reorderable(joins):
    """Checks if joins can be reordered without changing query semantics.

    Joins with a side (LEFT, RIGHT, FULL) cannot be reordered easily,
    the order affects which rows are included in the result.
    PASTE and POSITIONAL joins pair rows by position, so reordering changes their pairings.
    ASOF and ANY joins select a match based on all their predicates and input rows.
    NEAREST joins select top-k matches, which depend on the input rows.
    Unnamed join operands, such as parenthesized joins, cannot be tracked by name.

    Example:
        >>> from sqlglot import parse_one, exp
        >>> from sqlglot.optimizer.optimize_joins import _is_reorderable
        >>> ast = parse_one("SELECT * FROM x JOIN y ON x.id = y.id JOIN z ON y.id = z.id")
        >>> _is_reorderable(ast.find(exp.Select).args.get("joins", []))
        True
        >>> ast = parse_one("SELECT * FROM x LEFT JOIN y ON x.id = y.id JOIN z ON y.id = z.id")
        >>> _is_reorderable(ast.find(exp.Select).args.get("joins", []))
        False
    """
    return exp._is_reorderable(joins)


class Simplifier:
    """The rules of sqlglot's `Simplifier` offered so far."""

    def __init__(self, dialect=None, annotate_new_expressions=True):
        self.dialect = dialect
        self.annotate_new_expressions = annotate_new_expressions

    def simplify_startswith(self, expression):
        """Reduces a prefix check to either TRUE or FALSE if both the string and the
        prefix are statically known.

        Example:
            >>> from sqlglot import parse_one
            >>> Simplifier().simplify_startswith(parse_one("STARTSWITH('foo', 'f')")).sql()
            'TRUE'
        """
        return exp._simplify_startswith(expression, self.dialect, self.annotate_new_expressions)


_module("optimizer.qualify_columns", Resolver=Resolver)
_module("optimizer.optimize_joins", _is_reorderable)
_module("optimizer.simplify", Simplifier=Simplifier)
_module("schema", exp.nested_set)
