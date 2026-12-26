"""Run by test_hardening_robustness.py in its own process: every case ends in a result or a catchable error.

Reads `[[name, dialect, sql], ...]` from stdin and runs each step on a thread with a small stack.
"""

import json
import logging
import sys
import threading

try:
    import resource

    resource.setrlimit(resource.RLIMIT_AS, (3 << 30, 3 << 30))
except (ImportError, ValueError, OSError):
    pass

import ferrosql
from ferrosql.optimizer import optimize

SCHEMA = {"t": {"x": "INT", "a": "INT", "b": "TEXT"}}
STEPS = {
    "parse": lambda sql, dialect: ferrosql.parse(sql, dialect),
    "generate": lambda sql, dialect: [e.sql("databricks") for e in ferrosql.parse(sql, dialect) if e],
    "optimize": lambda sql, dialect: optimize(ferrosql.parse_one(sql, dialect), schema=SCHEMA, dialect=dialect),
    "lineage": lambda sql, dialect: ferrosql.partial_lineage(sql, SCHEMA, dialect),
    "blocks": lambda sql, dialect: ferrosql.query_blocks(sql, SCHEMA, dialect),
    "format": lambda sql, dialect: ferrosql.format_sql(sql, dialect),
    "tokenize": lambda sql, dialect: ferrosql.tokenize(sql, dialect),
}
failures = []


def run(name, dialect, sql):
    for step, call in STEPS.items():
        try:
            call(sql, dialect)
        except (ferrosql.SqlglotError, ValueError, RecursionError):
            pass
        except BaseException as error:
            failures.append(f"{name} {step}: {type(error).__name__} {str(error)[:200]} for {sql[:200]!r}")


logging.disable(logging.CRITICAL)
cases = json.load(sys.stdin)
threading.stack_size(512 * 1024)
for case in cases:
    # The last line of stderr names the case that took the process down.
    print(repr(case)[:500], file=sys.stderr, flush=True)
    thread = threading.Thread(target=run, args=case)
    thread.start()
    thread.join()
print(json.dumps(failures[:20]))
