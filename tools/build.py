"""Build the ferrosql Python package into target/venv-X.Y, one venv per interpreter version."""

import os
import pathlib
import shlex
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]
# What sqlglot's tests import, plus the build tool.
PACKAGES = "maturin>=1,<2 duckdb pandas numpy python-dateutil pytz typing_extensions setuptools".split()


def build(coverage=False, release=False):
    """Returns (venv python, environment for running it). With `coverage`, Rust is instrumented."""
    venv = ROOT / "target" / f"venv-{sys.version_info.major}.{sys.version_info.minor}"
    python = venv / "bin" / "python"
    # The venv's bin goes on PATH: some sqlglot tests spawn a bare `python`.
    env = os.environ | {
        "VIRTUAL_ENV": str(venv),
        "PATH": f"{venv / 'bin'}{os.pathsep}{os.environ['PATH']}",
        "RUSTC_WRAPPER": "",
        "CARGO_INCREMENTAL": "0",
        "CARGO_PROFILE_DEV_DEBUG": "0",
    }

    def run(*command, **options):
        return subprocess.run(command, cwd=ROOT, env=env, check=True, **options)

    if not (venv / "bin" / "maturin").exists():
        # Cargo refuses to clean a target directory it did not create unless it carries this tag.
        venv.parent.mkdir(exist_ok=True)
        (venv.parent / "CACHEDIR.TAG").write_text("Signature: 8a477f597d28d172789f06886806bc55\n")
        run(sys.executable, "-m", "venv", venv)
        run(python, "-m", "pip", "install", "-q", *PACKAGES)
    if coverage:
        shown = run("cargo", "llvm-cov", "show-env", "--sh", capture_output=True, text=True).stdout
        for line in shown.splitlines():
            if line.startswith("export "):
                name, _, value = line[len("export ") :].partition("=")
                env[name] = "".join(shlex.split(value))
        run("cargo", "llvm-cov", "clean", "--workspace")
    run(venv / "bin" / "maturin", "develop", "-q", *["--release"] * release, "-m", "crates/ferrosql-python/Cargo.toml")
    return str(python), env
