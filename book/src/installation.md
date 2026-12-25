# Installation

ferrosql is installed from git, so you need `git` and a recent Rust toolchain.

## Python

Python 3.10 or later. With uv:

```sh
uv venv
uv pip install "git+https://github.com/bmsuisse/ferrosql"
```

With pip:

```sh
python -m venv .venv
. .venv/bin/activate
pip install "git+https://github.com/bmsuisse/ferrosql"
```

## Rust

```sh
cargo add ferrosql --git https://github.com/bmsuisse/ferrosql
```

For the async API, add `--features tokio`.
