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
    done = subprocess.run([sys.executable, path], capture_output=True, text=True, timeout=60)
    assert done.returncode == 0, done.stderr


def test_book_code_is_included_from_examples():
    for page in (ROOT / "book/src").glob("*.md"):
        for block in re.findall(r"^```(?:python|rust)\n(.*?)^```", page.read_text(), re.M | re.S):
            found = re.fullmatch(r"\{\{#include (\S+?)(?::main)?\}\}\n", block)
            assert found, f"{page.name}: code that no test runs"
            assert (page.parent / found[1]).is_file(), f"{page.name}: {found[1]}"
