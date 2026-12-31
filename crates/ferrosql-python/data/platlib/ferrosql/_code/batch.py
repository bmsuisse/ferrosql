"""Batches and async forms. sqlglot has neither.

A batch equals the loop over its items, in order, but runs on `threads` threads (0: one per CPU)
with the GIL released. With `return_errors`, an item that fails gives its exception instead of
failing the batch. Custom dialects and schemas run serially.

The `a*` functions are awaitables of the tokio runtime. Cancelling one drops a job that has not
started; a running job finishes unobserved.
"""

import os
from asyncio import to_thread
from contextvars import ContextVar, copy_context

__all__ = [
    "transpile_many",
    "parse_many",
    "optimize_many",
    "atranspile",
    "aparse",
    "aparse_one",
    "aoptimize",
    "aexecute",
    "atranspile_many",
    "aparse_many",
    "aoptimize_many",
]


def _each(one, sqls, return_errors):
    found = []
    for sql in sqls:
        try:
            found.append(one(sql))
        except Exception as error:
            if not return_errors:
                raise
            found.append(error)
    return found


def transpile_many(
    sqls, read=None, write=None, identity=True, error_level=None, *, threads=0, return_errors=False,
    **opts,
):
    """`[transpile(sql, read, write, ...) for sql in sqls]`."""
    sqls = list(sqls)
    settings = (read, write, identity, error_level)
    found = _transpile_many(sqls, settings, threads, return_errors, opts)
    if found is None:
        return _each(
            lambda sql: transpile(sql, read, write, identity, error_level, **opts),
            sqls,
            return_errors,
        )
    return found


def parse_many(sqls, read=None, dialect=None, *, threads=0, return_errors=False, **opts):
    """`[parse_one(sql, read=read, ...) for sql in sqls]`."""
    sqls, read = list(sqls), read or dialect
    found = _parse_many(sqls, read, threads, return_errors, opts)
    if found is None:
        return _each(lambda sql: parse_one(sql, read=read, **opts), sqls, return_errors)
    return found


def optimize_many(sqls, schema=None, dialect=None, *, threads=0, return_errors=False, **kwargs):
    """`[optimize(sql, schema=schema, dialect=dialect, ...) for sql in sqls]`. Other arguments of
    `optimize`, `rules` among them, run serially."""
    sqls = list(sqls)
    found = None
    if not kwargs and all(isinstance(sql, str) for sql in sqls):
        found = _optimize_many(sqls, schema, dialect, threads, return_errors)
    if found is None:
        from ferrosql.optimizer import optimize

        return _each(
            lambda sql: optimize(sql, schema=schema, dialect=dialect, **kwargs),
            sqls,
            return_errors,
        )
    return found


def _optimize(expression, schema=None, dialect=None, **kwargs):
    """`optimize`, by way of the core where it releases the GIL."""
    if isinstance(expression, str) and not kwargs:
        return optimize_many([expression], schema, dialect)[0]
    from ferrosql.optimizer import optimize

    return optimize(expression, schema=schema, dialect=dialect, **kwargs)


def _execute(*args, **kwargs):
    from ferrosql.executor import execute

    return execute(*args, **kwargs)


_PID = None  # the process that started the runtime: its threads do not survive a fork
_IN_JOB = ContextVar("ferrosql_in_job", default=False)


def _job(function, *args, **kwargs):
    _IN_JOB.set(True)
    return function(*args, **kwargs)


def _async(name, function, pooled=True):
    async def run(*args, **kwargs):
        global _PID
        # A forked child has no runtime threads, and a job that waits for another may wait for ever
        if _IN_JOB.get() or _PID not in (None, os.getpid()):
            return await to_thread(function, *args, **kwargs)
        _PID = os.getpid()
        return await _spawn(pooled, copy_context().run, _job, function, *args, **kwargs)

    run.__name__ = run.__qualname__ = name
    run.__doc__ = f"`{name[1:]}` as an awaitable."
    return run


atranspile = _async("atranspile", transpile)
aparse = _async("aparse", parse)
aparse_one = _async("aparse_one", parse_one)
aoptimize = _async("aoptimize", _optimize)
aexecute = _async("aexecute", _execute)
atranspile_many = _async("atranspile_many", transpile_many, False)
aparse_many = _async("aparse_many", parse_many, False)
aoptimize_many = _async("aoptimize_many", optimize_many, False)
