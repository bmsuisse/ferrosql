# sqlglot's Makefile targets, with the commands of .github/workflows/port.yml.

export CARGO_INCREMENTAL := "0"
export CARGO_PROFILE_DEV_DEBUG := "0"
export UV_PYTHON_PREFERENCE := "only-managed"

py := "uv run --no-project --python 3.13"

# List the recipes
default:
    @just --list

# Format, lint and parity checks
style:
    cargo fmt
    cargo clippy --workspace --all-targets -- -D warnings
    {{py}} python tools/upstream.py check

# Rust tests only
unit:
    cargo test --workspace

# unit, conformance replay, pytest and sqlglot's tests
test: unit (_suite "")

# unit against an optimised build
unitc:
    cargo test --workspace --release

# test against optimised builds
testc: unitc (_suite "--release")

# style and test
check: style test

# Build the user book into book/book (needs mdbook)
docs:
    mdbook build book

# Coverage-guided fuzzing (nightly, `cargo install cargo-fuzz`): target is parse, optimize or lineage.
# Findings land in fuzz/artifacts/<target>; replay one with `cargo +nightly fuzz run -s none <target> <file>`
fuzz target="parse" seconds="900" jobs="4":
    {{py}} python fuzz/seed.py
    mkdir -p fuzz/artifacts/{{target}}
    cargo +nightly fuzz run -s none {{target}} -- -fork={{jobs}} -ignore_crashes=1 -ignore_timeouts=1 -ignore_ooms=1 \
        -timeout=5 -rss_limit_mb=2048 -max_len=4096 -dict=fuzz/sql.dict -max_total_time={{seconds}}

# Remove build artifacts and coverage profiles
clean:
    cargo clean
    find . -name '*.profraw' -type f -delete

_suite release:
    #!/usr/bin/env bash
    set -euo pipefail
    # Recording rewrites these two committed files: put back what was there.
    saved=$(mktemp -d)
    cp tests/conformance/{manifest,uncaptured}.json "$saved"
    trap 'cp "$saved"/*.json tests/conformance/; rm -rf "$saved"' EXIT
    {{py}} python tools/upstream.py record
    cargo run --release -p ferrosql-conformance
    commit=$({{py}} python -c 'import json; print(json.load(open("upstream.json"))["commit"])')
    checkout=$({{py}} python tools/upstream.py checkout "$commit")
    # Builds the package into target/venv-3.13, which pytest then uses.
    {{py}} python tools/run_sqlglot_tests.py "$checkout" --strict {{release}}
    SQLGLOT_CHECKOUT="$checkout" PYTHONHASHSEED=0 \
        target/venv-3.13/bin/python -m pytest --ignore=tests/test_conformance.py --ignore=tests/packaging
    {{py}} --with pytest python -m pytest tests/packaging
