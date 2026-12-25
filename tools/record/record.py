#!/usr/bin/env python3
"""Record conformance cases by running sqlglot's own unittest suite.

Usage:
    python tools/record/record.py <sqlglot-checkout> <output.jsonl>

Writes one JSON line per recorded check to <output.jsonl>, and next to it
uncaptured.json (tests whose own assertions are not all recorded, grouped by the
missing op) and manifest.json (counts and hashes). Prints counts per op and failed
tests. Never modifies the checkout.
"""

from __future__ import annotations

import ast
import enum
import functools
import hashlib
import inspect
import json
import os
import sqlite3
import subprocess
import sys
import textwrap
import threading
import unittest
from collections import Counter


def _iter_tests(suite: unittest.TestSuite):
    for item in suite:
        if isinstance(item, unittest.TestSuite):
            yield from _iter_tests(item)
        else:
            yield item


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        print("Usage: record.py <sqlglot-checkout> <output.jsonl>", file=sys.stderr)
        return 2

    checkout = os.path.abspath(argv[1])
    out_path = os.path.abspath(argv[2])
    out_dir = os.path.dirname(out_path)
    os.makedirs(out_dir, exist_ok=True)
    uncaptured_path = os.path.join(out_dir, "uncaptured.json")

    # Never write __pycache__ / .pyc files into the checkout.
    sys.dont_write_bytecode = True
    # sqlglot iterates sets, so the order of some errors and lineage nodes varies by seed.
    if os.environ.get("PYTHONHASHSEED") != "0":
        os.environ["PYTHONHASHSEED"] = "0"
        os.execv(sys.executable, [sys.executable, *sys.orig_argv[1:]])
    sys.path.insert(0, checkout)

    import sqlglot
    from sqlglot import errors as sqlglot_errors
    from sqlglot import exp
    from sqlglot import schema as sqlglot_schema
    from sqlglot.dialects.dialect import Dialect, Dialects
    from sqlglot.jsonpath import JSONPathTokenizer
    from sqlglot.tokens import Tokenizer

    sys.path.insert(1, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    import common
    from common import capture_logs, error_dict, token_dict, tree
    from subsystems import Tracer

    recorded_errors = (sqlglot_errors.SqlglotError, ValueError)
    state = threading.local()
    state.depth = 0
    state.current_test = None
    state.errors = 0
    state.logged = []

    dialect_enum_by_cls_name = {
        member_name: member.value
        for member_name, member in Dialects.__members__.items()
    }

    def _func_name(func) -> str:
        if isinstance(func, functools.partial):
            return _func_name(func.func)
        mod = getattr(func, "__module__", None)
        qual = getattr(func, "__qualname__", None) or getattr(func, "__name__", None)
        if mod and qual:
            return f"{mod}.{qual}"
        return qual or repr(func)

    def _norm_dialect(dialect) -> str | None:
        if not dialect:
            return None
        if isinstance(dialect, str):
            # sqlglot's sqlite tests name the SQLite running them, which differs between
            # Python builds: record one version, so that the ids do not.
            running = f"sqlite, version={sqlite3.sqlite_version}"
            return "sqlite, version=3.53.1" if dialect == running else dialect
        if isinstance(dialect, enum.Enum):
            val = dialect.value
            return val or None if isinstance(val, str) else str(val)
        if isinstance(dialect, Dialect):
            cls = type(dialect)
            base_name = dialect_enum_by_cls_name.get(
                cls.__name__.upper(), cls.__name__.lower()
            )
            parts: list[str] = []
            if dialect.version != (sys.maxsize, 0, 0):
                major, minor, patch = dialect.version
                if patch == 0:
                    parts.append(f"version={major}.{minor}")
                else:
                    parts.append(f"version={major}.{minor}.{patch}")
            if dialect.normalization_strategy != cls.NORMALIZATION_STRATEGY:
                parts.append(
                    f"normalization_strategy={dialect.normalization_strategy.name.lower()}"
                )
            for key, value in dialect.settings.items():
                parts.append(f"{key}={value}")
            if not base_name:
                return ", ".join(parts) if parts else None
            if parts:
                return ", ".join([base_name, *parts])
            return base_name
        if isinstance(dialect, type) and issubclass(dialect, Dialect):
            name = dialect_enum_by_cls_name.get(
                dialect.__name__.upper(), dialect.__name__.lower()
            )
            return name or None
        return str(dialect)

    def _to_jsonable(value):
        if value is None or isinstance(value, (bool, int, float, str)):
            return value
        if isinstance(value, enum.Enum):
            return (
                value.value
                if isinstance(value.value, (str, int, float, bool))
                else value.name
            )
        if isinstance(value, type):
            return value.__name__
        if isinstance(value, exp.DataType):
            if value.args.get("nullable") is False:
                return {"$datatype": {"sql": value.sql(), "nullable": False}}
            return value.sql()
        if isinstance(value, exp.Expr):
            try:
                return value.sql()
            except Exception:
                return repr(value)
        if isinstance(value, sqlglot_schema.Schema):
            if hasattr(value, "mapping"):
                body = {"mapping": _to_jsonable(value.mapping)}
                if value.visible:
                    body["visible"] = _to_jsonable(value.visible)
                if value.dialect is not None:
                    body["dialect"] = _norm_dialect(value.dialect)
                if value.normalize is False:
                    body["normalize"] = False
                if value.udf_mapping:
                    body["udf_mapping"] = _to_jsonable(value.udf_mapping)
                return {"$schema": body}
            return repr(value)
        if isinstance(value, dict):
            return {
                (str(k.value) if isinstance(k, enum.Enum) else str(k)): _to_jsonable(v)
                for k, v in value.items()
            }
        if isinstance(value, (list, tuple)):
            return [_to_jsonable(v) for v in value]
        if isinstance(value, (set, frozenset)):
            return sorted(
                (_to_jsonable(v) for v in value),
                key=lambda item: json.dumps(item, sort_keys=True, ensure_ascii=False),
            )
        if callable(value):
            return _func_name(value)
        return repr(value)

    def _tree_field(value) -> dict:
        # Inputs that are already expression trees also keep their serialized tree.
        if isinstance(value, exp.Expr):
            return {"input_tree": value.dump()}
        return {}

    def _extract_parse_one(bound):
        args_map = bound.arguments
        sql = args_map.get("sql")
        read_arg = args_map.get("read") or args_map.get("dialect")
        into = args_map.get("into")
        extra_opts = args_map.get("opts") or {}
        opts = {k: _to_jsonable(v) for k, v in extra_opts.items()}
        if into is not None:
            opts["into"] = _to_jsonable(into)
        return sql, read_arg, opts

    def _extract_transpile(bound):
        args_map = bound.arguments
        sql = args_map.get("sql")
        read_arg = args_map.get("read")
        write_arg = args_map.get("write")
        identity = args_map.get("identity", True)
        error_level = args_map.get("error_level")
        schema = args_map.get("schema")
        extra_opts = args_map.get("opts") or {}
        effective_write = (
            (read_arg if write_arg is None else write_arg) if identity else write_arg
        )
        opts = {k: _to_jsonable(v) for k, v in extra_opts.items()}
        if identity is False:
            opts["identity"] = False
        if error_level is not None:
            opts["error_level"] = _to_jsonable(error_level)
        if schema is not None:
            opts["schema"] = _to_jsonable(schema)
        return sql, read_arg, effective_write, opts

    functions_abs = sqlglot.parser.Parser.FUNCTIONS["ABS"]

    def _environment() -> str | None:
        """Process state a test has patched, which a replay has to patch too."""
        if sqlglot.pretty:
            return "pretty"
        if sqlglot.parser.Parser.FUNCTIONS["ABS"] is not functions_abs:
            return "abs_recursion"
        snowflake = Dialect.get_or_raise("snowflake")
        if snowflake.parser_class.__name__ == "CustomSnowflakeParser":
            return "snowflake_my_custom_func"
        from sqlglot.parsers.snowflake import SnowflakeParser

        if udf := SnowflakeParser.FUNCTIONS.get("SPECIAL_UDF"):
            var_args = "expressions" in udf.__self__.arg_types
            return "special_udf_varargs" if var_args else "special_udf"
        return None

    def _get_depth() -> int:
        return getattr(state, "depth", 0)

    def _get_current_test() -> str | None:
        return getattr(state, "current_test", None)

    seen_ids: set[str] = set()
    captured_tests: set[str] = set()
    seen_tests: set[str] = set()
    op_counts: Counter[str] = Counter()

    def _failed(exc, logs) -> dict:
        return _logged(error_dict(exc), logs)

    def _logged(expect: dict, logs: list) -> dict:
        return {**expect, "logs": logs} if logs else expect

    def _write_name(dialect) -> str | None:
        # write="" means the base dialect; None would let `identity` substitute `read`.
        return "" if dialect == "" else _norm_dialect(dialect)

    def _tokenizer_dialect(tokenizer) -> str | None:
        cls = type(tokenizer)
        if type(tokenizer.dialect) is Dialect and cls not in (
            Tokenizer,
            JSONPathTokenizer,
        ):
            for name in Dialects:
                if (
                    name.value
                    and Dialect.get_or_raise(name.value).tokenizer_class is cls
                ):
                    return name.value
        return _norm_dialect(tokenizer.dialect)

    def _passes(func) -> list[str]:
        """The sqlglot calls a test-file optimizer wrapper makes, as written."""
        body = ast.parse(textwrap.dedent(inspect.getsource(func))).body[0]
        calls = [n for n in ast.walk(body) if isinstance(n, ast.Call)]
        return [
            ast.unparse(n)
            for n in sorted(calls, key=lambda n: (n.lineno, n.col_offset))
        ]

    with open(out_path, "w", encoding="utf-8") as out_file:

        def record(
            *,
            op: str,
            input_val,
            read: str | None,
            write: str | None,
            opts: dict,
            expect: dict,
            extra: dict | None = None,
        ) -> None:
            test_name = _get_current_test()
            if test_name is None:
                return
            if "error" in expect:
                state.errors += 1
            state.logged += [m for _, m in expect.get("logs", [])]
            extra = dict(extra or {})
            if env := _environment():
                extra["env"] = env
            payload = json.dumps(
                {
                    "op": op,
                    "input": input_val,
                    "read": read,
                    "write": write,
                    "opts": opts,
                    "expect": expect,
                    **extra,
                },
                sort_keys=True,
                ensure_ascii=False,
                separators=(",", ":"),
            )
            digest = hashlib.sha256(payload.encode("utf-8")).hexdigest()[:12]
            record_id = f"{test_name}:{digest}"
            captured_tests.add(test_name)
            if record_id in seen_ids:
                return
            seen_ids.add(record_id)
            op_counts[op] += 1
            entry = {
                "id": record_id,
                "test": test_name,
                "op": op,
                "input": input_val,
                "read": read,
                "write": write,
                "opts": opts,
                "expect": expect,
                **extra,
            }
            out_file.write(json.dumps(entry, ensure_ascii=False))
            out_file.write("\n")

        # 1. Patch public sqlglot entry points BEFORE importing test modules,
        # so `from sqlglot import parse_one, transpile` binds the wrappers.
        tracer = Tracer(
            checkout=checkout,
            state=state,
            record=record,
            to_jsonable=_to_jsonable,
            norm_dialect=_norm_dialect,
        )
        tracer.patch()

        orig_parse_one = sqlglot.parse_one
        parse_one_sig = inspect.signature(orig_parse_one)

        @functools.wraps(orig_parse_one)
        def wrapped_parse_one(*args, **kwargs):
            depth = _get_depth()
            is_outer = depth == 0
            state.depth = depth + 1
            try:
                with capture_logs() as logs:
                    result = orig_parse_one(*args, **kwargs)
            except recorded_errors as exc:
                if is_outer and _get_current_test() is not None:
                    bound = parse_one_sig.bind_partial(*args, **kwargs)
                    bound.apply_defaults()
                    sql, read_arg, opts = _extract_parse_one(bound)
                    record(
                        op="parse_one",
                        input_val=_to_jsonable(sql),
                        read=_norm_dialect(read_arg),
                        write=None,
                        opts=opts,
                        expect=_failed(exc, logs),
                    )
                raise
            finally:
                state.depth = depth

            if is_outer and _get_current_test() is not None:
                bound = parse_one_sig.bind_partial(*args, **kwargs)
                bound.apply_defaults()
                sql, read_arg, opts = _extract_parse_one(bound)
                if isinstance(result, exp.Expr):
                    expect = {"tree": tree(result)}
                    # Left at this depth on purpose: what the generator parses lazily is a case too.
                    try:
                        with capture_logs() as generated:
                            expect["sql"] = result.sql(
                                dialect=read_arg,
                                unsupported_level=sqlglot_errors.ErrorLevel.IGNORE,
                            )
                    except Exception as exc:
                        expect["sql_error"] = error_dict(exc)
                    if logs or generated:
                        expect["logs"] = logs + generated
                    record(
                        op="parse_one",
                        input_val=_to_jsonable(sql),
                        read=_norm_dialect(read_arg),
                        write=None,
                        opts=opts,
                        expect=expect,
                    )
                    tracer.track_parsed(
                        result, _to_jsonable(sql), _norm_dialect(read_arg), opts
                    )
            return result

        sqlglot.parse_one = wrapped_parse_one

        orig_transpile = sqlglot.transpile
        transpile_sig = inspect.signature(orig_transpile)

        @functools.wraps(orig_transpile)
        def wrapped_transpile(*args, **kwargs):
            depth = _get_depth()
            is_outer = depth == 0
            state.depth = depth + 1
            try:
                with capture_logs() as logs:
                    result = orig_transpile(*args, **kwargs)
            except recorded_errors as exc:
                if is_outer and _get_current_test() is not None:
                    bound = transpile_sig.bind_partial(*args, **kwargs)
                    bound.apply_defaults()
                    sql, read_arg, effective_write, opts = _extract_transpile(bound)
                    record(
                        op="transpile",
                        input_val=_to_jsonable(sql),
                        read=_norm_dialect(read_arg),
                        write=_write_name(effective_write),
                        opts=opts,
                        expect=_failed(exc, logs),
                    )
                raise
            finally:
                state.depth = depth

            if is_outer and _get_current_test() is not None:
                bound = transpile_sig.bind_partial(*args, **kwargs)
                bound.apply_defaults()
                sql, read_arg, effective_write, opts = _extract_transpile(bound)
                record(
                    op="transpile",
                    input_val=_to_jsonable(sql),
                    read=_norm_dialect(read_arg),
                    write=_write_name(effective_write),
                    opts=opts,
                    expect=_logged(
                        {"sql": result[0] if len(result) == 1 else list(result)}, logs
                    ),
                )
                result = [tracer.traced(item) for item in result]
            return result

        sqlglot.transpile = wrapped_transpile

        orig_tokenize = Tokenizer.tokenize

        @functools.wraps(orig_tokenize)
        def wrapped_tokenize(self, sql):
            depth = _get_depth()
            is_outer = depth == 0
            state.depth = depth + 1
            try:
                with capture_logs() as logs:
                    tokens = orig_tokenize(self, sql)
            except recorded_errors as exc:
                if is_outer and _get_current_test() is not None:
                    record(
                        op="tokenize",
                        input_val=_to_jsonable(sql),
                        read=_tokenizer_dialect(self),
                        write=None,
                        opts={"tokenizer": "jsonpath"}
                        if isinstance(self, JSONPathTokenizer)
                        else {},
                        expect={
                            **_failed(exc, logs),
                            "tokens": [token_dict(t) for t in self.tokens],
                        },
                    )
                raise
            finally:
                state.depth = depth

            if is_outer and _get_current_test() is not None:
                record(
                    op="tokenize",
                    input_val=_to_jsonable(sql),
                    read=_tokenizer_dialect(self),
                    write=None,
                    opts={"tokenizer": "jsonpath"}
                    if isinstance(self, JSONPathTokenizer)
                    else {},
                    expect=_logged({"tokens": [token_dict(t) for t in tokens]}, logs),
                )
                tracer.track(tokens, *tokens)
            return tokens

        Tokenizer.tokenize = wrapped_tokenize

        # 2. Patch test helper methods before discovery.
        from tests.dialects.test_dialect import Validator
        from tests.helpers import load_sql_fixture_pairs, string_to_bool
        from tests.test_optimizer import TestOptimizer
        from tests.test_transforms import TestTransforms
        from tests.test_transpile import TestTranspile

        orig_validate_identity = Validator.validate_identity

        @functools.wraps(orig_validate_identity)
        def wrapped_validate_identity(
            self,
            sql,
            write_sql=None,
            pretty=False,
            check_command_warning=False,
            identify=False,
        ):
            depth = _get_depth()
            is_outer = depth == 0
            state.depth = depth + 1
            try:
                with capture_logs() as logs:
                    result = orig_validate_identity(
                        self,
                        sql,
                        write_sql=write_sql,
                        pretty=pretty,
                        check_command_warning=check_command_warning,
                        identify=identify,
                    )
            except recorded_errors as exc:
                if is_outer and _get_current_test() is not None:
                    dialect = _norm_dialect(self.dialect)
                    opts = {}
                    if pretty:
                        opts["pretty"] = pretty
                    if identify:
                        opts["identify"] = identify
                    if check_command_warning:
                        opts["check_command_warning"] = True
                    record(
                        op="validate_identity",
                        input_val=_to_jsonable(sql),
                        read=dialect,
                        write=dialect,
                        opts=opts,
                        expect=_failed(exc, logs),
                    )
                raise
            finally:
                state.depth = depth

            if is_outer and _get_current_test() is not None:
                dialect = _norm_dialect(self.dialect)
                opts = {}
                if pretty:
                    opts["pretty"] = pretty
                if identify:
                    opts["identify"] = identify
                if check_command_warning:
                    opts["check_command_warning"] = True
                expect = _logged({"sql": write_sql or sql, "tree": tree(result)}, logs)
                if check_command_warning:
                    expect["warning"] = f"'{sql[:100]}' contains unsupported syntax"
                record(
                    op="validate_identity",
                    input_val=_to_jsonable(sql),
                    read=dialect,
                    write=dialect,
                    opts=opts,
                    expect=expect,
                )
                tracer.track_parsed(result, _to_jsonable(sql), dialect, {})
            return result

        Validator.validate_identity = wrapped_validate_identity

        orig_validate_all = Validator.validate_all

        @functools.wraps(orig_validate_all)
        def wrapped_validate_all(
            self, sql, read=None, write=None, pretty=False, identify=False
        ):
            depth = _get_depth()
            is_outer = depth == 0
            state.depth = depth + 1
            try:
                result = orig_validate_all(
                    self,
                    sql,
                    read=read,
                    write=write,
                    pretty=pretty,
                    identify=identify,
                )
            except recorded_errors as exc:
                if is_outer and _get_current_test() is not None:
                    dialect = _norm_dialect(self.dialect)
                    opts = {}
                    if pretty:
                        opts["pretty"] = pretty
                    if identify:
                        opts["identify"] = identify
                    record(
                        op="validate_all",
                        input_val=_to_jsonable(sql),
                        read=dialect,
                        write=None,
                        opts=opts,
                        expect=error_dict(exc),
                    )
                raise
            finally:
                state.depth = depth

            if is_outer and _get_current_test() is not None:
                dialect = _norm_dialect(self.dialect)
                base_opts = {}
                if pretty:
                    base_opts["pretty"] = pretty
                if identify:
                    base_opts["identify"] = identify

                state.depth = depth + 1
                try:
                    with capture_logs() as logs:
                        main = self.parse_one(sql)
                    main_tree = tree(main)
                    read_trees = {
                        key: tree(orig_parse_one(value, read=key))
                        for key, value in (read or {}).items()
                    }
                finally:
                    state.depth = depth

                for read_dialect, read_sql in (read or {}).items():
                    opts = {
                        **base_opts,
                        "direction": "read",
                        "unsupported_level": "IGNORE",
                    }
                    record(
                        op="validate_all",
                        input_val=_to_jsonable(read_sql),
                        read=_norm_dialect(read_dialect),
                        write=dialect,
                        opts=opts,
                        expect={"sql": sql, "tree": read_trees[read_dialect]},
                    )

                for write_dialect, write_sql in (write or {}).items():
                    if write_sql is sqlglot.UnsupportedError:
                        opts = {
                            **base_opts,
                            "direction": "write",
                            "unsupported_level": "RAISE",
                        }
                        state.depth = depth + 1
                        try:
                            main.sql(
                                write_dialect,
                                unsupported_level=sqlglot_errors.ErrorLevel.RAISE,
                            )
                        except sqlglot.UnsupportedError as exc:
                            expect = error_dict(exc)
                        finally:
                            state.depth = depth
                    else:
                        opts = {
                            **base_opts,
                            "direction": "write",
                            "unsupported_level": "IGNORE",
                        }
                        expect = {"sql": write_sql}
                    if "error" not in expect:
                        expect["tree"] = main_tree
                    record(
                        op="validate_all",
                        input_val=_to_jsonable(sql),
                        read=dialect,
                        write=_norm_dialect(write_dialect),
                        opts=opts,
                        expect=expect,
                    )

                record(
                    op="validate_all",
                    input_val=_to_jsonable(sql),
                    read=dialect,
                    write=dialect,
                    opts={**base_opts, "parse_only": True},
                    expect=_logged({"parses": True, "tree": main_tree}, logs),
                )
            return result

        Validator.validate_all = wrapped_validate_all

        orig_transpile_validate = TestTranspile.validate

        @functools.wraps(orig_transpile_validate)
        def wrapped_transpile_validate(self, sql, target, **kwargs):
            depth = _get_depth()
            is_outer = depth == 0
            state.depth = depth + 1
            try:
                with capture_logs() as logs:
                    result = orig_transpile_validate(self, sql, target, **kwargs)
            except recorded_errors as exc:
                if is_outer and _get_current_test() is not None:
                    read_arg = kwargs.get("read")
                    write_arg = kwargs.get("write")
                    identity = kwargs.get("identity", True)
                    effective_write = (
                        (read_arg if write_arg is None else write_arg)
                        if identity
                        else write_arg
                    )
                    opts = {
                        k: _to_jsonable(v)
                        for k, v in kwargs.items()
                        if k not in ("read", "write")
                    }
                    record(
                        op="validate",
                        input_val=_to_jsonable(sql),
                        read=_norm_dialect(read_arg),
                        write=_write_name(effective_write),
                        opts=opts,
                        expect=_failed(exc, logs),
                    )
                raise
            finally:
                state.depth = depth

            if is_outer and _get_current_test() is not None:
                read_arg = kwargs.get("read")
                write_arg = kwargs.get("write")
                identity = kwargs.get("identity", True)
                effective_write = (
                    (read_arg if write_arg is None else write_arg)
                    if identity
                    else write_arg
                )
                opts = {
                    k: _to_jsonable(v)
                    for k, v in kwargs.items()
                    if k not in ("read", "write")
                }
                record(
                    op="validate",
                    input_val=_to_jsonable(sql),
                    read=_norm_dialect(read_arg),
                    write=_write_name(effective_write),
                    opts=opts,
                    expect=_logged({"sql": target}, logs),
                )
            return result

        TestTranspile.validate = wrapped_transpile_validate

        orig_transforms_validate = TestTransforms.validate

        @functools.wraps(orig_transforms_validate)
        def wrapped_transforms_validate(self, transform, sql, target, dialect=None):
            depth = _get_depth()
            is_outer = depth == 0
            state.depth = depth + 1
            try:
                result = orig_transforms_validate(
                    self, transform, sql, target, dialect=dialect
                )
            except recorded_errors as exc:
                if is_outer and _get_current_test() is not None:
                    norm = _norm_dialect(dialect)
                    record(
                        op="validate",
                        input_val=_to_jsonable(sql),
                        read=norm,
                        write=norm,
                        opts={"transform": _func_name(transform)},
                        expect=error_dict(exc),
                    )
                raise
            finally:
                state.depth = depth

            if is_outer and _get_current_test() is not None:
                norm = _norm_dialect(dialect)
                record(
                    op="validate",
                    input_val=_to_jsonable(sql),
                    read=norm,
                    write=norm,
                    opts={"transform": _func_name(transform)},
                    expect={"sql": target},
                    extra=_tree_field(sql),
                )
            return result

        TestTransforms.validate = wrapped_transforms_validate

        orig_check_file = TestOptimizer.check_file

        @functools.wraps(orig_check_file)
        def wrapped_check_file(
            self, file, func, pretty=False, execute=None, only=None, **kwargs
        ):
            depth = _get_depth()
            is_outer = depth == 0
            state.depth = depth + 1
            try:
                result = orig_check_file(
                    self,
                    file,
                    func,
                    pretty=pretty,
                    execute=execute,
                    only=only,
                    **kwargs,
                )
            finally:
                state.depth = depth

            if is_outer and _get_current_test() is not None:
                state.depth = depth + 1
                for i, (meta, sql, expected) in enumerate(
                    load_sql_fixture_pairs(f"optimizer/{file}.sql"), start=1
                ):
                    title = meta.get("title") or f"{i}, {sql}"
                    if only and title != only:
                        continue

                    dialect = meta.get("dialect")
                    leave_tables_isolated = meta.get("leave_tables_isolated")
                    validate_qualify_columns = meta.get("validate_qualify_columns")
                    canonicalize_table_aliases = meta.get("canonicalize_table_aliases")
                    func_kwargs = kwargs.copy()

                    if schema := meta.get("schema"):
                        func_kwargs["schema"] = json.loads(schema)
                    if leave_tables_isolated is not None:
                        func_kwargs["leave_tables_isolated"] = string_to_bool(
                            leave_tables_isolated
                        )
                    if validate_qualify_columns is not None:
                        func_kwargs["validate_qualify_columns"] = string_to_bool(
                            validate_qualify_columns
                        )
                    if dialect:
                        func_kwargs["dialect"] = dialect
                    if canonicalize_table_aliases is not None:
                        func_kwargs["canonicalize_table_aliases"] = string_to_bool(
                            canonicalize_table_aliases
                        )

                    fixture_execute = (
                        False if execute is False else meta.get("execute", execute)
                    )
                    if min_python := meta.get("execute_min_python"):
                        fixture_execute = string_to_bool(
                            fixture_execute
                        ) and sys.version_info >= tuple(map(int, min_python.split(".")))

                    opts = {
                        "file": file,
                        "func": _func_name(func),
                        "title": title,
                    }
                    if isinstance(func, functools.partial):
                        # Keywords bound with partial() (e.g. rules=[...]) are part of the call.
                        for k, v in func.keywords.items():
                            opts[k] = _to_jsonable(v)
                    if pretty:
                        opts["pretty"] = pretty
                    if string_to_bool(fixture_execute):
                        opts["execute"] = True
                    for k, v in func_kwargs.items():
                        if k == "dialect" and dialect:
                            continue
                        opts[k] = _to_jsonable(v)

                    wrapper = func.func if isinstance(func, functools.partial) else func
                    if wrapper.__module__.startswith("tests."):
                        opts["passes"] = _passes(wrapper)
                    expect = {"sql": expected, "tree_links": True}
                    if opts.get("execute"):
                        query = sqlglot.parse_one(sql, read=dialect)
                        if not isinstance(query, (exp.Query, exp.Values)):
                            query = exp.select(exp.alias_(query, "_col_0"))
                        expect["rows"] = common.rows(
                            self.conn, query.sql(dialect="duckdb")
                        )

                    norm_dialect = _norm_dialect(dialect)
                    record(
                        op="check_file",
                        input_val=sql,
                        read=norm_dialect,
                        write=norm_dialect,
                        opts=opts,
                        expect=expect,
                    )
                state.depth = depth
            return result

        TestOptimizer.check_file = wrapped_check_file
        tracer.patch_validator(Validator)

        # 3. Discover and run sqlglot's full unittest suite.
        loader = unittest.TestLoader()
        suite = loader.discover(
            start_dir=os.path.join(checkout, "tests"),
            top_level_dir=checkout,
        )
        all_tests = [test.id() for test in _iter_tests(suite)]
        all_test_ids = list(dict.fromkeys(all_tests))

        class RecordingResult(unittest.TextTestResult):
            def startTest(self, test):
                test_id = test.id()
                state.current_test = test_id
                seen_tests.add(test_id)
                tracer.start(test)
                super().startTest(test)

            def stopTest(self, test):
                super().stopTest(test)
                tracer.stop(test.id())
                state.current_test = None

            def addSkip(self, test, reason):
                tracer.skipped.add(test.id())
                super().addSkip(test, reason)

        runner = unittest.TextTestRunner(resultclass=RecordingResult)
        test_result = runner.run(suite)

    combined_tests = set(all_test_ids) | seen_tests
    captured = {t for t in combined_tests if tracer.is_captured(t, t in captured_tests)}
    missing: dict[str, list[str]] = {}
    for test_id in sorted(combined_tests - captured):
        missing.setdefault(tracer.missing_op(test_id), []).append(test_id)
    with open(uncaptured_path, "w", encoding="utf-8") as uncaptured_file:
        json.dump(
            dict(sorted(missing.items())), uncaptured_file, indent=2, ensure_ascii=False
        )
        uncaptured_file.write("\n")

    def digest(path):
        with open(path, "rb") as f:
            return hashlib.sha256(f.read()).hexdigest()

    manifest = {
        "cases": sum(op_counts.values()),
        "cases_sha256": digest(out_path),
        "uncaptured_sha256": digest(uncaptured_path),
    }
    if os.path.exists(os.path.join(checkout, ".git")):
        head = ["git", "-C", checkout, "rev-parse", "HEAD"]
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        manifest["sqlglot_commit"] = subprocess.check_output(head, env=env, text=True).strip()
    with open(os.path.join(out_dir, "manifest.json"), "w", encoding="utf-8") as f:
        json.dump(manifest, f, indent=2)
        f.write("\n")

    print("\nCounts per op:")
    for op_name, count in sorted(op_counts.items()):
        print(f"  {op_name}: {count}")
    print(f"  total: {sum(op_counts.values())}")
    uncaptured = combined_tests - captured
    print(f"Captured tests: {len(captured)} / {len(combined_tests)}")
    print(
        f"Uncaptured tests: {len(uncaptured)}, of which {len(uncaptured & captured_tests)} have"
        f" some cases ({uncaptured_path})"
    )
    for op_name, tests in sorted(missing.items(), key=lambda item: -len(item[1])):
        print(f"  {op_name}: {len(tests)}")

    failed = [test.id() for test, _ in test_result.failures]
    errored = [test.id() for test, _ in test_result.errors]
    if failed or errored:
        print("\nFailed tests:")
        for name in failed:
            print(f"  FAIL: {name}")
        for name in errored:
            print(f"  ERROR: {name}")
    else:
        print("\nFailed tests: none")

    return 0 if test_result.wasSuccessful() else 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
