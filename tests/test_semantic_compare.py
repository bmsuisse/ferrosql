"""The comparator must not take different results for equal."""

import datetime
import decimal
import pathlib
import sys

import pytest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1] / "tools"))

from semantic_compare import Struct, difference  # noqa: E402

NAN = float("nan")


def ok(*values):
    return ("ok", [(value,) for value in values])


@pytest.mark.parametrize(
    "left, right",
    [
        (None, NAN),
        (None, float("inf")),
        (NAN, float("inf")),
        (1, 1.0),
        (1, "1"),
        (1.0, "1"),
        (True, 1),
        ([1, 2], [2, 1]),
        (Struct((1, 2)), [1, 2]),
        ({"a": 1}, {"b": 1}),
        (datetime.date(2024, 1, 1), datetime.datetime(2024, 1, 1)),
        (decimal.Decimal("0.1000000000000000000001"), decimal.Decimal("0.1")),
        (0.1 + 0.2, 0.3),
    ],
)
def test_different(left, right):
    assert difference(ok(left), ok(right))


@pytest.mark.parametrize(
    "left, right", [(1, decimal.Decimal("1.00")), (NAN, NAN), ({"a": 1, "b": 2}, {"b": 2, "a": 1})]
)
def test_same(left, right):
    assert difference(ok(left), ok(right)) is None


def test_rows():
    assert difference(ok(1, 1, 2), ok(1, 2, 2))
    assert difference(ok(1), ok(1, 1))
    assert difference(ok(1, 2), ok(2, 1)) is None
    assert difference(ok(1, 2), ok(2, 1), ordered=True)


def test_tolerance_is_per_case():
    assert difference(ok([0.1 + 0.2]), ok([0.3]), tolerance=1e-9) is None


def test_errors():
    assert difference(("error", "boom"), ok(1)).startswith("source error")
    assert difference(ok(1), ("error", "boom")).startswith("target error")
    assert difference(("error", "boom"), ("error", "boom")) == "both sides fail"
