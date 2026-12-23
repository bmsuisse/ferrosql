#!/usr/bin/env python3
"""Replay recorded conformance cases through a real sqlglot checkout.

Usage:
    uv run --no-project --python 3.13 --with python-dateutil --with duckdb \
        --with pandas --with numpy --with pytz \
        python tools/oracle/replay.py <sqlglot-checkout> [cases.jsonl] [--failures out.jsonl]

Each case is re-run with the same public calls and test helpers that the sqlglot
suite uses (test helper functions are imported from the checkout's own tests/
package). Prints how many recorded expectations reproduce, grouped by op. Exit
status is 1 when any case does not reproduce. Never writes into the checkout.

Some cases ran under patched process state (`env`) or with a dialect or function
class that the test defines inline; `_environment` and `_custom_dialects` restate those.
"""

from __future__ import annotations

import contextlib
import importlib
import json
import logging
import os
import sys
from collections import Counter, defaultdict
from unittest import mock

DEFAULT_CASES = os.path.join(
    os.path.dirname(os.path.abspath(__file__)), "..", "..", "conformance", "cases.jsonl"
)
# check_file opts that are bookkeeping, not keyword arguments of the optimizer call.
CHECK_FILE_BOOKKEEPING = {"file", "func", "title", "pretty", "execute", "passes"}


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
                normalize=body.get("normalize", True),
                udf_mapping=body.get("udf_mapping"),
            )
        if set(value) == {"$tree"}:
            return common.load(value["$tree"])
        return {k: _revive(v, exp, MappingSchema) for k, v in value.items()}
    if isinstance(value, list):
        return [_revive(v, exp, MappingSchema) for v in value]
    return value


def _kwargs(opts: dict, exp, ErrorLevel, MappingSchema) -> dict:
    kw = _revive(dict(opts), exp, MappingSchema)
    if "into" in kw:
        names = kw["into"]
        kw["into"] = (
            [getattr(exp, n) for n in names]
            if isinstance(names, list)
            else getattr(exp, names)
        )
    for key in ("error_level", "unsupported_level"):
        if kw.get(key) is not None:
            kw[key] = ErrorLevel(kw[key])
    return kw


def _custom_dialects():
    """Dialects that tests define inline; defining them registers their names."""
    from sqlglot import exp
    from sqlglot.dialects import Dialect, DuckDB, Snowflake
    from sqlglot.parsers.snowflake import SnowflakeParser

    class MyDialect(Dialect):
        class Parser(SnowflakeParser):
            FUNCTIONS = {
                **SnowflakeParser.FUNCTIONS,
                "DOUBLE_IT": lambda args: exp.Mul(
                    this=exp.Literal.number(2),
                    expression=args[0] if args else exp.Null(),
                ),
            }

    class CustomDuckDB(DuckDB):
        DATE_PART_MAPPING = {**DuckDB.DATE_PART_MAPPING, "ISO_WK": "WEEK"}

    class CustomSnowflake(Snowflake):
        DATE_PART_MAPPING = {**Snowflake.DATE_PART_MAPPING, "ISO_WK": "WEEKISO"}


def _environment(name: str):
    """The process state a test had patched while the case was recorded (`case["env"]`)."""
    from sqlglot import exp
    from sqlglot.dialects import Snowflake
    from sqlglot.parser import Parser
    from sqlglot.parsers.snowflake import SnowflakeParser

    if name == "pretty":
        return mock.patch("sqlglot.pretty", True)
    if name == "abs_recursion":
        return mock.patch.dict(
            Parser.FUNCTIONS, {"ABS": mock.Mock(side_effect=RecursionError)}
        )
    if name == "snowflake_my_custom_func":

        class CustomSnowflakeParser(SnowflakeParser):
            FUNCTIONS = {
                **SnowflakeParser.FUNCTIONS,
                "MY_CUSTOM_FUNC": exp.Length.from_arg_list,
            }

        return mock.patch.object(Snowflake, "parser_class", CustomSnowflakeParser)
    if name in ("special_udf", "special_udf_varargs"):
        var_args = name == "special_udf_varargs"

        class SpecialUdf(exp.Expression, exp.Func):
            arg_types = {"a": True, "expressions" if var_args else "b": False}
            is_var_len_args = var_args

        return mock.patch.dict(
            SnowflakeParser.FUNCTIONS, {"SPECIAL_UDF": SpecialUdf.from_arg_list}
        )
    raise ValueError(f"unknown environment {name}")


