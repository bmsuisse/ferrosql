"""Recorders for the subsystems, and the tracking that decides whether a test is captured.

A value is *tracked* when it is the output of a recorded call, so the case already
states it. An assertion is covered when it checks a tracked value (or an error or
log that a case records). A test is captured only if every assertion it runs is
covered; see `Tracer.is_captured`.
"""

from __future__ import annotations

import ast
import contextlib
import functools
import importlib
import inspect
import os
import sys
from unittest import TestCase, mock

import sqlglot
from sqlglot import exp
from sqlglot import schema as sqlglot_schema

import common
from common import capture_logs, error_dict, token_dict, tree

RECORDED_ERRORS = (sqlglot.errors.SqlglotError, ValueError)

# Calls an assertion argument may make on tracked values without computing anything unrecorded.
READERS = set(
    "len list str repr type set sorted tuple isinstance enumerate zip find find_all walk"
    " is_type unnest unalias flatten column_names get_column_type has_column _edit_sql"
    " parse_one".split()
)

# The missing op of an uncaptured test: the first of these names its source mentions,
# else the default of its module.
MISSING_BY_NAME = [
    ("assert_logger_contains", "log"),
    ("assertLogs", "log"),
    ("execute", "execute"),
    ("to_html", "lineage_html"),
    ("pickle", "pickle"),
    ("TypeAnnotator", "type_annotator"),
    ("traverse_scope", "scope"),
    ("build_scope", "scope"),
    ("optimize", "optimize"),
    ("qualify_columns", "qualify"),
    ("qualify", "qualify"),
    ("simplify", "simplify"),
    ("normalize", "normalize"),
    ("transform", "transform"),
]
MISSING_BY_MODULE = {
    "test_build": "builder",
    "test_executor": "execute",
    "test_optimizer": "optimizer_api",
    "test_schema": "schema",
    "test_helper": "helper",
    "test_time": "time",
    "test_errors": "errors",
    "test_diff": "diff",
    "test_lineage": "lineage",
    "test_serde": "serde",
    "test_typing": "typing",
    "test_sqlglotc": "mypyc_build",
    "test_dialect_entry_points": "plugin_loading",
    "test_dialect_imports": "python_imports",
}


class Traced(str):
    """A generated SQL string that some case records."""


class Unrecordable(Exception):
    pass


class Patched:
    """A recording stand-in for a function that still looks like it.

    `optimize()` reads each rule's argument names to choose what to pass, so a plain
    wrapper function in a `rules` list would silently lose them.
    """

    def __init__(self, original, call):
        functools.update_wrapper(self, original)
        self.__signature__ = inspect.signature(original)
        self.call = call

    def __reduce__(self):
        # Pickled by name, as the function it replaces is (test_optimizer uses processes).
        return self.__qualname__

    def __call__(*args, **kwargs):
        self, *args = args
        return self.call(sys._getframe(1), args, kwargs)


