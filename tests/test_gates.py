"""The checks CI relies on must fail on broken input."""

import ast
import contextlib
import io
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

TOOLS = pathlib.Path(__file__).resolve().parents[1] / "tools"
sys.path.insert(0, str(TOOLS))

import run_sqlglot_tests  # noqa: E402
import upstream  # noqa: E402

COMMIT = "a" * 40


class Ratchet(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = pathlib.Path(temp.name)
        for name in ("tools", "docs", "tests/conformance"):
            (self.root / name).mkdir(parents=True)
        shutil.copy(TOOLS / "upstream.py", self.root / "tools")
        for name in ("AGENTS.md", "docs/PLAN.md"):
            self.write(name, "")
        self.write("upstream.json", json.dumps({"commit": COMMIT}))
        self.record(2)
        self.write("tests/conformance/passing.txt", "a\nb\n")
        self.env = {k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "PRE_COMMIT_"))}
        self.git("init", "-q")
        self.commit()

    def write(self, name, text):
        (self.root / name).write_text(text)

    def record(self, count):
        self.write("tests/conformance/manifest.json", json.dumps({"sqlglot_commit": COMMIT, "cases": count}))

    def git(self, *args):
        config = ["-c", "user.name=t", "-c", "user.email=t@t", "-c", "core.hooksPath=/dev/null"]
        subprocess.run(["git", *config, *args], cwd=self.root, env=self.env, check=True)

    def commit(self):
        self.git("add", "-A")
        self.git("commit", "-qm", "x", "--no-gpg-sign")

    def check(self, base="HEAD"):
        command = [sys.executable, self.root / "tools/upstream.py", "check", "--base", base]
        run = subprocess.run(command, env=self.env, capture_output=True, text=True)
        return run.returncode, run.stdout

    def test_unchanged_passes(self):
        self.assertEqual(self.check(), (0, ""))

    def test_committed_id_removal_fails(self):
        self.write("tests/conformance/passing.txt", "a\n")
        self.commit()
        code, out = self.check("HEAD~1")
        self.assertEqual(code, 1)
        self.assertIn("lost 1 id(s)", out)

    def test_missing_base_fails(self):
        self.assertIn("cannot find the base", self.check("0" * 40)[1])

    def test_fewer_recorded_cases_fail(self):
        self.record(1)
        code, out = self.check()
        self.assertEqual(code, 1)
        self.assertIn("1 cases recorded, HEAD has 2", out)

    def test_committing_a_lower_count_fails_against_the_base(self):
        self.record(1)
        self.commit()
        self.assertIn("HEAD~1 has 2", self.check("HEAD~1")[1])

    def old_layout_base(self):
        """HEAD~1 has conformance/ at the root, HEAD has it under tests/."""
        self.git("mv", "tests/conformance", "conformance")
        self.commit()
        (self.root / "tests").mkdir(exist_ok=True)
        self.git("mv", "conformance", "tests/conformance")

    def test_move_alone_passes(self):
        self.old_layout_base()
        self.commit()
        self.assertEqual(self.check("HEAD~1"), (0, ""))

    def test_id_removal_across_the_move_fails(self):
        self.old_layout_base()
        self.write("tests/conformance/passing.txt", "a\n")
        self.commit()
        self.assertIn("lost 1 id(s)", self.check("HEAD~1")[1])

    def test_lower_count_across_the_move_fails(self):
        self.old_layout_base()
        self.record(1)
        self.commit()
        self.assertIn("HEAD~1 has 2", self.check("HEAD~1")[1])


