"""Executor inputs that sqlglot answers with an internal Python error."""

import pytest

from ferrosql.errors import ExecuteError
from ferrosql.executor import execute


@pytest.mark.parametrize(("tail", "got"), [("LIMIT -1", "-1"), ("LIMIT NULL", "NULL"), ("LIMIT 1 OFFSET -1", "-1")])
def test_limit_that_is_no_count_is_an_execute_error(tail: str, got: str) -> None:
    with pytest.raises(ExecuteError, match=f"non-negative integer literal, got {got}"):
        execute(f"SELECT a FROM t {tail}", tables={"t": [{"a": 1}]})
