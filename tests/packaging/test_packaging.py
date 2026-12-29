"""Build the wheel and the sdist, install each into a clean venv and test it from outside the repo.

    pytest tests/packaging

The venvs use the interpreter that runs pytest. Needs uv and cargo.
"""

import os
import pathlib
import shutil
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parents[2]

# Run in the venv: a file which imports every public submodule, for pyright to resolve. The
# submodules are made at run time, so each needs a stub, and no stub may be left over.
WRITE_IMPORTS = """
import importlib.metadata, pathlib, sys
import ferrosql

found = {m for m in sys.modules if m.startswith("ferrosql.") and m != "ferrosql.ferrosql"}
found = sorted(m for m in found if "._" not in m)
stubs = {".".join(f.with_suffix("").parts) for f in importlib.metadata.files("ferrosql") if f.suffix == ".pyi"}
stubs = {s.removesuffix(".__init__").replace("ferrosql-stubs", "ferrosql") for s in stubs}
assert stubs - {"ferrosql"} == set(found), stubs ^ set(found)

lines = [f"import {m}" for m in found]
for number, module in enumerate(found):
    parent, name = module.rsplit(".", 1)
    lines.append(f"from {parent} import {name} as _{number}")
lines += [
    "from ferrosql import diff, exp, parse_one",
    "from ferrosql.dialects.dialect import Dialect",
    "from ferrosql.expressions import Expression, array",
    "from ferrosql.optimizer import optimize",
    "class Mine(Dialect): pass",
    "def walk(node: exp.Expression) -> Expression: return optimize(node)",
    # as code for older sqlglot annotates it
    "def parsed() -> exp.Expression: return parse_one('a')",
    "for node in parse_one('a').walk(): walk(node)",
    "diff(parse_one('a'), parse_one('b'))",
    "array(1)",
    "def one() -> exp.Column: return exp.column('a')",
    "def read() -> exp.Dot: return exp.column('a', fields=['b'])",
    # each has to be an error: an ignore which ignores nothing is reported
    "import ferrosql",
    "ferrosql.transpile('x', reed='mysql')  # pyright: ignore[reportCallIssue]",
    "ferrosql.parse_one('x').sql(prety=True)  # pyright: ignore[reportCallIssue]",
    "ferrosql.nothing_here  # pyright: ignore[reportAttributeAccessIssue]",
]
lines.insert(0, "# pyright: reportUnnecessaryTypeIgnoreComment=error")
pathlib.Path(sys.argv[1]).write_text(chr(10).join(lines))
"""


def test_installed_wheel_and_sdist():
    # Both builds of the sdist, and the wheel, share their dependencies' compiled artifacts.
    env = os.environ | {"CARGO_TARGET_DIR": str(ROOT / "target" / "packaging")}

    def run(*command, cwd):
        subprocess.run(command, cwd=cwd, env=env, check=True)

    with tempfile.TemporaryDirectory() as temporary:
        work = pathlib.Path(temporary)
        # The wheel is built from the sdist, so the sdist has to be complete.
        run("uv", "build", "--out-dir", work / "dist", cwd=ROOT)
        test = shutil.copy(ROOT / "tests/packaging/installed.py", work)
        for pattern in ("*.whl", "*.tar.gz"):
            (artifact,) = (work / "dist").glob(pattern)
            venv = work / f"venv-{artifact.suffix[1:]}"
            python = venv / "bin" / "python"
            print(f"== {artifact.name}", flush=True)
            run("uv", "venv", "-q", "--python", sys.executable, venv, cwd=work)
            # --no-cache: an sdist is otherwise not rebuilt while its version stays the same.
            run("uv", "pip", "install", "-q", "--no-cache", "--python", python, artifact, cwd=work)
            run(python, "-I", test, cwd=work)
            imports = work / "imports.py"
            run(python, "-I", "-c", WRITE_IMPORTS, imports, cwd=work)
            pyright = ("uvx", "--from", "pyright[nodejs]", "pyright", "--pythonpath", python)
            # 3.14 for the t-strings of the examples
            run(*pyright, "--pythonversion", "3.14", imports, ROOT / "examples/python", cwd=work)
            run("uvx", "ty", "check", "--python", venv, "--python-version", "3.14", ROOT / "examples/python", cwd=work)
