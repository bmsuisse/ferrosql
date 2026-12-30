import logging
from collections.abc import Callable, Iterator, Mapping
from typing import Any, overload

from ferrosql import _DialectType
from ferrosql import exp as exp
from ferrosql.errors import SqlglotError as SqlglotError
from ferrosql.exp import Expr, Expression
from ferrosql.exp import maybe_parse as maybe_parse
from ferrosql.schema import Schema

logger: logging.Logger

class Node:
    def __init__(
        self,
        name: str,
        expression: Expr,
        source: Expr,
        downstream: list[Node] | None = None,
        source_name: str = "",
        reference_node_name: str = "",
        payload: dict[str, Any] | None = None,
    ) -> None: ...
    @property
    def name(self) -> str: ...
    @property
    def expression(self) -> Expression: ...
    @property
    def source(self) -> Expression: ...
    @property
    def downstream(self) -> list[Node]: ...
    @property
    def source_name(self) -> str: ...
    @property
    def reference_node_name(self) -> str: ...
    @property
    def payload(self) -> dict[str, Any]: ...
    def walk(self) -> Iterator[Node]: ...
    def to_html(self, dialect: _DialectType = None, **opts: Any) -> GraphHTML: ...

class GraphHTML:
    imports: bool
    options: dict[str, Any]
    nodes: dict[Any, Any]
    edges: list[Any]
    def __init__(
        self,
        nodes: dict[Any, Any],
        edges: list[Any],
        imports: bool = True,
        options: dict[str, Any] | None = None,
    ) -> None: ...
    def _repr_html_(self) -> str: ...

@overload
def lineage(
    column: str | Expr,
    sql: str | Expr,
    schema: dict[str, Any] | Schema | None,
    sources: Mapping[str, str | Expr] | None = None,
    dialect: _DialectType = None,
    scope: Any = None,
    trim_selects: bool = True,
    copy: bool = True,
    on_node: Callable[..., Any] | None = None,
    **kwargs: Any,
) -> Node:
    """The column lineage of `column`, an output of the query `sql`."""
@overload
def lineage(
    column: None,
    sql: str | Expr,
    schema: dict[str, Any] | Schema | None,
    sources: Mapping[str, str | Expr] | None = None,
    dialect: _DialectType = None,
    scope: Any = None,
    trim_selects: bool = True,
    copy: bool = True,
    on_node: Callable[..., Any] | None = None,
    **kwargs: Any,
) -> dict[str, Node]:
    """The column lineage of every output of the query `sql`."""
