# Types of the analysis API and the formatter. Everything else is `Any`.
from collections.abc import Callable, Iterable, Sequence
from typing import Any, Literal, TypedDict, TypeVar, final, overload

_T = TypeVar("_T")

_Tables = dict[str, list[str] | dict[str, str | None] | None]
_TableName = tuple[str | None, str | None, str]
"""`(catalog, db, name)`."""

def __getattr__(name: str) -> Any: ...

diff: Any
"""The submodule `ferrosql.diff`, which is also callable as its `diff`."""

class NotPhysical(ValueError): ...

@final
class Diagnostic:
    kind: str
    start: int
    end: int
    message: str
    suggestions: list[str]

class OutputSchemaResult(TypedDict):
    columns: list[tuple[str, str | None]]
    complete: bool

@final
class SourceColumn:
    """A column of a physical table. `column` is `*` for every column of the table."""

    @property
    def catalog(self) -> str | None: ...
    @property
    def db(self) -> str | None: ...
    @property
    def table(self) -> str: ...
    @property
    def column(self) -> str: ...
    @property
    def fields(self) -> tuple[str, ...]: ...

@final
class Unresolved:
    """Why a source is not known."""

    kind: Literal["ambiguous", "lateral_alias", "unknown_column", "all_columns", "unsupported", "other"]
    message: str
    column: str | None
    table: str | None
    candidates: tuple[str, ...]
    sources: tuple[SourceColumn, ...]
    projection: int | None

@final
class SqlPart:
    """A part of the analyzed query, written only when asked for."""

    @property
    def sql(self) -> str: ...
    def render_physical(self, name: Callable[[SourceColumn], str | None]) -> str:
        """The expression over physical columns, for parts of `query_blocks`. Raises `NotPhysical`
        unless every column is a plain rename of exactly one physical column."""

@final
class OutputColumn:
    name: str
    node: int
    """Index into `PartialLineage.nodes`."""
    sources: tuple[SourceColumn, ...]
    unresolved: tuple[Unresolved, ...]
    complete: bool

@final
class LineageNode:
    name: str
    expression: SqlPart
    source: SqlPart
    downstream: tuple[int, ...]
    source_name: str
    reference_node_name: str

@final
class PartialLineage:
    columns: tuple[OutputColumn, ...]
    nodes: tuple[LineageNode, ...]

@final
class JoinedColumn:
    table: _TableName
    column: str
    sources: tuple[SourceColumn, ...]
    unresolved: tuple[Unresolved, ...]
    cyclic: bool
    complete: bool

@final
class PredicateColumn:
    name: str
    sources: tuple[SourceColumn, ...]
    unresolved: tuple[Unresolved, ...]
    direct: bool | None
    """`None` for a key of `USING`."""

@final
class Condition:
    """One conjunct."""

    expression: SqlPart
    relations: tuple[int, ...]
    columns: tuple[PredicateColumn, ...]
    complete: bool

@final
class BlockRelation:
    alias: str
    expression: SqlPart
    kind: Literal["table", "cte", "derived", "other"]
    tables: tuple[_TableName, ...]
    complete: bool

@final
class Join:
    kind: Literal["inner", "left", "right", "full", "cross", "semi", "anti", "other"]
    expression: SqlPart
    relation: int | None
    on: tuple[Condition, ...]
    using: tuple[PredicateColumn, ...]

@final
class Projection:
    name: str
    expression: SqlPart
    aggregate: bool
    subquery: bool

@final
class Block:
    """One `SELECT`."""

    expression: SqlPart
    name: str | None
    is_root: bool
    parent: int | None
    set_branch: int | None
    relations: tuple[BlockRelation, ...]
    joins: tuple[Join, ...]
    where: tuple[Condition, ...]
    having: tuple[Condition, ...]
    qualify: tuple[Condition, ...]
    group_by: tuple[SqlPart, ...]
    grouping_sets: bool
    projections: tuple[Projection, ...]
    distinct: bool
    limit: SqlPart | None
    has_windows: bool
    lateral_views: bool
    pivot: bool
    unresolved: tuple[Unresolved, ...]

@final
class QueryBlocks:
    blocks: tuple[Block, ...]
    left_out: tuple[SqlPart, ...]
    incomplete: tuple[str, ...]

