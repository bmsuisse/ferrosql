"""Build ferrosql and run sqlglot's own tests, unchanged, against it.

    python3 tools/run_sqlglot_tests.py <sqlglot checkout> [--strict] [--release] [--coverage [--own-tests]]

Each test module runs in its own process, so a crash loses one module, not the run.
A module's total is what unittest finds in it with the real sqlglot, so a module that cannot
even be imported against ferrosql counts against us. The sum is checked against one plain
unittest discovery. `--strict` fails if any test outside ACCEPTED does not pass, or a module crashes
or times out. `--coverage` also reports the Rust lines these tests run; with `--own-tests` it counts the
lines run by ferrosql's own Python comparisons with sqlglot too.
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
COMPAT = ROOT / "tests/compat"
# Tests that cannot pass: some test sqlglot's mypyc build, one reads the sources of sqlglot.typing.
ACCEPTED = {
    "setUpClass (tests.test_sqlglotc.TestSQLGlotC)",
    "tests.test_sqlglotc.TestSQLGlotC.test_build_removes_obsolete_extensions",
    "tests.test_sqlglotc.TestSQLGlotC.test_editable_install_removes_obsolete_extensions",
    "tests.test_sqlglotc.TestSQLGlotC.test_dry_run_preserves_obsolete_extensions",
    "tests.test_typing.TestTyping.test_no_redundant_expression_metadata",
}
TIMEOUT = 900
DEVIATIONS = ROOT / "tests/conformance/deviations.json"


class Result(unittest.TestResult):
    def __init__(self):
        super().__init__()
        self.passed, self.bad = set(), set()

    def addSubTest(self, test, subtest, err):
        if err:
            self.bad.add(test.id())

    def addSuccess(self, test):
        if test.id() not in self.bad:
            self.passed.add(test.id())


def ids(suite):
    for test in suite:
        yield from ids(test) if isinstance(test, unittest.TestSuite) else [test.id()]


def plain(test_id):
    """The stand-in keeps sqlglot.X's doctests in sqlglot._doctests.X.__test__."""
    return test_id.replace("sqlglot._doctests.", "sqlglot.").replace(".__test__.", ".")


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
            value = list(ids(suite))
        else:
            result = Result()
            suite.run(result)
            # errors also holds what belongs to no test, such as a failed tearDownClass
            bad = [t.id() for t, _ in result.errors + result.failures]
            value = [list(map(plain, result.passed)), list(map(plain, bad))]
    print("\n@@" + json.dumps(value))


def ask(python, env, mode, root, library, target=""):
    """The child's answer, or None if it crashed or hung."""
    try:
        run = subprocess.run(
            [python, "-I", "-X", "faulthandler", __file__, "--child", mode, root, str(library), target],
            capture_output=True,
            text=True,
            errors="replace",
            timeout=TIMEOUT,
            cwd=root,
            env=env,
        )
    except subprocess.TimeoutExpired:
        print(f"{target}: no result after {TIMEOUT}s", file=sys.stderr)
        return None
    lines = [line for line in run.stdout.splitlines() if line.startswith("@@")]
    if not lines and mode != "run":
        sys.exit(f"cannot {mode} {target} with the real sqlglot:\n{run.stderr[-3000:]}")
    if not lines or (mode == "run" and run.returncode):
        print(f"{target}: exit status {run.returncode}\n{run.stderr[-3000:]}", file=sys.stderr)
        return None
    return json.loads(lines[-1][2:])


def sqlglot_tests(checkout, python, env):
    """What --strict rejects: tests not passing outside ACCEPTED, and modules that crashed."""
    with tempfile.TemporaryDirectory() as root:
        # Only tests/ is copied, so that `import sqlglot` cannot find the real one by accident.
        shutil.copytree(checkout / "tests", pathlib.Path(root) / "tests")
        # Where ferrosql differs on purpose, the copy expects ferrosql's SQL, so that the rest of
        # the test method still runs.
        for entry in json.loads(DEVIATIONS.read_text()):
            if "file" not in entry:  # a recorded case outside sqlglot's tests
                continue
            path = pathlib.Path(root, entry["file"])
            text = path.read_text()
            if text.count(entry["sqlglot"]) != 1:
                sys.exit(f"deviations.json: {entry['sqlglot']!r} is not exactly once in {entry['file']}")
            old, new = entry["sqlglot"], entry["ferrosql"]
            # Inside a "..." literal, quotes which we add need escaping.
            if f'"{old}"' in text:
                new = new.replace('"', '\\"')
            path.write_text(text.replace(old, new))
        passed, total, over = 0, 0, []
        print(" passed/total  module")
        for path in sorted(pathlib.Path(root, "tests").rglob("test_*.py")):
            module = ".".join(path.relative_to(root).with_suffix("").parts)
            expected = ask(python, env, "count", root, checkout, module)
            # PYTHONPATH for the bare `python` some tests spawn; -I keeps it from the child itself.
            found = ask(python, env | {"PYTHONPATH": str(COMPAT)}, "run", root, COMPAT, module)
            succeeded, errored = map(set, found or ([], []))
            missed = set(expected) - succeeded
            count = len(expected)
            total += count
            passed += count - len(missed)
            if found is None:
                over.append(f"{module} (crashed or timed out)")
            over += sorted((missed | errored) - ACCEPTED) if found else []
            print(f"{count - len(missed):>7}/{count:<5}  {module}{'  (crashed)' if found is None else ''}", flush=True)
        plain = ask(python, env, "discover", root, checkout)
    if plain != total:
        sys.exit(f"modules add up to {total} tests, plain unittest discovery finds {plain}")
    print(f"{passed}/{total} sqlglot tests pass ({sys.version.split()[0]})")
    return over


def own_tests(checkout, python, env):
    env = env | {"SQLGLOT_CHECKOUT": str(checkout), "SQLGLOT_DIR": str(checkout), "PYTHONDONTWRITEBYTECODE": "1"}
    subprocess.run([python, "-m", "pytest", "-q", "tests/python"], cwd=ROOT, env=env, check=True)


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
    parser.add_argument("--release", action="store_true", help="test an optimised build")
    parser.add_argument("--own-tests", action="store_true")
    args = parser.parse_args()
    # Imported here: the children run with -I, which leaves tools/ off the path.
    from build import build

    checkout = args.checkout.resolve()
    python, env = build(args.coverage, args.release)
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
        sys.exit("unaccepted failures:\n  " + "\n  ".join(over))


if __name__ == "__main__":
    if sys.argv[1:2] == ["--child"]:
        child(*sys.argv[2:])
    else:
        main()