class Generators(unittest.TestCase):
    def test_registry_lists_every_source_generator_and_output(self):
        root = TOOLS.parent
        registered = {script for _, script, *_ in upstream.GENERATORS}
        # gen_executor_cases.py makes fixtures, not source
        scripts = {p.name for p in TOOLS.glob("gen_*.py")} - {"gen_executor_cases.py"}
        self.assertEqual(registered, scripts)
        for output, *_ in upstream.GENERATORS:
            self.assertTrue((root / output).is_file(), output)

    def test_unreadable_and_stale_references_are_found(self):
        with tempfile.TemporaryDirectory() as temp:
            root = pathlib.Path(temp)
            (root / "crates/a").mkdir(parents=True)
            (root / "crates/a/x.rs").write_text(
                "// py: sqlglot.tokens.gone\n// py: str.strip\n"
                "// py: a.py::C.f\n// py: a.py::C.gone\n// py: b.py::f\n"
            )
            source = ast.parse("class C:\n    def f(self): pass\n")
            repo = mock.Mock()
            repo.sources = lambda ref, paths: {p: source for p in paths if p == "sqlglot/a.py"}
            with mock.patch.object(upstream, "ROOT", root):
                self.assertEqual(upstream.lost_refs(), ["crates/a/x.rs:1"])
                self.assertEqual(
                    upstream.stale_refs(repo, "x"),
                    ["crates/a/x.rs: no file b.py", "crates/a/x.rs:4: no C.gone in a.py"],
                )

    def test_python_comments_are_read_like_rust_ones(self):
        with tempfile.TemporaryDirectory() as temp:
            root = pathlib.Path(temp)
            (root / "python").mkdir()
            (root / "python/y.py").write_text("# py: str.strip\n# py: sqlglot.gone\n    # py: a.py::f\n")
            with mock.patch.object(upstream, "ROOT", root):
                self.assertEqual(upstream.lost_refs(), ["python/y.py:2"])
                self.assertEqual(upstream.port_index()[0], {("a.py", "f"): ["python/y.py:3"]})


class Strict(unittest.TestCase):
    def over(self, ported, accepted=()):
        """--strict's complaints when `ported` is the body of a test that passes on real sqlglot."""
        with tempfile.TemporaryDirectory() as temp:
            root = pathlib.Path(temp)
            for name, body in (("real", "pass"), ("port", ported)):
                (root / name / "sqlglot").mkdir(parents=True)
                (root / name / "sqlglot/__init__.py").write_text(f"def f():\n    {body}\n")
            (root / "real/tests").mkdir()
            (root / "real/tests/__init__.py").write_text("")
            (root / "real/tests/test_x.py").write_text(
                "import unittest, sqlglot\n"
                "class T(unittest.TestCase):\n"
                "    def test_a(self):\n        sqlglot.f()\n"
            )
            (root / "none.json").write_text("[]")
            with mock.patch.multiple(
                run_sqlglot_tests,
                COMPAT=root / "port",
                ACCEPTED=set(accepted),
                TIMEOUT=5,
                DEVIATIONS=root / "none.json",
            ):
                return run_sqlglot_tests.sqlglot_tests(root / "real", sys.executable, dict(os.environ))

    def test_pass(self):
        self.assertEqual(self.over("pass"), [])

    def test_only_the_named_failure_is_accepted(self):
        self.assertEqual(self.over("raise ValueError", ["tests.test_x.T.test_a"]), [])
        self.assertEqual(self.over("raise ValueError", ["tests.test_x.T.other"]), ["tests.test_x.T.test_a"])

    def test_stand_in_doctest_ids_match(self):
        ported = "sqlglot._doctests.a.__test__.f"
        self.assertEqual(run_sqlglot_tests.plain(ported), "sqlglot.a.f")

    def test_crash_and_timeout_fail_even_if_accepted(self):
        for body in ("import os; os._exit(3)", "import time; time.sleep(60)"):
            over = self.over(body, ["tests.test_x.T.test_a"])
            self.assertEqual(over, ["tests.test_x (crashed or timed out)"])


