"""The Python examples run, and the book's Python and Rust code is included from examples."""

import pathlib
import re
import subprocess
import sys

import pytest

ROOT = pathlib.Path(__file__).resolve().parents[1]
EXAMPLES = sorted((ROOT / "examples/python").glob("*.py"))


@pytest.mark.parametrize("path", EXAMPLES, ids=lambda path: path.stem)
def test_example(path):
    if path.stem.startswith("tstring") and sys.version_info < (3, 14):
        pytest.skip("t-strings need Python 3.14")
    done = subprocess.run([sys.executable, path], capture_output=True, text=True, timeout=60)
    assert done.returncode == 0, done.stderr


def test_book_code_is_included_from_examples():
    for page in (ROOT / "book/src").glob("*.md"):
        for block in re.findall(r"^```(?:python|rust)\n(.*?)^```", page.read_text(), re.M | re.S):
            found = re.fullmatch(r"\{\{#include (\S+?)(?::main)?\}\}\n", block)
            assert found, f"{page.name}: code that no test runs"
            assert (page.parent / found[1]).is_file(), f"{page.name}: {found[1]}"


def test_readme_templating_matches_the_examples():
    section = (ROOT / "README.md").read_text().split("## SQL templating\n")[1].split("\n## ")[0]
    blocks = dict(re.findall(r"^```(python|rust)\n(.*?)^```", section, re.M | re.S))
    for language, path in [("python", "examples/python/tstring.py"), ("rust", "crates/ferrosql/examples/template.rs")]:
        source = [line.strip() for line in (ROOT / path).read_text().splitlines()]
        assert all(line.strip() in source for line in blocks[language].splitlines()), path
