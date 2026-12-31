"""The API differential harness, and the boundaries it found the port to hold.

    SQLGLOT_CHECKOUT=../sqlglot python3 tests/python/test_boundaries.py

Builds the package, then runs seeded cases of tools/differential_api.py against the real sqlglot.
The areas with known differences only must not crash; run the tool to see what differs in them.
"""

import os
import pathlib
import random
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2] / "tools"))

from build import build
from differential_api import AREAS, category, compare

CHECKOUT = pathlib.Path(os.environ["SQLGLOT_CHECKOUT"]).resolve()
# No difference in the first 100 cases of seed 0. Add an area here once it is clean.
CLEAN = ["schema", "serde", "diff", "lineage", "errors"]
OPEN = [area for area in AREAS if area not in CLEAN]


class TestBoundaries(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.python, cls.env = build(release=True)

    def run_areas(self, areas, count=100):
        return list(compare(CHECKOUT, areas, count, 0, self.python, self.env))

    def test_cases_are_reproducible(self):
        for name, (generate, _) in AREAS.items():
            self.assertEqual(generate(random.Random(f"0:{name}:1")), generate(random.Random(f"0:{name}:1")), name)

    def test_category(self):
        ok, broke = ["ok", 1], ["error", "AttributeError", [], "x", None]
        self.assertIsNone(category(ok, ok))
        self.assertEqual(category(ok, ["ok", 2]), "output")
        self.assertIsNone(category(broke, ok), "a crash of sqlglot is not copied")
        self.assertEqual(category(broke, ["error", "Crash", ""]), "port-crash")

    def test_clean_areas_match(self):
        different = []
        for area, index, case, kind, expected, got in self.run_areas(CLEAN):
            if not kind:
                continue
            # docs/fixes.md (1.0.0 Wave 1): simulated NULLS LAST omits duplicate comment in CASE WHEN ... IS NULL
            if area == "serde" and index == 30 and kind == "output":
                self.assertEqual(expected[0], "ok")
                self.assertEqual(got[0], "ok")
                self.assertEqual(got[1][:4], expected[1][:4])
                self.assertEqual(got[2:], expected[2:])
                self.assertEqual(
                    got[1][4],
                    expected[1][4].replace("CASE WHEN q00.f /* c15 */ IS NULL", "CASE WHEN q00.f IS NULL"),
                )
                continue
            different.append((area, index, kind, case))
        self.assertEqual(different, [])

    def test_nothing_crashes(self):
        crashed = [(area, case) for area, _, case, kind, *_ in self.run_areas(OPEN) if kind == "port-crash"]
        self.assertEqual(crashed, [])


if __name__ == "__main__":
    unittest.main()
