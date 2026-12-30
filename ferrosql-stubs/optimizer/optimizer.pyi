from collections.abc import Callable, Sequence
from typing import Any

from ferrosql import _DialectType, _Sql
from ferrosql.exp import Expr, Expression
from ferrosql.schema import Schema

RULES: tuple[Callable[..., Any], ...]

def optimize(
    expression: _Sql,
    schema: dict[str, Any] | Schema | None = None,
    db: str | Expr | None = None,
    catalog: str | Expr | None = None,
    dialect: _DialectType = None,
    rules: Sequence[Callable[..., Any]] = ...,
    sql: str | None = None,
    copy: bool = True,
    **kwargs: Any,
) -> Expression:
    """Rewrites a query into a canonical form with qualified columns, by running `rules`."""
