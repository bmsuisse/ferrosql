"""The `a*` functions and batches where threads run out or are gone."""

import asyncio
import os
import subprocess
import sys

import pytest

import ferrosql

# Each runs in its own interpreter: the failure is a hang
NESTED = """
import asyncio, ferrosql
from ferrosql.executor.env import ENV

ENV["UDF"] = lambda _: asyncio.run(ferrosql.atranspile("SELECT 1"))[0]
jobs = 2 * (__import__("os").cpu_count() or 1)

async def main():
    query = ferrosql.aexecute
    found = await asyncio.gather(*(query("SELECT udf(a) FROM t", tables={"t": [{"a": 1}]}) for _ in range(jobs)))
    assert [table.rows for table in found] == [[("SELECT 1",)]] * jobs

asyncio.run(main())
"""

FORKED = """
import asyncio, os, ferrosql

assert asyncio.run(ferrosql.atranspile("SELECT 1")) == ["SELECT 1"]
child = os.fork()
if child == 0:
    os._exit(asyncio.run(ferrosql.atranspile("SELECT 2")) != ["SELECT 2"])
assert os.waitpid(child, 0)[1] == 0
"""


@pytest.mark.parametrize(
    "code",
    [
        NESTED,
        pytest.param(FORKED, marks=pytest.mark.skipif(not hasattr(os, "fork"), reason="no fork")),
    ],
    ids=["nested", "forked"],
)
def test_awaitables_do_not_hang(code):
    subprocess.run([sys.executable, "-W", "ignore", "-c", code], check=True, timeout=60)


def test_parse_many_into():
    into = ferrosql.exp.Column
    assert ferrosql.parse_many(["a"], into=into) == [ferrosql.parse_one("a", into=into)]


def test_optimize_many_takes_expressions():
    tree = ferrosql.parse_one("SELECT a FROM t")
    schema = {"t": {"a": "int"}}
    assert ferrosql.optimize_many([tree], schema) == ferrosql.optimize_many([tree.sql()], schema)
