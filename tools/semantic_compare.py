"""Whether two engines gave the same result.

A result is `("ok", rows)` or `("error", message)`. Unordered rows are a multiset, ordered rows a
sequence; order inside arrays always counts. Types are compared by family, integers and decimals
exactly, floats exactly unless the case gives a tolerance. NULL, NaN and infinity are distinct.
"""

import datetime
import decimal
import math
import uuid


class Struct(tuple):
    """A struct value: its fields in order, names ignored. A `dict` is a map."""


def normal(value):
    """`value` as a (family, content) pair that compares and sorts."""
    if value is None:
        return ("null", "")
    if isinstance(value, bool):
        return ("bool", value)
    if isinstance(value, (int, decimal.Decimal)):
        return ("exact", decimal.Decimal(value))
    if isinstance(value, float):
        if math.isnan(value):
            return ("float", "nan")
        return ("float", value)
    if isinstance(value, str):
        return ("string", value)
    if isinstance(value, (bytes, bytearray, memoryview)):
        return ("binary", bytes(value))
    if isinstance(value, datetime.datetime):
        if value.tzinfo:
            value = value.astimezone(datetime.UTC).replace(tzinfo=None)
        return ("timestamp", value.isoformat())
    if isinstance(value, datetime.date):
        return ("date", value.isoformat())
    if isinstance(value, datetime.time):
        return ("time", value.isoformat())
    if isinstance(value, datetime.timedelta):
        return ("interval", value // datetime.timedelta(microseconds=1))
    if isinstance(value, uuid.UUID):
        return ("string", str(value))
    if isinstance(value, Struct):
        return ("struct", tuple(map(normal, value)))
    if isinstance(value, dict):
        return ("map", tuple(sorted(((normal(k), normal(v)) for k, v in value.items()), key=repr)))
    if isinstance(value, (list, tuple)):
        return ("array", tuple(map(normal, value)))
    return (type(value).__name__, str(value))


def equal(left, right, tolerance):
    family, a = left
    if family != right[0]:
        return False
    b = right[1]
    if family == "float" and tolerance and "nan" not in (a, b):
        return math.isclose(a, b, rel_tol=tolerance, abs_tol=tolerance)
    if family in ("array", "struct"):
        return len(a) == len(b) and all(equal(x, y, tolerance) for x, y in zip(a, b))
    if family == "map":
        return len(a) == len(b) and all(
            equal(k, other, tolerance) and equal(v, w, tolerance) for (k, v), (other, w) in zip(a, b)
        )
    return a == b


def difference(source, target, ordered=False, tolerance=0.0):
    """None when the results match, else why not. Two errors never verify anything."""
    if source[0] == "error" or target[0] == "error":
        if source[0] == target[0]:
            return "both sides fail"
        side, message = ("source", source[1]) if source[0] == "error" else ("target", target[1])
        return f"{side} error: {message}"
    rows = [[normal(tuple(row))[1] for row in result[1]] for result in (source, target)]
    if len(rows[0]) != len(rows[1]):
        return f"{len(rows[0])} rows, {len(rows[1])} rows"
    if not ordered:
        for side in rows:
            side.sort(key=repr)
    for a, b in zip(*rows):
        if not equal(("array", a), ("array", b), tolerance):
            return f"rows differ: {show(a)} and {show(b)}"
    return None


def show(row):
    def text(value):
        family, content = value
        if family in ("array", "struct"):
            return "[" + ", ".join(map(text, content)) + "]"
        return "NULL" if family == "null" else f"{family} {content}"

    return f"({', '.join(map(text, row))})"[:100]
