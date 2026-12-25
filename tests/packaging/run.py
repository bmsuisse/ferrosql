"""Build the wheel and the sdist, install each into a clean venv and test it from outside the repo.

    python3 tests/packaging/run.py

The venvs use the interpreter that runs this script. Needs uv and cargo.
"""

import os
import pathlib
import shutil
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parents[2]


def main():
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


if __name__ == "__main__":
    main()