class IssueBody(unittest.TestCase):
    def test_report_of_a_release(self):
        with tempfile.TemporaryDirectory() as temp:
            root = pathlib.Path(temp)
            repo = root / "sqlglot"
            git = ["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@t",
                   "-c", "core.hooksPath=/dev/null", "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"]
            env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}

            def release(tag, message, files):
                for name, text in files.items():
                    (repo / name).parent.mkdir(parents=True, exist_ok=True)
                    (repo / name).write_text(text)
                for command in (["add", "-A"], ["commit", "-qm", message], ["tag", tag]):
                    subprocess.run([*git, *command], env=env, check=True)

            repo.mkdir()
            subprocess.run([*git, "init", "-q"], env=env, check=True)
            release("v1.0.0", "start", {
                "sqlglot/tokens.py": "def kept(): return 1\n",
                "tests/test_a.py": "def test_old(): pass\n",
            })
            release("v1.1.0", "fix ``` @someone closes #1", {
                "sqlglot/tokens.py": "def kept(): return 2\ndef added(): pass\n",
                "tests/test_a.py": "def test_old(): pass\ndef test_new(): pass\n",
            })
            (root / "crates/a").mkdir(parents=True)
            (root / "crates/a/x.rs").write_text("// py: tokens.py::kept\n")
            (root / "upstream.json").write_text(json.dumps({"repo": "https://example.invalid/s", "commit": "v1.0.0"}))
            args = mock.Mock(repo=repo, no_fetch=True, from_ref=None, to_ref=None,
                             out=root / "out", run_generators=False)
            with (
                mock.patch.multiple(upstream, ROOT=root, PIN=root / "upstream.json"),
                mock.patch.object(upstream, "generate", side_effect=AssertionError("ran upstream code")),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                upstream.plan(args)
                body = (root / "out/v1.1.0.issue.md").read_text()
                with mock.patch.object(upstream, "ISSUE_LIMIT", 900):
                    upstream.plan(args)
                    cut = (root / "out/v1.1.0.issue.md").read_text()

            outside, inside, after = body.split("\n````")  # longer than the upstream backticks
            self.assertNotIn("@someone", outside + after)
            for line in (
                "- M sqlglot/tokens.py -> crates/a/x.rs",
                "- changed sqlglot/tokens.py::kept [PORTED crates/a/x.rs:1]",
                "- new sqlglot/tokens.py::added",
                "- new tests/test_a.py::test_new",
                "- tools/gen_tokenizers.py -> crates/ferrosql-tokenizer/src/dialect_tokenizers.rs",
                "@someone closes #1",
            ):
                self.assertIn(line, inside)
            self.assertLessEqual(len(cut), 900)
            self.assertIn("more lines left out", cut)


class MainReport(unittest.TestCase):
    def report(self, status, log):
        with tempfile.TemporaryDirectory() as temp:
            run = pathlib.Path(temp)
            (run / "commit").write_text(COMMIT)
            (run / "status").write_text(status)
            (run / "tests.log").write_text(log)
            out = run / "body.md"
            with contextlib.redirect_stdout(io.StringIO()):
                upstream.main_report(mock.Mock(dir=run, out=out))
            return out.read_text() if out.exists() else None

    def test_passing_run_posts_nothing(self):
        self.assertIsNone(self.report("0", "unaccepted failures:\n  fake\n"))

    def test_failures_are_inert_and_keyed_by_their_names(self):
        log = "noise {}\nunaccepted failures:\n  tests.a ``` @someone\n  tests.b\n"
        first, second = self.report("1", log.format(1)), self.report("1", log.format(2))
        self.assertEqual(first.splitlines()[0], second.splitlines()[0])
        outside, inside, after = first.split("\n````")
        self.assertIn("tests.a ``` @someone", inside)
        self.assertNotIn("@someone", outside + after)

    def test_broken_run_and_huge_log_stay_within_the_limit(self):
        self.assertIn("did not finish", self.report("101", "error[E0308]\n"))
        many = "unaccepted failures:\n" + "".join(f"  tests.t{n:06}\n" for n in range(20000))
        self.assertLess(len(self.report("1", many)), 65536)


if __name__ == "__main__":
    unittest.main()
