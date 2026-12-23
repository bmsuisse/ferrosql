#!/usr/bin/env python3
"""Replay recorded conformance cases through a real sqlglot checkout.

Usage:
    uv run --no-project --python 3.13 --with python-dateutil --with duckdb \
        --with pandas --with numpy --with pytz \
        python tools/oracle/replay.py <sqlglot-checkout> [cases.jsonl] [--failures out.jsonl]

Each case is re-run with the same public calls and test helpers that the sqlglot
suite uses (test helper functions are imported from the checkout's own tests/
package). Prints how many recorded expectations reproduce, grouped by op. Exit
status is 0 when the replay ran; the score is the report. Never writes into the
checkout.
"""

from __future__ import annotations

import importlib
import json
import logging
import os
import sys
from collections import Counter, defaultdict

DEFAULT_CASES = os.path.join(
    os.path.dirname(os.path.abspath(__file__)), "..", "..", "conformance", "cases.jsonl"
)
# check_file opts that are bookkeeping, not keyword arguments of the optimizer call.
CHECK_FILE_BOOKKEEPING = {"file", "func", "title", "pretty", "execute"}


def resolve(dotted: str):
    """Resolve a recorded `module.qualname` to the live object in the checkout."""
    parts = dotted.split(".")
    for i in range(len(parts), 0, -1):
        try:
            obj = importlib.import_module(".".join(parts[:i]))
        except ImportError:
            continue
        for attr in parts[i:]:
            obj = getattr(obj, attr)
        return obj
    raise ImportError(f"cannot resolve {dotted}")


def _sets(value):
    """MappingSchema.visible holds sets of column names; JSON stores them as lists."""
    if isinstance(value, dict):
        return {k: _sets(v) for k, v in value.items()}
    if isinstance(value, list):
        return set(value)
    return value


def _revive(value, exp, MappingSchema):
    """Undo the recorder's tagged encodings for DataType and MappingSchema."""
    if isinstance(value, dict):
        if set(value) == {"$datatype"}:
            d = value["$datatype"]
            return exp.DataType.build(d["sql"], nullable=d["nullable"])
        if set(value) == {"$schema"}:
            body = value["$schema"]
            return MappingSchema(
                _revive(body["mapping"], exp, MappingSchema),
                visible=_sets(body.get("visible", {})),
                dialect=body.get("dialect"),
            )
        return {k: _revive(v, exp, MappingSchema) for k, v in value.items()}
    if isinstance(value, list):
        return [_revive(v, exp, MappingSchema) for v in value]
    return value


def _kwargs(opts: dict, exp, ErrorLevel, MappingSchema) -> dict:
    kw = _revive(dict(opts), exp, MappingSchema)
    if "into" in kw:
        names = kw["into"]
        kw["into"] = (
            [getattr(exp, n) for n in names] if isinstance(names, list) else getattr(exp, names)
        )
    for key in ("error_level", "unsupported_level"):
        if kw.get(key) is not None:
            kw[key] = ErrorLevel(kw[key])
    return kw


def _token_to_dict(token) -> dict:
    return {
        "token_type": token.token_type.name,
        "text": token.text,
        "line": token.line,
        "col": token.col,
        "start": token.start,
        "end": token.end,
        "comments": list(token.comments),
    }