@final
class AnalysisSchema:
    """Tables loaded once, for any number of calls, also from several threads.

    Every `*_many` runs on `threads` threads (0: one per CPU) without the GIL and returns one item
    per input, in order. With `return_errors=True` a failed input gives its exception, otherwise the
    first one is raised.
    """

    def __init__(
        self, tables: _Tables | None = None, dialect: Any = None, *, incomplete: Sequence[str] = ()
    ) -> None: ...
    def __len__(self) -> int: ...
    def check(self, sql: str) -> list[Diagnostic]: ...
    def output_schema(self, sql: str) -> OutputSchemaResult: ...
    def partial_lineage(self, sql: str | Any, *, strict_shadowing: bool = False) -> PartialLineage: ...
    def query_blocks(self, sql: str | Any, *, strict_shadowing: bool = False) -> QueryBlocks: ...
    def join_lineage(self, scripts: Sequence[str]) -> list[JoinedColumn]: ...
    def query_facts(
        self,
        sql: str,
        *,
        redact: bool = True,
        known_functions: Sequence[str] | Callable[[str], object] | None = None,
    ) -> list[dict[str, Any]]: ...
    @overload
    def check_many(
        self, sqls: Sequence[str], *, threads: int = 0, return_errors: Literal[False] = False
    ) -> list[list[Diagnostic]]: ...
    @overload
    def check_many(
        self, sqls: Sequence[str], *, threads: int = 0, return_errors: bool
    ) -> list[list[Diagnostic] | Exception]: ...
    @overload
    def output_schema_many(
        self, sqls: Sequence[str], *, threads: int = 0, return_errors: Literal[False] = False
    ) -> list[OutputSchemaResult]: ...
    @overload
    def output_schema_many(
        self, sqls: Sequence[str], *, threads: int = 0, return_errors: bool
    ) -> list[OutputSchemaResult | Exception]: ...
    @overload
    def partial_lineage_many(
        self,
        sqls: Sequence[str | Any],
        *,
        threads: int = 0,
        return_errors: Literal[False] = False,
        strict_shadowing: bool = False,
    ) -> list[PartialLineage]: ...
    @overload
    def partial_lineage_many(
        self,
        sqls: Sequence[str | Any],
        *,
        threads: int = 0,
        return_errors: bool,
        strict_shadowing: bool = False,
    ) -> list[PartialLineage | Exception]: ...
    @overload
    def query_blocks_many(
        self,
        sqls: Sequence[str | Any],
        *,
        threads: int = 0,
        return_errors: Literal[False] = False,
        strict_shadowing: bool = False,
    ) -> list[QueryBlocks]: ...
    @overload
    def query_blocks_many(
        self,
        sqls: Sequence[str | Any],
        *,
        threads: int = 0,
        return_errors: bool,
        strict_shadowing: bool = False,
    ) -> list[QueryBlocks | Exception]: ...
    @overload
    def join_lineage_many(
        self, pipelines: Sequence[Sequence[str]], *, threads: int = 0, return_errors: Literal[False] = False
    ) -> list[list[JoinedColumn]]: ...
    @overload
    def join_lineage_many(
        self, pipelines: Sequence[Sequence[str]], *, threads: int = 0, return_errors: bool
    ) -> list[list[JoinedColumn] | Exception]: ...

def partial_lineage(
    sql: str | Any,
    schema: _Tables | None = None,
    dialect: Any = None,
    *,
    incomplete: Sequence[str] = (),
    strict_shadowing: bool = False,
) -> PartialLineage:
    """What each output column of a query comes from; it never guesses a source."""

def query_blocks(
    sql: str | Any,
    schema: _Tables | None = None,
    dialect: Any = None,
    *,
    incomplete: Sequence[str] = (),
    strict_shadowing: bool = False,
) -> QueryBlocks:
    """A query taken apart, one `Block` per `SELECT`."""

def join_lineage(
    scripts: Sequence[str],
    schema: _Tables | None = None,
    dialect: Any = None,
    *,
    incomplete: Sequence[str] = (),
) -> list[JoinedColumn]:
    """The end to end sources of every column the statements of `scripts` write."""

@final
class Unchanged:
    """A statement that `format_sql` left as it was."""

    line: int
    reason: str

@final
class Formatted:
    sql: str
    statements: int
    unchanged: list[Unchanged]

def format_sql(
    sql: str,
    dialect: Any = None,
    *,
    indent: int = 2,
    width: int = 88,
    keyword_case: Literal["preserve", "upper", "lower"] = "preserve",
    comma: Literal["trailing", "leading"] = "trailing",
) -> Formatted: ...

@final
class Fragment:
    """A composable SQL template fragment built by combinators such as `where_all`."""

    def is_empty(self) -> bool: ...

def sql(template: Any, dialect: Any = None) -> Any:
    """Build an AST expression from a Python 3.14+ t-string with safe literal/identifier slots."""

def bind(template: Any, dialect: Any = None, param_style: str | None = None) -> tuple[str, list[Any]]:
    """Build `(sql, params)` from a Python 3.14+ t-string (`:i`, `:l`, `:q`, `:table`, `:column`)."""

def where_all(parts: Iterable[Any]) -> Fragment:
    """Build a `WHERE ...` fragment joined with `AND`, skipping empty or `None` parts."""

def where_any(parts: Iterable[Any]) -> Fragment:
    """Build a `WHERE ...` fragment joined with `OR`, skipping empty or `None` parts."""

def and_all(parts: Iterable[Any]) -> Fragment:
    """Join non-empty fragments with `AND` (parenthesized when two or more remain)."""

def or_all(parts: Iterable[Any]) -> Fragment:
    """Join non-empty fragments with `OR` (parenthesized when two or more remain)."""

def set_all(parts: Iterable[Any]) -> Fragment:
    """Build a `SET ...` fragment joined with `, `, skipping empty or `None` parts."""

def order_by(parts: Iterable[Any]) -> Fragment:
    """Build an `ORDER BY ...` fragment joined with `, `, skipping empty or `None` parts."""

def comma_all(parts: Iterable[Any]) -> Fragment:
    """Join non-empty fragments with `, `."""

def opt(value: _T | None, build: Callable[[_T], Any]) -> Any | None:
    """Return `build(value)` when `value` is not `None`, otherwise `None`."""

def asc(column: str) -> Fragment:
    """Build a quoted column ordering fragment (`{column:column} ASC`)."""

def desc(column: str) -> Fragment:
    """Build a quoted column ordering fragment (`{column:column} DESC`)."""
