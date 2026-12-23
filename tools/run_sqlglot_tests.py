"""Run sqlglot's own tests, unchanged, against the installed ferrosql package.

    python -I tools/run_sqlglot_tests.py <sqlglot checkout>

Each test module runs in its own process, so a crash loses one module, not the run.
The total is the number of `def test_` functions in the checkout, so a module that
cannot even be imported counts against us.
"""

import json
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

COMPAT = pathlib.Path(__file__).resolve().parents[1] / "crates/ferrosql-python/compat"


class Result(unittest.TestResult):
    def __init__(self):
        super().__init__()
        self.passed, self.bad = [], set()

    def addSubTest(self, test, subtest, err):
        if err:
            self.bad.add(test.id())

    def addSuccess(self, test):
        if test.id() not in self.bad:
            self.passed.append(test.id())


def child(root, module):
    sys.path[:0] = [str(COMPAT), root]
    result = Result()
    unittest.defaultTestLoader.loadTestsFromName(module).run(result)
    print("\n@@" + json.dumps(result.passed))


def main(checkout):
    with tempfile.TemporaryDirectory() as root:
        tests = pathlib.Path(root) / "tests"
        shutil.copytree(pathlib.Path(checkout) / "tests", tests)
        total, passed = 0, []
        for path in sorted(tests.rglob("test_*.py")):
            total += len(re.findall(r"^\s*def test_", path.read_text(), re.M))
            module = ".".join(path.relative_to(root).with_suffix("").parts)
            run = subprocess.run(
                [sys.executable, "-I", __file__, "--child", root, module],
                capture_output=True,
                text=True,
                timeout=600,
                cwd=root,
            )
            lines = [line for line in run.stdout.splitlines() if line.startswith("@@")]
            found = json.loads(lines[-1][2:]) if lines else []
            passed += found
            if not lines:
                print(f"  crashed: {module}")
            elif found:
                print(f"  {len(found):>4}  {module}")
    print(f"{len(passed)}/{total} sqlglot tests pass")


if __name__ == "__main__":
    if sys.argv[1] == "--child":
        child(*sys.argv[2:4])
    else:
        main(sys.argv[1])