class Tracer:
    def __init__(self, *, checkout, state, record, to_jsonable, norm_dialect):
        self.tests_dir = os.path.join(checkout, "tests") + os.sep
        self.state = state
        self.record = record
        self.to_jsonable = to_jsonable
        self.norm_dialect = norm_dialect
        # id -> (object, meta). The object is held so that its id stays unique.
        self.tracked: dict[int, tuple] = {}
        self.uncovered: dict[str, int] = {}
        self.sources: dict[str, str] = {}
        self.skipped: set[str] = set()
        self.files: dict[str, dict] = {}
        self.test = None
        self.keeping = True
        self.assertions = 0
        self.sub = 0
        self.asserting = False
        self.builtin_generate = exp.Expression.sql

    # ---- test lifecycle and verdicts

    def start(self, test) -> None:
        self.test = test.id()
        self.tracked = {}
        self.keeping = True
        self.assertions = 0
        self.state.logged = []
        method = getattr(test, getattr(test, "_testMethodName", ""), None)
        try:
            source = inspect.getsource(method)
        except (TypeError, OSError):
            return
        # A memory test fails if tracking keeps its objects alive.
        self.keeping = "weakref" not in source
        self.sources[self.test] = source
        if any(
            isinstance(n, ast.Assert) for n in ast.walk(ast.parse("if 1:\n" + source))
        ):
            self._uncover()

    def stop(self, test_id: str) -> None:
        # In a subsystem module, a test that asserted nothing has only its setup recorded.
        module = test_id.rsplit(".", 2)[0].rsplit(".", 1)[-1]
        if not self.assertions and module in MISSING_BY_MODULE:
            self._uncover()
        self.test = None
        self.tracked = {}

    def is_captured(self, test_id: str, has_cases: bool) -> bool:
        # Doctests check their output without any assert call, so none of it is recorded.
        is_doctest = not test_id.startswith("tests.")
        return has_cases and not is_doctest and test_id not in self.uncovered

    def missing_op(self, test_id: str) -> str:
        if not test_id.startswith("tests."):
            return "doctest"
        if test_id in self.skipped:
            return "skipped"
        source = self.sources.get(test_id, "")
        names = {
            node.id if isinstance(node, ast.Name) else node.attr
            for node in ast.walk(ast.parse("if 1:\n" + source if source else ""))
            if isinstance(node, (ast.Name, ast.Attribute))
        }
        for name, op in MISSING_BY_NAME:
            if name in names:
                return op
        module = test_id.rsplit(".", 2)[0].rsplit(".", 1)[-1]
        return MISSING_BY_MODULE.get(module, "expr_api")

    def _uncover(self) -> None:
        if self.test is not None:
            self.uncovered[self.test] = self.uncovered.get(self.test, 0) + 1

    # ---- tracking

    def track(self, *objects, meta=None) -> None:
        for obj in objects if self.keeping else ():
            if obj is not None and not isinstance(obj, (str, int, float)):
                self.tracked[id(obj)] = (obj, meta)

    def track_tree(self, node, source: dict) -> None:
        """`source` says how a replay rebuilds `node`; None dump means it is checked lazily."""
        if self.keeping and isinstance(node, exp.Expr):
            self.tracked[id(node)] = (
                node,
                {"source": source, "dump": common.dump(node)},
            )

    def track_parsed(self, node, sql, read, opts) -> None:
        if isinstance(sql, str):
            self.track_tree(node, {"input": sql, "read": read, "opts": opts})

    def traced(self, value):
        return Traced(value) if isinstance(value, str) else value

    def origin(self, node):
        """(source, path) of a node inside an unchanged recorded tree, else None."""
        root = common.root_of(node)
        entry = self.tracked.get(id(root))
        if entry is None or entry[0] is not root or entry[1] is None:
            return None
        if common.dump(root) != entry[1]["dump"]:
            return None
        return entry[1]["source"], common.node_path(node)

    def is_tracked(self, value) -> bool:
        if isinstance(value, Traced):
            return True
        if isinstance(value, exp.Expr):
            return self.origin(value) is not None
        entry = self.tracked.get(id(value))
        if entry is not None and entry[0] is value:
            return True
        return (
            isinstance(value, (list, tuple))
            and bool(value)
            and all(map(self.is_tracked, value))
        )

    def _is_test_frame(self, frame) -> bool:
        return frame.f_code.co_filename.startswith(self.tests_dir)

    def _from_test(self, caller=None) -> bool:
        """True when the caller of the patched function is test code, outside any recorder."""
        return (
            self.test is not None
            and self.sub == 0
            and self.state.depth == 0
            and self._is_test_frame(caller or sys._getframe(2))
        )

    # ---- assertions

    def _call_node(self, frame):
        path = frame.f_code.co_filename
        if path not in self.files:
            with open(path, encoding="utf-8") as f:
                parsed = ast.parse(f.read())
            self.files[path] = {
                (n.lineno, n.col_offset): n
                for n in ast.walk(parsed)
                if isinstance(n, ast.Call)
            }
        position = inspect.getframeinfo(frame, context=0).positions
        return self.files[path].get((position.lineno, position.col_offset))

    def _covers(self, value, node, frame) -> bool:
        calls = {
            n.func.attr
            if isinstance(n.func, ast.Attribute)
            else getattr(n.func, "id", "")
            for n in ast.walk(node)
            if isinstance(n, ast.Call)
        }
        if self.is_tracked(value):
            return True
        # An Expr or a generated string that no case records is what this assertion checks.
        if isinstance(value, exp.Expr) or (isinstance(value, str) and "sql" in calls):
            return False
        if calls - READERS - {"sql"}:
            return False
        scope = {**frame.f_globals, **frame.f_locals}
        return "parse_one" in calls or any(
            isinstance(n, ast.Name)
            and n.id in frame.f_locals
            and self.is_tracked(scope[n.id])
            for n in ast.walk(node)
        )

    def _check(self, name, frame, args) -> None:
        self.assertions += 1
        node = self._call_node(frame)
        if node is None:
            return self._uncover()
        # `repr` states neither node identity nor `meta` (serde checks meta by round trip).
        if name in ("assertIs", "assertIsNot") and not isinstance(
            args[1], (bool, type(None))
        ):
            return self._uncover()
        if ".test_serde." not in self.test and any(
            isinstance(n, ast.Attribute) and n.attr in ("meta", "_meta", "meta_get")
            for n in ast.walk(node)
        ):
            return self._uncover()
        pairs = list(zip(args, node.args))[:2]
        verdicts = [self._covers(value, arg, frame) for value, arg in pairs]
        unrecorded = any(
            isinstance(value, exp.Expr) and self.origin(value) is None
            for value, _ in pairs
        )
        if unrecorded or not any(verdicts):
            self._uncover()

    def _wrap_assert(self, name, original):
        tracer = self

        @functools.wraps(original)
        def wrapper(case, *args, **kwargs):
            frame = sys._getframe(1)
            outer = (
                tracer.test is not None
                and not tracer.asserting
                and tracer.state.depth == 0
                and tracer._is_test_frame(frame)
            )
            if not outer:
                return original(case, *args, **kwargs)
            if name.startswith(
                ("assertRaises", "assertWarns", "assertLogs", "assertNoLogs")
            ):
                if name.endswith("Logs") or len(args) == (
                    2 if name.endswith("Regex") else 1
                ):
                    return tracer._block(name, original(case, *args, **kwargs))
                with tracer._block(name, contextlib.nullcontext()):
                    return original(case, *args, **kwargs)
            tracer._check(name, frame, args)
            tracer.asserting = True
            try:
                return original(case, *args, **kwargs)
            finally:
                tracer.asserting = False

        return wrapper

    def _block(self, name, context):
        """assertRaises and friends are covered if the block records the error or the log."""
        tracer = self
        self.assertions += 1
        logs = name.startswith(("assertLogs", "assertNoLogs"))

        class Block:
            def __enter__(self):
                self.errors, self.logged = tracer.state.errors, len(tracer.state.logged)
                self.inner = context.__enter__()
                return self.inner

            def __exit__(self, *exc_info):
                done = context.__exit__(*exc_info)
                if logs:
                    covered = len(tracer.state.logged) > self.logged
                else:
                    covered = tracer.state.errors > self.errors
                if covered:
                    tracer.track(self.inner, getattr(self.inner, "exception", None))
                else:
                    tracer._uncover()
                return done

        return Block()

    # ---- patches

    def patch(self) -> None:
        """Must run before the test modules import the names patched here."""
        # optimize() reads each rule's __code__, so RULES must hold the unpatched functions.
        importlib.import_module("sqlglot.optimizer.optimizer")
        for name in dir(TestCase):
            if name.startswith("assert"):
                setattr(
                    TestCase, name, self._wrap_assert(name, getattr(TestCase, name))
                )
        for name in dir(mock.NonCallableMock):
            if name.startswith("assert_"):
                self._count(mock.NonCallableMock, name)

        import pandas.testing

        import tests.helpers

        self._count(pandas.testing, "assert_frame_equal")

        original = tests.helpers.assert_logger_contains

        @functools.wraps(original)
        def assert_logger_contains(message, logger, level="error"):
            if not any(message in logged for logged in self.state.logged):
                self._uncover()
            return original(message, logger, level)

        tests.helpers.assert_logger_contains = assert_logger_contains

        self._patch_generate()
        self._patch_parse()
        self._patch_annotate_types()
        self._patch_jsonpath()
        self._patch_serde()
        self._patch_lineage()
        self._patch_diff()
        self._patch_anonymize()
        self._patch_schema()

    def _count(self, owner, name) -> None:
        """An assertion no recorder understands."""
        original = getattr(owner, name)

        @functools.wraps(original)
        def wrapper(*args, **kwargs):
            if self.test is not None and self._is_test_frame(sys._getframe(1)):
                self._uncover()
            return original(*args, **kwargs)

        setattr(owner, name, wrapper)

    def encode(self, value):
        """Arguments as JSON, with expressions kept losslessly. Raises Unrecordable."""
        if isinstance(value, exp.Expr):
            return {"$tree": common.dump(value)}
        if isinstance(value, sqlglot_schema.Schema):
            if not isinstance(value, sqlglot_schema.MappingSchema):
                raise Unrecordable(type(value).__name__)
            return self.to_jsonable(value)
        if isinstance(value, dict):
            return {str(k): self.encode(v) for k, v in value.items()}
        if isinstance(value, (list, tuple)):
            return [self.encode(v) for v in value]
        if value is None or isinstance(value, (bool, int, float)):
            return value
        if isinstance(value, str):
            return str.__str__(value)
        if isinstance(value, sqlglot.Dialect):
            return self.norm_dialect(value)
        raise Unrecordable(type(value).__name__)

    def deeper(self, call, /, *args, **kwargs):
        """Runs `call` one level down, where the recorded entry points record nothing."""
        self.state.depth += 1
        try:
            return call(*args, **kwargs)
        finally:
            self.state.depth -= 1

    def run(
        self,
        call,
        *,
        op,
        input_val,
        read=None,
        write=None,
        opts,
        expect,
        failed=error_dict,
        extra=None,
    ):
        """Calls `call`, records `expect(result)` or `failed(error)`, and returns the result.

        Nothing is recorded for a result if `expect` returns None.
        """
        self.sub += 1
        try:
            try:
                with capture_logs() as logs:
                    result = call()
            except RECORDED_ERRORS as exc:
                self._save(op, input_val, read, write, opts, failed(exc), logs, extra)
                raise
            if (expected := expect(result)) is not None:
                self._save(op, input_val, read, write, opts, expected, logs, extra)
            return result
        finally:
            self.sub -= 1

    def _save(self, op, input_val, read, write, opts, expect, logs, extra) -> None:
        if not (common.is_plain(input_val) and common.is_plain(opts)):
            return self._uncover()
        # `expect` may carry the logs of what it ran itself, which come after the call's.
        if logs:
            expect = {**expect, "logs": logs + expect.get("logs", [])}
        if "warning" in expect:  # cases.jsonl has it after the logs
            expect["warning"] = expect.pop("warning")
        self.record(
            op=op,
            input_val=input_val,
            read=read,
            write=write,
            opts=opts,
            expect=expect,
            extra=extra,
        )

    def _patch_generate(self) -> None:
        """`.sql()` in test code on a recorded tree is a generator check of its own."""
        original = self.builtin_generate
        tracer = self

        def sql(node, dialect=None, copy=True, **opts):
            call = functools.partial(original, node, dialect=dialect, copy=copy, **opts)
            if not tracer._from_test():
                return call()
            origin = tracer.origin(node)
            if origin is None:
                return call()
            source, path = origin
            try:
                gen = tracer.encode(opts)
                write = tracer.norm_dialect(dialect)
            except Unrecordable:
                return call()
            extra = {**source.get("opts", {}), "gen": gen}
            if path:
                extra["path"] = path
            if "input_tree" in source:
                input_val, read = source["input_tree"], None
                extra["from_tree"] = True
            else:
                input_val, read = source["input"], source["read"]
                if "index" in source:
                    extra["index"] = source["index"]
            out = tracer.run(
                call,
                op="generate",
                input_val=input_val,
                read=read,
                write=write,
                opts=extra,
                expect=lambda result: {"sql": result},
            )
            return Traced(out)

        exp.Expression.sql = sql

    def _patch_parse(self) -> None:
        original = sqlglot.parse

        @functools.wraps(original)
        def parse(sql, read=None, **opts):
            call = functools.partial(original, sql, read=read, **opts)
            if not self._from_test():
                return call()
            dialect = self.norm_dialect(read or opts.get("dialect"))
            extra = self.to_jsonable({k: v for k, v in opts.items() if k != "dialect"})
            result = self.run(
                call,
                op="parse",
                input_val=sql,
                read=dialect,
                opts=extra,
                expect=lambda trees: {
                    "trees": [tree(t) for t in trees],
                    "sql": [
                        t and self.builtin_generate(t, dialect=dialect) for t in trees
                    ],
                },
            )
            self.track(result)
            for index, node in enumerate(result):
                self.track_tree(
                    node, {"input": sql, "read": dialect, "opts": extra, "index": index}
                )
            return result

        sqlglot.parse = parse

    def patch_validator(self, validator) -> None:
        original_transpile = validator.validate_transpile
        original_duckdb = validator.assert_duckdb_sql
        tracer = self

        @functools.wraps(original_transpile)
        def validate_transpile(case, sql, write_sql, write_dialect=None):
            call = functools.partial(
                original_transpile, case, sql, write_sql, write_dialect
            )
            if tracer.test is None or tracer.state.depth:
                return call()
            read = tracer.norm_dialect(case.dialect)
            tracer.asserting = True
            try:
                result = tracer.run(
                    call,
                    op="validate_transpile",
                    input_val=sql,
                    read=read,
                    write=tracer.norm_dialect(write_dialect),
                    opts={},
                    expect=lambda node: {"sql": write_sql, "tree": tree(node)},
                )
            finally:
                tracer.asserting = False
            tracer.track_parsed(result, sql, read, {})
            return result

        @functools.wraps(original_duckdb)
        def assert_duckdb_sql(case, expression, **checks):
            call = functools.partial(original_duckdb, case, expression, **checks)
            if tracer.test is None or tracer.state.depth:
                return call()
            origin = tracer.origin(expression)
            tracer.asserting = True
            try:
                if origin is None or "input" not in origin[0] or "index" in origin[0]:
                    tracer._uncover()
                    return call()
                source, path = origin
                wanted = {k: list(v) for k, v in checks.items() if v is not None}
                return Traced(
                    tracer.run(
                        call,
                        op="assert_duckdb_sql",
                        input_val=source["input"],
                        read=source["read"],
                        write="duckdb",
                        opts={**source["opts"], **({"path": path} if path else {})},
                        expect=lambda out: {"sql": out, **wanted},
                    )
                )
            finally:
                tracer.asserting = False

        validator.validate_transpile = validate_transpile
        validator.assert_duckdb_sql = assert_duckdb_sql

    def _patch_function(self, module, name, prepare) -> None:
        """Patches a subsystem entry point.

        `prepare(*args, **kwargs)` runs before the call and returns (run kwargs, after)
        or raises Unrecordable; `after(result)` registers what the case states.
        """
        original = getattr(module, name)

        def wrapper(caller, args, kwargs):
            call = functools.partial(original, *args, **kwargs)
            if not self._from_test(caller):
                return call()
            try:
                run_args, after = prepare(*args, **kwargs)
            except Unrecordable:
                self._uncover()
                return call()
            return after(self.run(call, **run_args))

        setattr(module, name, Patched(original, wrapper))

    def _check_dump(self, annotate, expression, schema, kwargs) -> None:
        try:
            replayed = tree(
                annotate(common.load(common.dump(expression)), schema, **kwargs)
            )
        except RECORDED_ERRORS:
            replayed = None
        if replayed != tree(annotate(expression.copy(), schema, **kwargs)):
            raise Unrecordable("tree does not survive a dump")

    def _patch_annotate_types(self) -> None:
        annotate_types = importlib.import_module("sqlglot.optimizer.annotate_types")
        original = annotate_types.annotate_types

        def prepare(expression, schema=None, **kwargs):
            opts = self.encode(
                {**kwargs, **({} if schema is None else {"schema": schema})}
            )
            # A dump drops empty lists; skip the rare tree whose annotation depends on them.
            # Tests that mock internals count calls, so they are left alone.
            if "patch" not in self.sources.get(self.test, ""):
                self._check_dump(original, expression, schema, kwargs)

            def after(result):
                self.track_tree(result, {"input_tree": common.dump(result)})
                return result

            return {
                "op": "annotate_types",
                "input_val": common.dump(expression),
                "opts": opts,
                "expect": lambda result: {"tree": tree(result)},
            }, after

        self._patch_function(annotate_types, "annotate_types", prepare)

    def _patch_jsonpath(self) -> None:
        jsonpath = importlib.import_module("sqlglot.jsonpath")

        def prepare(path, dialect=None):
            def after(result):
                self.track_tree(result, {"input_tree": common.dump(result)})
                return result

            return {
                "op": "jsonpath",
                "input_val": path,
                "read": self.norm_dialect(dialect),
                "opts": {},
                "expect": lambda result: {
                    "tree": tree(result),
                    "sql": self.builtin_generate(result),
                },
            }, after

        self._patch_function(jsonpath, "parse", prepare)

    def _patch_serde(self) -> None:
        load = exp.Expr.load.__func__
        tracer = self

        def wrapped_load(cls, obj):
            call = functools.partial(load, cls, obj)
            if not tracer._from_test():
                return call()
            result = tracer.run(
                call,
                op="serde",
                input_val=common.plain(obj),
                opts={},
                expect=lambda node: {
                    "tree": tree(node),
                    "roundtrip": node.dump() == obj,
                },
            )
            tracer.track_tree(result, {"input_tree": common.plain(obj)})
            return result

        exp.Expr.load = classmethod(wrapped_load)

    def _patch_lineage(self) -> None:
        lineage = importlib.import_module("sqlglot.lineage")

        def prepare(column, sql, schema=None, sources=None, dialect=None, **kwargs):
            opts = self.encode(
                {"column": column, "schema": schema, "sources": sources, **kwargs}
            )
            read = self.norm_dialect(dialect)

            def after(result):
                graphs = result.values() if isinstance(result, dict) else [result]
                self.track(result)
                for graph in graphs:
                    for node in graph.walk():
                        self.track(node, node.downstream)
                        for part in (node.source, node.expression):
                            self.track_tree(
                                part, {"input_tree": common.dump(common.root_of(part))}
                            )
                return result

            return {
                "op": "lineage",
                "input_val": self.encode(sql),
                "read": read,
                "opts": opts,
                "expect": lambda result: {"graph": common.lineage_graph(result, read)},
            }, after

        self._patch_function(lineage, "lineage", prepare)

    def _patch_diff(self) -> None:
        diff = importlib.import_module("sqlglot.diff")

        def prepare(source, target, matchings=None, **kwargs):
            opts = self.encode(kwargs)
            if matchings is not None:
                opts["matchings"] = [
                    [common.node_path(a), common.node_path(b)] for a, b in matchings
                ]

            def after(result):
                self.track(result, *result)
                for edit in result:
                    for part in vars(edit).values():
                        self.track_tree(
                            part, {"input_tree": common.dump(common.root_of(part))}
                        )
                return result

            return {
                "op": "diff",
                "input_val": [common.dump(source), common.dump(target)],
                "opts": opts,
                "expect": lambda result: {"edits": common.diff_edits(result)},
            }, after

        self._patch_function(diff, "diff", prepare)

    def _patch_anonymize(self) -> None:
        anonymize = importlib.import_module("sqlglot.anonymize")

        def prepare(sql_or_tokens, dialect=None):
            given = (
                sql_or_tokens
                if isinstance(sql_or_tokens, str)
                else [token_dict(t) for t in sql_or_tokens]
            )

            def after(result):
                self.track(result, *result)
                return result

            return {
                "op": "anonymize",
                "input_val": given,
                "read": self.norm_dialect(dialect),
                "opts": {},
                "expect": lambda result: {"tokens": [token_dict(t) for t in result]},
            }, after

        def prepare_render(sql, tokens, dialect=None):
            return {
                "op": "anonymize_render",
                "input_val": sql,
                "read": self.norm_dialect(dialect),
                "opts": {"tokens": [token_dict(t) for t in tokens]},
                "expect": lambda result: {"sql": result},
            }, self.traced

        self._patch_function(anonymize, "anonymize", prepare)
        self._patch_function(anonymize, "render", prepare_render)

    def _patch_schema(self) -> None:
        """Schema queries replay as: construct, apply the add_table calls, ask."""
        cls = sqlglot_schema.MappingSchema
        tracer = self
        init, add_table = cls.__init__, cls.add_table
        signature = inspect.signature(init)

        def history(schema):
            entry = tracer.tracked.get(id(schema))
            return entry[1] if entry is not None and entry[0] is schema else None

        def wrapped_init(self_, /, *args, **kwargs):
            schema = self_
            if tracer.test is None or tracer.sub or tracer.state.depth:
                return init(schema, *args, **kwargs)
            try:
                bound = signature.bind(schema, *args, **kwargs).arguments
                made = tracer.encode({k: v for k, v in bound.items() if k != "self"})
            except (Unrecordable, TypeError):
                made = None
            tracer.sub += 1
            try:
                init(schema, *args, **kwargs)
            finally:
                tracer.sub -= 1
            if made is not None:
                tracer.track(schema, meta={"init": made, "add_table": []})

        def wrapped_add_table(schema, *args, **kwargs):
            if tracer.sub or tracer.state.depth or history(schema) is None:
                return add_table(schema, *args, **kwargs)
            try:
                step = tracer.encode([args, kwargs])
            except Unrecordable:
                del tracer.tracked[id(schema)]
                return add_table(schema, *args, **kwargs)
            state = history(schema)
            call = functools.partial(add_table, schema, *args, **kwargs)
            tracer.run(
                call,
                op="schema",
                input_val={
                    "init": state["init"],
                    "add_table": list(state["add_table"]),
                },
                opts={"method": "add_table", "args": step},
                expect=lambda _: {"result": None},
            )
            state["add_table"].append(step)

        cls.__init__ = wrapped_init
        cls.add_table = wrapped_add_table

        def patch_query(name):
            original = getattr(cls, name)

            def query(schema, *args, **kwargs):
                call = functools.partial(original, schema, *args, **kwargs)
                if not tracer._from_test() or history(schema) is None:
                    return call()
                try:
                    step = tracer.encode([args, kwargs])
                except Unrecordable:
                    return call()
                state = history(schema)
                result = tracer.run(
                    call,
                    op="schema",
                    input_val={
                        "init": state["init"],
                        "add_table": list(state["add_table"]),
                    },
                    opts={"method": name, "args": step},
                    expect=lambda out: {"result": common.schema_result(out)},
                )
                if isinstance(result, exp.Expr):
                    tracer.track_tree(result, {"input_tree": common.dump(result)})
                else:
                    tracer.track(result)
                return result

            setattr(cls, name, query)

        for name in (
            "column_names",
            "get_column_type",
            "has_column",
            "get_udf_type",
            "find",
        ):
            patch_query(name)