class Replayer:
    def __init__(self, checkout: str):
        sys.dont_write_bytecode = True
        sys.path.insert(0, checkout)
        sys.path.insert(1, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
        global common
        import common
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
        # sqlglot logs through the "sqlglot" logger; keep stderr quiet, capture on demand.
        logging.getLogger("sqlglot").addHandler(logging.NullHandler())
        _custom_dialects()
        self._conn = None

    def kw(self, opts: dict) -> dict:
        return _kwargs(opts, self.exp, self.ErrorLevel, self.MappingSchema)

    def revive(self, value):
        return _revive(value, self.exp, self.MappingSchema)

    def duckdb_conn(self):
        # Reuse the checkout's own fixture tables (TestOptimizer.setUpClass builds them).
        if self._conn is None:
            from tests.test_optimizer import TestOptimizer

            TestOptimizer.setUpClass()
            self._conn = TestOptimizer.conn
        return self._conn

    def source(self, c: dict):
        """The tree a `generate` or `assert_duckdb_sql` case starts from."""
        opts = c["opts"]
        if opts.get("from_tree"):
            node = common.load(c["input"])
        else:
            kw = self.kw(
                {
                    k: v
                    for k, v in opts.items()
                    if k not in ("gen", "path", "index", "from_tree")
                }
            )
            if "index" in opts:
                node = self.sqlglot.parse(c["input"], read=c["read"], **kw)[
                    opts["index"]
                ]
            else:
                node = self.sqlglot.parse_one(c["input"], read=c["read"], **kw)
        return common.follow(node, opts.get("path", []))

    # Each op returns a dict of the expectation keys it produces, or raises.

    def parse_one(self, c: dict) -> dict:
        node = self.sqlglot.parse_one(c["input"], read=c["read"], **self.kw(c["opts"]))
        out = {"tree": common.tree(node)}
        try:
            out["sql"] = node.sql(
                dialect=c["read"], unsupported_level=self.ErrorLevel.IGNORE
            )
        except Exception as exc:  # noqa: BLE001 - the error is the recorded data
            out["sql_error"] = common.error_dict(exc)
        return out

    def parse(self, c: dict) -> dict:
        trees = self.sqlglot.parse(c["input"], read=c["read"], **self.kw(c["opts"]))
        return {
            "trees": [common.tree(t) for t in trees],
            "sql": [t and t.sql(dialect=c["read"]) for t in trees],
        }

    def generate(self, c: dict) -> dict:
        node = self.source(c)
        # Only the generation is recorded: the source's own logs belong to its case.
        with common.capture_logs() as logs:
            sql = node.sql(dialect=c["write"], **self.kw(c["opts"]["gen"]))
        return {"sql": sql, "logs": logs}

    def assert_duckdb_sql(self, c: dict) -> dict:
        from tests.dialects.test_dialect import Validator

        checks = {
            k: c["expect"][k]
            for k in ("includes", "excludes", "chr_chars")
            if k in c["expect"]
        }
        sql = Validator().assert_duckdb_sql(self.source(c), **checks)
        return {"sql": sql, **checks}

    def transpile(self, c: dict) -> dict:
        out = self.sqlglot.transpile(
            c["input"], read=c["read"], write=c["write"], **self.kw(c["opts"])
        )
        return {"sql": out[0] if len(out) == 1 else list(out)}

    def tokenize(self, c: dict) -> dict:
        dialect = self.Dialect.get_or_raise(c["read"])
        if c["opts"].get("tokenizer") == "jsonpath":
            tokenizer = dialect.jsonpath_tokenizer()
        else:
            tokenizer = dialect.tokenizer()
        try:
            tokens = tokenizer.tokenize(c["input"])
        except Exception as exc:
            exc.partial_tokens = [common.token_dict(t) for t in tokenizer.tokens]
            raise
        return {"tokens": [common.token_dict(t) for t in tokens]}

    def validate_identity(self, c: dict) -> dict:
        opts = c["opts"]
        with common.capture_logs() as logs:
            expression = self.sqlglot.parse_one(c["input"], read=c["read"])
        sql = expression.sql(
            dialect=c["write"],
            pretty=opts.get("pretty", False),
            identify=opts.get("identify", False),
        )
        out = {"sql": sql, "tree": common.tree(expression)}
        if opts.get("check_command_warning"):
            want = f"'{c['input'][:100]}' contains unsupported syntax"
            # Mirrors assertLogs: the first captured record must contain the text.
            out["warning"] = want if logs and want in logs[0][1] else (logs[:1] or None)
        return out

    def validate_all(self, c: dict) -> dict:
        opts = c["opts"]
        direction = opts.get("direction")
        pretty, identify = opts.get("pretty", False), opts.get("identify", False)
        expression = self.sqlglot.parse_one(c["input"], read=c["read"])
        out = {"tree": common.tree(expression)}
        if direction is None:
            # parse_only: the test asserts that the main SQL parses.
            return {**out, "parses": True}
        if direction not in ("read", "write"):
            raise ValueError(f"unknown direction {direction}")
        if direction == "write" and opts.get("unsupported_level") == "RAISE":
            expression.sql(c["write"], unsupported_level=self.ErrorLevel.RAISE)
            return out
        out["sql"] = expression.sql(
            c["write"],
            unsupported_level=self.ErrorLevel.IGNORE,
            pretty=pretty,
            identify=identify,
        )
        return out

    def validate_transpile(self, c: dict) -> dict:
        expression = self.sqlglot.parse_one(c["input"], read=c["read"])
        return {
            "sql": expression.sql(dialect=c["write"]),
            "tree": common.tree(expression),
        }

    def validate(self, c: dict) -> dict:
        opts = c["opts"]
        if "transform" in opts:
            fn = resolve(opts["transform"])
            source = c.get("input_tree")
            source = self.exp.Expr.load(source) if source is not None else c["input"]
            expression = self.exp.maybe_parse(source, dialect=c["read"])
            return {"sql": expression.transform(fn).sql(dialect=c["read"])}
        out = self.sqlglot.transpile(
            c["input"], read=c["read"], write=c["write"], **self.kw(opts)
        )
        return {"sql": out[0]}

    def annotate_types(self, c: dict) -> dict:
        from sqlglot.optimizer.annotate_types import annotate_types

        node = annotate_types(common.load(c["input"]), **self.kw(c["opts"]))
        return {"tree": common.tree(node)}

    def jsonpath(self, c: dict) -> dict:
        from sqlglot.jsonpath import parse

        node = parse(c["input"], dialect=c["read"])
        return {"tree": common.tree(node), "sql": node.sql()}

    def serde(self, c: dict) -> dict:
        node = common.load(c["input"])
        return {"tree": common.tree(node), "roundtrip": common.dump(node) == c["input"]}

    def lineage(self, c: dict) -> dict:
        from sqlglot.lineage import lineage

        kwargs = self.revive(c["opts"])
        column, schema, sources = (
            kwargs.pop(k) for k in ("column", "schema", "sources")
        )
        result = lineage(
            column,
            self.revive(c["input"]),
            schema,
            sources,
            dialect=c["read"],
            **kwargs,
        )
        return {"graph": common.lineage_graph(result, c["read"])}

    def diff(self, c: dict) -> dict:
        from sqlglot.diff import diff

        source, target = (common.load(payload) for payload in c["input"])
        kwargs = self.revive(c["opts"])
        if "matchings" in kwargs:
            kwargs["matchings"] = [
                (common.follow(source, a), common.follow(target, b))
                for a, b in kwargs["matchings"]
            ]
        return {"edits": common.diff_edits(diff(source, target, **kwargs))}

    def anonymize(self, c: dict) -> dict:
        from sqlglot.anonymize import anonymize

        given = c["input"]
        if not isinstance(given, str):
            given = [self.token(t) for t in given]
        return {"tokens": [common.token_dict(t) for t in anonymize(given, c["read"])]}

    def anonymize_render(self, c: dict) -> dict:
        from sqlglot.anonymize import render

        tokens = [self.token(t) for t in c["opts"]["tokens"]]
        return {"sql": render(c["input"], tokens, c["read"])}

    def token(self, data: dict):
        from sqlglot.tokens import Token, TokenType

        fields = {**data, "token_type": TokenType[data["token_type"]]}
        return Token(**{**fields, "comments": list(data["comments"])})

    def schema(self, c: dict) -> dict:
        init = self.revive(c["input"]["init"])
        if "visible" in init:
            init["visible"] = _sets(init["visible"])
        schema = self.MappingSchema(**init)
        for args, kwargs in c["input"]["add_table"]:
            schema.add_table(*self.revive(args), **self.revive(kwargs))
        args, kwargs = c["opts"]["args"]
        result = getattr(schema, c["opts"]["method"])(
            *self.revive(args), **self.revive(kwargs)
        )
        return {"result": common.schema_result(result)}

    def check_file(self, c: dict) -> dict:
        opts = c["opts"]
        func = resolve(opts["func"])
        kwargs = self.revive(
            {k: v for k, v in opts.items() if k not in CHECK_FILE_BOOKKEEPING}
        )
        if "rules" in kwargs:
            kwargs["rules"] = [resolve(name) for name in kwargs["rules"]]
        if c["read"]:
            kwargs["dialect"] = c["read"]
        optimized = func(self.sqlglot.parse_one(c["input"], read=c["read"]), **kwargs)
        # Same structural check as tests/test_optimizer.py parse_and_optimize.
        for node in optimized.walk():
            for arg_key, arg in node.args.items():
                for child in arg if isinstance(arg, list) else [arg]:
                    if isinstance(child, self.exp.Expr):
                        assert child.arg_key == arg_key, (
                            f"{child.sql()} isn't {arg_key}"
                        )
                        assert child.parent is node, (
                            f"{child.sql()} isn't a child of its parent"
                        )
        actual = {
            "sql": optimized.sql(pretty=opts.get("pretty", False), dialect=c["read"])
        }
        actual["tree_links"] = True
        if actual["sql"] != c["expect"]["sql"] or not opts.get("execute"):
            return actual
        # Same comparison as the test's execute branch, on the checkout's duckdb fixtures.
        import pandas.testing

        conn = self.duckdb_conn()
        queries = []
        for expression in (
            self.sqlglot.parse_one(c["input"], read=c["read"]),
            optimized,
        ):
            if not isinstance(expression, (self.exp.Query, self.exp.Values)):
                expression = self.exp.select(self.exp.alias_(expression, "_col_0"))
            queries.append(expression.sql(dialect="duckdb"))
        pandas.testing.assert_frame_equal(*[conn.execute(q).df() for q in queries])
        actual["rows"] = common.rows(conn, queries[0])
        return actual


def replay_case(rep: Replayer, c: dict) -> tuple[bool, str]:
    expect = c["expect"]
    env = c.get("env")
    try:
        with _environment(env) if env else contextlib.nullcontext():
            with common.capture_logs() as logs:
                actual = getattr(rep, c["op"])(c)
    except Exception as exc:  # noqa: BLE001 - sqlglot errors are the data here
        if "error" not in expect:
            return False, f"unexpected {type(exc).__name__}: {str(exc)[:160]}"
        actual = common.error_dict(exc)
        if hasattr(exc, "partial_tokens"):
            actual["tokens"] = exc.partial_tokens
    else:
        if "error" in expect:
            return False, f"expected {expect['error']}, no error"
    # check_file and validate_all pairs are recorded without logs.
    if c["op"] not in ("check_file", "validate_all") or "logs" in expect:
        actual.setdefault("logs", logs)
    if not actual.get("logs"):
        actual.pop("logs", None)
    for key in sorted(set(expect) | ({"logs"} & set(actual))):
        want, got = expect.get(key), actual.get(key)
        if got != want:
            return False, f"{key}: want {str(want)[:120]!r}, got {str(got)[:120]!r}"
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
    # Match the recorder: sqlglot iterates sets, so some orders vary by seed.
    if os.environ.get("PYTHONHASHSEED") != "0":
        os.environ["PYTHONHASHSEED"] = "0"
        os.execv(sys.executable, [sys.executable, *sys.orig_argv[1:]])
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
                failure_lines.append(
                    json.dumps({"id": c["id"], "op": op, "reason": reason})
                )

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
    return 0 if grand_ok == grand else 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
