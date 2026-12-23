"""Serialization shared by the recorder and the replay oracle.

Import only after the sqlglot checkout is on sys.path.
"""

from __future__ import annotations

import contextlib
import hashlib
import json
import re
import sys

from sqlglot import errors, exp

# Deeper trees are stored as a hash of their dump: repr is quadratic in the depth.
MAX_REPR_DEPTH = 150


def plain(value):
    """A JSON copy of a dump: expressions held in `meta` become {"$tree": dump}.

    Anything else that JSON cannot hold becomes {"$repr": text}; see `is_plain`.
    """
    if isinstance(value, dict):
        return {k: plain(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [plain(v) for v in value]
    if value is None or isinstance(value, (bool, int, float, str)):
        return value
    if isinstance(value, exp.Expr):
        return {"$tree": plain(value.dump())}
    return {"$repr": _stable(repr(value))}


def is_plain(value) -> bool:
    if isinstance(value, dict):
        return "$repr" not in value and all(map(is_plain, value.values()))
    return not isinstance(value, list) or all(map(is_plain, value))


def dump(node) -> list:
    return plain(node.dump())


def revive(payload):
    """The inverse of `plain` for the payload of a dump."""
    if isinstance(payload, dict):
        if set(payload) == {"$tree"}:
            return exp.Expr.load(revive(payload["$tree"]))
        return {k: revive(v) for k, v in payload.items()}
    if isinstance(payload, list):
        return [revive(v) for v in payload]
    return payload


def load(payload):
    return exp.Expr.load(revive(payload))


def sha(value) -> str:
    text = json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
    return hashlib.sha256(text.encode("utf-8", "backslashreplace")).hexdigest()


def tree(node) -> str | None:
    """The expected tree of an expression: its repr, or `sha256:<dump hash>` if very deep."""
    if not isinstance(node, exp.Expr):
        return None
    stack = [(node, 0)]
    while stack:
        current, depth = stack.pop()
        if depth > MAX_REPR_DEPTH:
            return f"sha256:{sha(dump(node))}"
        for arg in current.args.values():
            for child in arg if isinstance(arg, list) else [arg]:
                if isinstance(child, exp.Expr):
                    stack.append((child, depth + 1))
    return _stable(repr(node))


def token_dict(token) -> dict:
    return {
        "token_type": token.token_type.name,
        "text": token.text,
        "line": token.line,
        "col": token.col,
        "start": token.start,
        "end": token.end,
        "comments": list(token.comments),
    }


def _stable(message: str) -> str:
    return re.sub(r" (at |id=')0x[0-9a-f]+", r" \g<1>0x?", message)


def error_dict(exc: BaseException) -> dict:
    """Class, message, and the structured fields of sqlglot errors."""
    out = {"error": type(exc).__name__, "message": _stable(str(exc))}
    if isinstance(exc, errors.ParseError):
        out["errors"] = [
            {
                k: (
                    v.__name__
                    if isinstance(v, type)
                    else _stable(v)
                    if isinstance(v, str)
                    else v
                )
                for k, v in item.items()
            }
            for item in exc.errors
        ]
    if isinstance(exc, errors.TokenError):
        out["start"], out["end"] = exc.start, exc.end
    return out


class _Tee:
    """Stands in for a module's `logger`, noting each message before passing it on."""

    def __init__(self, inner, sink: list):
        self.inner, self.sink = inner, sink

    def __getattr__(self, name):
        attr = getattr(self.inner, name)
        if name not in ("debug", "info", "warning", "error"):
            return attr

        def log(message, *args, **kwargs):
            text = str(message) % args if args else str(message)
            self.sink.append([name, _stable(text)])
            return attr(message, *args, **kwargs)

        return log


@contextlib.contextmanager
def capture_logs():
    """Collects [level, message] pairs logged by any sqlglot module (patched or not)."""
    sink: list = []
    saved = []
    for name, module in list(sys.modules.items()):
        if name.split(".")[0] == "sqlglot" and "logger" in vars(module):
            saved.append((module, module.logger))
            module.logger = _Tee(module.logger, sink)
    try:
        yield sink
    finally:
        for module, logger in saved:
            module.logger = logger


def node_path(node) -> list:
    """[[arg_key, index], ...] from the root down to `node`."""
    path = []
    while node.parent is not None:
        path.append([node.arg_key, node.index])
        node = node.parent
    return path[::-1]


def follow(node, path: list):
    for key, index in path:
        arg = node.args[key]
        node = arg if index is None else arg[index]
    return node


def root_of(node):
    while node.parent is not None:
        node = node.parent
    return node


def lineage_graph(result, dialect) -> dict:
    """A lineage Node (or the dict of them returned for column=None) as plain data."""
    if isinstance(result, dict):
        return {name: lineage_graph(node, dialect) for name, node in result.items()}
    order = [result]
    index = {id(result): 0}
    for node in order:
        for child in node.downstream:
            if id(child) not in index:
                index[id(child)] = len(order)
                order.append(child)
    return {
        "nodes": [
            {
                "name": str(node.name),
                "expression": tree(node.expression),
                "source": tree(node.source),
                "source_sql": str.__str__(node.source.sql(dialect=dialect)),
                "source_name": str(node.source_name),
                "reference_node_name": str(node.reference_node_name),
                "downstream": [index[id(child)] for child in node.downstream],
            }
            for node in order
        ]
    }


def diff_edits(edits) -> list:
    return [
        [type(edit).__name__]
        + [
            tree(getattr(edit, f))
            for f in ("expression", "source", "target")
            if hasattr(edit, f)
        ]
        for edit in edits
    ]


def schema_result(value):
    if isinstance(value, exp.Expr):
        return {"tree": tree(value)}
    if isinstance(value, dict):
        return {str(k): schema_result(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [schema_result(v) for v in value]
    if value is None or isinstance(value, (bool, int, float, str)):
        return value
    return type(value).__name__


def rows(conn, sql: str) -> list:
    """Order-insensitive result rows with floats rounded, as JSON values."""

    def cell(value):
        if isinstance(value, float):
            return float(f"{value:.9g}")
        if value is None or isinstance(value, (bool, int, str)):
            return value
        return str(value)

    return sorted(
        ([cell(v) for v in row] for row in conn.execute(sql).fetchall()), key=repr
    )
