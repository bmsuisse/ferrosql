"""Build ferrosql and run sqlglot's own tests, unchanged, against it.

    python3 tools/run_sqlglot_tests.py <sqlglot checkout> [--strict] [--coverage [--own-tests]]

Each test module runs in its own process, so a crash loses one module, not the run.
A module's total is what unittest finds in it with the real sqlglot, so a module that cannot
even be imported against ferrosql counts against us. The sum is checked against one plain
unittest discovery. `--strict` fails if any test outside ACCEPTED does not pass. `--coverage` also reports the Rust lines these tests run; with `--own-tests` it
counts the lines run by ferrosql's own Python comparisons with sqlglot too.
"""

import argparse
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
COMPAT = ROOT / "crates/ferrosql-python/compat"
# Modules that cannot pass, with the number of tests in each: one tests sqlglot's mypyc build,
# the other reads the sources of sqlglot.typing.
ACCEPTED = {"tests.test_sqlglotc": 3, "tests.test_typing": 1}


class Result(unittest.TestResult):
    def __init__(self):
        super().__init__()
        self.passed, self.bad = 0, set()

    def addSubTest(self, test, subtest, err):
        if err:
            self.bad.add(test.id())

    def addSuccess(self, test):
        if test.id() not in self.bad:
            self.passed += 1


def child(mode, root, library, target):
    """`library` is where `sqlglot` comes from: the checkout, or the ferrosql stand-in."""
    # root first: the checkout has a tests/ of its own, and only the copy may be loaded.
    sys.path[:0] = [root, library]
    loader = unittest.defaultTestLoader
    if mode == "discover":
        value = loader.discover(os.path.join(root, "tests"), top_level_dir=root).countTestCases()
    else:
        suite = loader.loadTestsFromName(target)
        if mode == "count":
            if loader.errors:
                sys.exit("\n".join(loader.errors))
            value = suite.countTestCases()
        else:
            result = Result()
            suite.run(result)
            value = result.passed
    print("\n@@" + json.dumps(value))


def ask(python, env, mode, root, library, target=""):
    """The child's answer, or None if it crashed or hung."""
    try:
        run = subprocess.run(
            [python, "-I", "-X", "faulthandler", __file__, "--child", mode, root, str(library), target],
            capture_output=True,
            text=True,
            errors="replace",
            timeout=900,
            cwd=root,
            env=env,
        )
    except subprocess.TimeoutExpired:
        return None
    lines = [line for line in run.stdout.splitlines() if line.startswith("@@")]
    if not lines and mode != "run":
        sys.exit(f"cannot {mode} {target} with the real sqlglot:\n{run.stderr[-3000:]}")
    return json.loads(lines[-1][2:]) if lines else None


def sqlglot_tests(checkout, python, env):
    """The modules with more tests not passing than ACCEPTED allows."""
    with tempfile.TemporaryDirectory() as root:
        # Only tests/ is copied, so that `import sqlglot` cannot find the real one by accident.
        shutil.copytree(checkout / "tests", pathlib.Path(root) / "tests")
        passed, total, over = 0, 0, []
        print(" passed/total  module")
        for path in sorted(pathlib.Path(root, "tests").rglob("test_*.py")):
            module = ".".join(path.relative_to(root).with_suffix("").parts)
            count = ask(python, env, "count", root, checkout, module)
            # PYTHONPATH for the bare `python` some tests spawn; -I keeps it from the child itself.
            found = ask(python, env | {"PYTHONPATH": str(COMPAT)}, "run", root, COMPAT, module)
            total += count
            passed += found or 0
            if count - (found or 0) > ACCEPTED.get(module, 0):
                over.append(module)
            print(f"{found or 0:>7}/{count:<5}  {module}{'  (crashed)' if found is None else ''}", flush=True)
        plain = ask(python, env, "discover", root, checkout)
    if plain != total:
        sys.exit(f"modules add up to {total} tests, plain unittest discovery finds {plain}")
    print(f"{passed}/{total} sqlglot tests pass ({sys.version.split()[0]})")
    return over


def own_tests(checkout, python, env):
    env = env | {"SQLGLOT_CHECKOUT": str(checkout), "SQLGLOT_DIR": str(checkout), "PYTHONDONTWRITEBYTECODE": "1"}
    tests = [*ROOT.glob("tests/python/test_coverage_*.py"), *ROOT.glob("crates/ferrosql-python/tests/test_*.py")]
    for path in sorted(tests):
        subprocess.run([python, path], cwd=ROOT, env=env, check=True)


def report_coverage(env):
    with tempfile.TemporaryDirectory() as directory:
        out = pathlib.Path(directory) / "coverage.json"
        subprocess.run(["cargo", "llvm-cov", "report", "--json", "--output-path", out], cwd=ROOT, env=env, check=True)
        files = json.loads(out.read_text())["data"][0]["files"]
    crates = {}
    for file in files:
        path = pathlib.Path(file["filename"])
        if path.is_relative_to(ROOT / "crates"):
            name = path.relative_to(ROOT / "crates")
            lines = file["summary"]["lines"]
            crates.setdefault(name.parts[0], []).append((str(name), lines["covered"], lines["count"]))

    def row(name, covered, count):
        print(f"{100 * covered / max(count, 1):6.1f}%  {covered:>6}/{count:<6}  {name}")

    print("\nRust line coverage")
    totals = {}
    for crate, rows in sorted(crates.items()):
        for entry in sorted(rows):
            row(*entry)
        totals[crate] = [sum(r[i] for r in rows) for i in (1, 2)]
    print("\nPer crate")
    for crate, found in totals.items():
        row(crate, *found)
    row("total", *map(sum, zip(*totals.values())))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("checkout", type=pathlib.Path)
    parser.add_argument("--strict", action="store_true")
    parser.add_argument("--coverage", action="store_true")
    parser.add_argument("--own-tests", action="store_true")
    args = parser.parse_args()
    # Imported here: the children run with -I, which leaves tools/ off the path.
    from build import build

    checkout = args.checkout.resolve()
    python, env = build(args.coverage)
    # The port, like the recordings, iterates sqlglot's sets in the order of hash seed 0
    env["PYTHONHASHSEED"] = "0"
    over = sqlglot_tests(checkout, python, env)
    if args.coverage:
        if args.own_tests:
            own_tests(checkout, python, env)
        report_coverage(env)
        # Cargo does not see llvm-cov's compiler wrapper, so a later plain build would reuse these.
        subprocess.run(["cargo", "llvm-cov", "clean", "--workspace"], cwd=ROOT, env=env, check=True)
    if args.strict and over:
        sys.exit(f"unaccepted failures in: {', '.join(over)}")


if __name__ == "__main__":
    if sys.argv[1:2] == ["--child"]:
        child(*sys.argv[2:])
    else:
        main()
