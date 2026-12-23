#!/usr/bin/env python3
"""Record conformance cases by running sqlglot's own unittest suite.

Usage:
    python tools/record/record.py <sqlglot-checkout> <output.jsonl>

Writes one JSON line per recorded check to <output.jsonl>, writes
uncaptured.json next to it listing test functions that produced no record,
and prints counts per op and failed tests. Never modifies the checkout.
"""

from __future__ import annotations

import enum
import functools
import hashlib
import inspect
import json
import os
import sys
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
    sys.path.insert(0, checkout)

    import sqlglot
    from sqlglot import errors as sqlglot_errors
    from sqlglot import exp
    from sqlglot import schema as sqlglot_schema
    from sqlglot.dialects.dialect import Dialect, Dialects
    from sqlglot.jsonpath import JSONPathTokenizer
    from sqlglot.tokens import Tokenizer

    recorded_errors = (sqlglot_errors.SqlglotError, ValueError)
    state = threading.local()
    state.depth = 0
    state.current_test = None

    dialect_enum_by_cls_name = {
        member_name: member.value for member_name, member in Dialects.__members__.items()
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
            return dialect
        if isinstance(dialect, enum.Enum):
            val = dialect.value
            return val or None if isinstance(val, str) else str(val)
        if isinstance(dialect, Dialect):
            cls = type(dialect)
            base_name = dialect_enum_by_cls_name.get(cls.__name__.upper(), cls.__name__.lower())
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
            name = dialect_enum_by_cls_name.get(dialect.__name__.upper(), dialect.__name__.lower())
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

    def _get_depth() -> int:
        return getattr(state, "depth", 0)

    def _get_current_test() -> str | None:
        return getattr(state, "current_test", None)

    seen_ids: set[str] = set()
    captured_tests: set[str] = set()
    seen_tests: set[str] = set()
    op_counts: Counter[str] = Counter()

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
            extra = extra or {}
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
            if record_id in seen_ids:
                return
            seen_ids.add(record_id)
            captured_tests.add(test_name)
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
        orig_parse_one = sqlglot.parse_one
        parse_one_sig = inspect.signature(orig_parse_one)

        @functools.wraps(orig_parse_one)
        def wrapped_parse_one(*args, **kwargs):
            depth = _get_depth()
            is_outer = depth == 0
            state.depth = depth + 1
            try:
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
                        expect={"error": type(exc).__name__},
                    )
                raise
            finally:
                state.depth = depth

            if is_outer and _get_current_test() is not None:
                bound = parse_one_sig.bind_partial(*args, **kwargs)
                bound.apply_defaults()
                sql, read_arg, opts = _extract_parse_one(bound)
                if isinstance(result, exp.Expr):
                    try:
                        sql_out = result.sql(
                            dialect=read_arg,
                            unsupported_level=sqlglot_errors.ErrorLevel.IGNORE,
                        )
                    except Exception:
                        sql_out = None
                    if sql_out is not None:
                        record(
                            op="parse_one",
                            input_val=_to_jsonable(sql),
                            read=_norm_dialect(read_arg),
                            write=None,
                            opts=opts,
                            expect={"sql": sql_out},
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
                        write=_norm_dialect(effective_write),
                        opts=opts,
                        expect={"error": type(exc).__name__},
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
                    write=_norm_dialect(effective_write),
                    opts=opts,
                    expect={"sql": result[0] if len(result) == 1 else list(result)},
                )
            return result

        sqlglot.transpile = wrapped_transpile

        orig_tokenize = Tokenizer.tokenize

        @functools.wraps(orig_tokenize)
        def wrapped_tokenize(self, sql):
            depth = _get_depth()
            is_outer = depth == 0
            state.depth = depth + 1
            try:
                tokens = orig_tokenize(self, sql)
            except recorded_errors as exc:
                if is_outer and _get_current_test() is not None:
                    record(
                        op="tokenize",
                        input_val=_to_jsonable(sql),
                        read=_norm_dialect(getattr(self, "dialect", None)),
                        write=None,
                        opts={"tokenizer": "jsonpath"} if isinstance(self, JSONPathTokenizer) else {},
                        expect={"error": type(exc).__name__},
                    )
                raise
            finally:
                state.depth = depth

            if is_outer and _get_current_test() is not None:
                record(
                    op="tokenize",
                    input_val=_to_jsonable(sql),
                    read=_norm_dialect(getattr(self, "dialect", None)),
                    write=None,
                    opts={"tokenizer": "jsonpath"} if isinstance(self, JSONPathTokenizer) else {},
                    expect={"tokens": [_token_to_dict(t) for t in tokens]},
                )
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
                        expect={"error": type(exc).__name__},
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
                expect = {"sql": write_sql or sql}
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
            return result

        Validator.validate_identity = wrapped_validate_identity

        orig_validate_all = Validator.validate_all

        @functools.wraps(orig_validate_all)
        def wrapped_validate_all(self, sql, read=None, write=None, pretty=False, identify=False):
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
                        expect={"error": type(exc).__name__},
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

                has_pairs = False
                for read_dialect, read_sql in (read or {}).items():
                    has_pairs = True
                    opts = {**base_opts, "direction": "read", "unsupported_level": "IGNORE"}
                    record(
                        op="validate_all",
                        input_val=_to_jsonable(read_sql),
                        read=_norm_dialect(read_dialect),
                        write=dialect,
                        opts=opts,
                        expect={"sql": sql},
                    )

                for write_dialect, write_sql in (write or {}).items():
                    has_pairs = True
                    if write_sql is sqlglot.UnsupportedError:
                        opts = {**base_opts, "direction": "write", "unsupported_level": "RAISE"}
                        expect = {"error": "UnsupportedError"}
                    else:
                        opts = {**base_opts, "direction": "write", "unsupported_level": "IGNORE"}
                        expect = {"sql": write_sql}
                    record(
                        op="validate_all",
                        input_val=_to_jsonable(sql),
                        read=dialect,
                        write=_norm_dialect(write_dialect),
                        opts=opts,
                        expect=expect,
                    )

                if not has_pairs:
                    record(
                        op="validate_all",
                        input_val=_to_jsonable(sql),
                        read=dialect,
                        write=dialect,
                        opts={**base_opts, "parse_only": True},
                        expect={"parses": True},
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
                result = orig_transpile_validate(self, sql, target, **kwargs)
            except recorded_errors as exc:
                if is_outer and _get_current_test() is not None:
                    read_arg = kwargs.get("read")
                    write_arg = kwargs.get("write")
                    identity = kwargs.get("identity", True)
                    effective_write = (
                        (read_arg if write_arg is None else write_arg) if identity else write_arg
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
                        write=_norm_dialect(effective_write),
                        opts=opts,
                        expect={"error": type(exc).__name__},
                    )
                raise
            finally:
                state.depth = depth

            if is_outer and _get_current_test() is not None:
                read_arg = kwargs.get("read")
                write_arg = kwargs.get("write")
                identity = kwargs.get("identity", True)
                effective_write = (
                    (read_arg if write_arg is None else write_arg) if identity else write_arg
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
                    write=_norm_dialect(effective_write),
                    opts=opts,
                    expect={"sql": target},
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
                result = orig_transforms_validate(self, transform, sql, target, dialect=dialect)
            except recorded_errors as exc:
                if is_outer and _get_current_test() is not None:
                    norm = _norm_dialect(dialect)
                    record(
                        op="validate",
                        input_val=_to_jsonable(sql),
                        read=norm,
                        write=norm,
                        opts={"transform": _func_name(transform)},
                        expect={"error": type(exc).__name__},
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
        def wrapped_check_file(self, file, func, pretty=False, execute=None, only=None, **kwargs):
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

                    norm_dialect = _norm_dialect(dialect)
                    record(
                        op="check_file",
                        input_val=sql,
                        read=norm_dialect,
                        write=norm_dialect,
                        opts=opts,
                        expect={"sql": expected},
                    )
            return result

        TestOptimizer.check_file = wrapped_check_file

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
                super().startTest(test)

            def stopTest(self, test):
                super().stopTest(test)
                state.current_test = None

        runner = unittest.TextTestRunner(resultclass=RecordingResult)
        test_result = runner.run(suite)

    combined_tests = set(all_test_ids) | seen_tests
    uncaptured = sorted(test_id for test_id in combined_tests if test_id not in captured_tests)
    with open(uncaptured_path, "w", encoding="utf-8") as uncaptured_file:
        json.dump(uncaptured, uncaptured_file, indent=2, ensure_ascii=False)
        uncaptured_file.write("\n")

    print("\nCounts per op:")
    for op_name, count in sorted(op_counts.items()):
        print(f"  {op_name}: {count}")
    print(f"  total: {sum(op_counts.values())}")
    print(f"Captured tests: {len(captured_tests)} / {len(combined_tests)}")
    print(f"Uncaptured tests: {len(uncaptured)} ({uncaptured_path})")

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