class Replayer:
    def __init__(self, checkout: str):
        sys.dont_write_bytecode = True
        sys.path.insert(0, checkout)
        import sqlglot
        from sqlglot import exp
        from sqlglot.dialects.dialect import Dialect
        from sqlglot.errors import ErrorLevel
        from sqlglot.schema import MappingSchema

        self.sqlglot = sqlglot
        self.exp = exp
        self.Dialect = Dialect
        self.ErrorLevel = ErrorLevel
        self.MappingSchema = MappingSchema
        self.sqlglot_parse_one = sqlglot.parse_one
        self.sqlglot_transpile = sqlglot.transpile
        # sqlglot logs through the "sqlglot" logger; keep stderr quiet, capture on demand.
        logging.getLogger("sqlglot").addHandler(logging.NullHandler())
        self._conn = None

    def kw(self, opts: dict) -> dict:
        return _kwargs(opts, self.exp, self.ErrorLevel, self.MappingSchema)

    def duckdb_conn(self):
        # Reuse the checkout's own fixture tables (TestOptimizer.setUpClass builds them).
        if self._conn is None:
            from tests.test_optimizer import TestOptimizer

            TestOptimizer.setUpClass()
            self._conn = TestOptimizer.conn
        return self._conn

    # Each op returns a dict of the expectation keys it produces, or raises.

    def parse_one(self, c: dict) -> dict:
        sql = self.sqlglot_parse_one(c["input"], read=c["read"], **self.kw(c["opts"]))
        return {"sql": sql.sql(dialect=c["read"], unsupported_level=self.ErrorLevel.IGNORE)}

    def transpile(self, c: dict) -> dict:
        out = self.sqlglot_transpile(
            c["input"], read=c["read"], write=c["write"], **self.kw(c["opts"])
        )
        return {"sql": out[0] if len(out) == 1 else list(out)}

    def tokenize(self, c: dict) -> dict:
        dialect = self.Dialect.get_or_raise(c["read"])
        if c["opts"].get("tokenizer") == "jsonpath":
            tokens = dialect.jsonpath_tokenizer().tokenize(c["input"])
        else:
            tokens = dialect.tokenize(c["input"])
        return {"tokens": [_token_to_dict(t) for t in tokens]}

    def validate_identity(self, c: dict) -> dict:
        opts = c["opts"]
        logger = logging.getLogger("sqlglot")
        messages: list[str] = []

        class Capture(logging.Handler):
            def emit(self, record):
                messages.append(record.getMessage())

        handler = Capture(logging.INFO)
        old_level = logger.level
        if opts.get("check_command_warning"):
            logger.addHandler(handler)
            logger.setLevel(logging.INFO)
        try:
            expression = self.sqlglot_parse_one(c["input"], read=c["read"])
        finally:
            logger.removeHandler(handler)
            logger.setLevel(old_level)
        sql = expression.sql(
            dialect=c["write"], pretty=opts.get("pretty", False), identify=opts.get("identify", False)
        )
        out = {"sql": sql}
        if opts.get("check_command_warning"):
            want = f"'{c['input'][:100]}' contains unsupported syntax"
            # Mirrors assertLogs: the first captured record must contain the text.
            out["warning"] = (
                want if messages and want in messages[0] else (messages[0] if messages else None)
            )
        return out

    def validate_all(self, c: dict) -> dict:
        opts = c["opts"]
        direction = opts.get("direction")
        pretty, identify = opts.get("pretty", False), opts.get("identify", False)
        if direction is None:
            # parse_only: the test only asserts that the main SQL parses.
            self.sqlglot_parse_one(c["input"], read=c["read"])
            return {"parses": True}
        if direction == "read":
            sql = self.sqlglot_parse_one(c["input"], read=c["read"]).sql(
                c["write"],
                unsupported_level=self.ErrorLevel.IGNORE,
                pretty=pretty,
                identify=identify,
            )
            return {"sql": sql}
        if direction == "write":
            expression = self.sqlglot_parse_one(c["input"], read=c["read"])
            if opts.get("unsupported_level") == "RAISE":
                expression.sql(c["write"], unsupported_level=self.ErrorLevel.RAISE)
                return {}
            sql = expression.sql(
                c["write"],
                unsupported_level=self.ErrorLevel.IGNORE,
                pretty=pretty,
                identify=identify,
            )
            return {"sql": sql}
        raise ValueError(f"unknown direction {direction}")

    def validate(self, c: dict) -> dict:
        opts = c["opts"]
        if "transform" in opts:
            from sqlglot import exp

            fn = resolve(opts["transform"])
            source = c.get("input_tree")
            source = exp.Expr.load(source) if source is not None else c["input"]
            expression = exp.maybe_parse(source, dialect=c["read"])
            return {"sql": expression.transform(fn).sql(dialect=c["read"])}
        out = self.sqlglot_transpile(c["input"], read=c["read"], write=c["write"], **self.kw(opts))
        return {"sql": out[0]}

    def check_file(self, c: dict) -> dict:
        opts = c["opts"]
        func = resolve(opts["func"])
        kwargs = _revive(
            {k: v for k, v in opts.items() if k not in CHECK_FILE_BOOKKEEPING},
            self.exp,
            self.MappingSchema,
        )
        if "rules" in kwargs:
            kwargs["rules"] = [resolve(name) for name in kwargs["rules"]]
        if c["read"]:
            kwargs["dialect"] = c["read"]
        optimized = func(self.sqlglot_parse_one(c["input"], read=c["read"]), **kwargs)
        # Same structural check as tests/test_optimizer.py parse_and_optimize.
        for node in optimized.walk():
            for arg_key, arg in node.args.items():
                for child in arg if isinstance(arg, list) else [arg]:
                    if isinstance(child, self.exp.Expr):
                        assert child.arg_key == arg_key, f"{child.sql()} isn't {arg_key}"
                        assert child.parent is node, f"{child.sql()} isn't a child of its parent"
        actual = optimized.sql(pretty=opts.get("pretty", False), dialect=c["read"])
        if actual != c["expect"]["sql"] or not opts.get("execute"):
            return {"sql": actual}
        # Same comparison as the test's execute branch, on the checkout's duckdb fixtures.
        import pandas.testing

        conn = self.duckdb_conn()
        frames = []
        for expression in (self.sqlglot_parse_one(c["input"], read=c["read"]), optimized):
            if not isinstance(expression, (self.exp.Query, self.exp.Values)):
                expression = self.exp.select(self.exp.alias_(expression, "_col_0"))
            frames.append(conn.execute(expression.sql(dialect="duckdb")).df())
        pandas.testing.assert_frame_equal(*frames)
        return {"sql": actual}


