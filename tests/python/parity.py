"""Shared by the coverage tests: an outcome of real sqlglot, computed at run time, against ferrosql's.

Needs `ferrosql` importable and SQLGLOT_CHECKOUT naming a sqlglot checkout at the pinned commit.
"""

import logging
import os
import sys

sys.path.insert(0, os.environ["SQLGLOT_CHECKOUT"])
logging.disable(logging.CRITICAL)

import ferrosql  # noqa: E402, F401
import sqlglot  # noqa: E402, F401

SQLGLOT_ERRORS = ("ParseError", "TokenError", "UnsupportedError", "OptimizeError", "SchemaError")


def outcome(function, *args, **kwargs):
    try:
        return "ok", function(*args, **kwargs)
    except Exception as e:  # noqa: BLE001
        name = type(e).__name__
        # ferrosql does not copy sqlglot's internal crashes (AGENTS.md): only "it raised" is compared
        return "error", name if name in SQLGLOT_ERRORS else "other"


class Differences:
    """Collects mismatches, so one test reports all of them."""

    def check(self, case, expected, got):
        # where sqlglot crashes, the port may do anything but crash itself (a Rust panic still fails)
        if expected == ("error", "other"):
            return
        with self.subTest(case=case):
            self.assertEqual(got, expected)