OPS = {
    "parse_one": "parse_one",
    "transpile": "transpile",
    "tokenize": "tokenize",
    "validate_identity": "validate_identity",
    "validate_all": "validate_all",
    "validate": "validate",
    "check_file": "check_file",
}


def replay_case(rep: Replayer, c: dict) -> tuple[bool, str]:
    expect = c["expect"]
    try:
        actual = getattr(rep, OPS[c["op"]])(c)
    except Exception as exc:  # noqa: BLE001 - sqlglot errors are the data here
        if "error" in expect:
            if type(exc).__name__ == expect["error"]:
                return True, ""
            return False, f"expected {expect['error']}, got {type(exc).__name__}: {str(exc)[:160]}"
        return False, f"unexpected {type(exc).__name__}: {str(exc)[:160]}"
    if "error" in expect:
        return False, f"expected {expect['error']}, no error"
    for key, want in expect.items():
        if actual.get(key) != want:
            return False, f"{key}: want {str(want)[:120]!r}, got {str(actual.get(key))[:120]!r}"
    return True, ""


def main(argv: list[str]) -> int:
    failures_path = None
    args = []
    it = iter(argv[1:])
    for a in it:
        if a == "--failures":
            failures_path = next(it)
        else:
            args.append(a)
    if not args or len(args) > 2:
        print(__doc__, file=sys.stderr)
        return 2
    checkout = os.path.abspath(args[0])
    cases_path = os.path.abspath(args[1] if len(args) == 2 else DEFAULT_CASES)

    rep = Replayer(checkout)
    total: Counter[str] = Counter()
    ok: Counter[str] = Counter()
    failed_samples: dict[str, list[tuple[str, str]]] = defaultdict(list)
    failure_lines: list[str] = []

    with open(cases_path, encoding="utf-8") as f:
        for line in f:
            c = json.loads(line)
            op = c["op"]
            total[op] += 1
            passed, reason = replay_case(rep, c)
            if passed:
                ok[op] += 1
                continue
            failed_samples[op].append((c["id"], reason))
            if failures_path:
                failure_lines.append(json.dumps({"id": c["id"], "op": op, "reason": reason}))

    if failures_path:
        with open(failures_path, "w", encoding="utf-8") as out:
            out.write("\n".join(failure_lines) + "\n")

    print(f"Replayed {sum(total.values())} recorded cases against {checkout}")
    print(f"{'op':<20}{'reproduced':>12}{'total':>9}{'pct':>9}")
    for op in sorted(total):
        pct = 100.0 * ok[op] / total[op]
        print(f"{op:<20}{ok[op]:>12}{total[op]:>9}{pct:>8.2f}%")
    grand_ok, grand = sum(ok.values()), sum(total.values())
    print(f"{'total':<20}{grand_ok:>12}{grand:>9}{100.0 * grand_ok / grand:>8.2f}%")
    for op in sorted(failed_samples):
        print(f"\n{op}: {len(failed_samples[op])} not reproduced (first 5)")
        for case_id, reason in failed_samples[op][:5]:
            print(f"  {case_id}\n    {reason}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
