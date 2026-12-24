#!/bin/sh
# Builds the ferrosql_core extension and runs its Python tests against the real sqlglot.
#   tools/test_core_python.sh SQLGLOT_CHECKOUT [--coverage]
# --coverage reports Rust line coverage of those tests (needs cargo-llvm-cov).
set -eu
sqlglot=$(cd "$1" && pwd)
cd "$(dirname "$0")/.."
export CARGO_INCREMENTAL=0

if [ "${2:-}" = --coverage ]; then
    export RUSTC_WRAPPER=""
    eval "$(cargo llvm-cov show-env --sh)"
    export CARGO_TARGET_DIR="$PWD/target/llvm-cov-target"
    export LLVM_PROFILE_FILE="$CARGO_TARGET_DIR/ferrosql-%p-%16m.profraw"
    cargo llvm-cov clean --workspace >/dev/null 2>&1
fi

cargo build -q -p ferrosql-core-python
built="${CARGO_TARGET_DIR:-target}/debug"
package=$(mktemp -d)
cp -R crates/ferrosql-core-python/python/ferrosql_core "$package/"
if [ -f "$built/lib_ferrosql_core.dylib" ]; then
    cp "$built/lib_ferrosql_core.dylib" "$package/ferrosql_core/_ferrosql_core.abi3.so"
else
    cp "$built/lib_ferrosql_core.so" "$package/ferrosql_core/_ferrosql_core.abi3.so"
fi

status=0
# the recordings, and the port, iterate sqlglot's sets in the order of hash seed 0
PYTHONHASHSEED=0 PYTHONDONTWRITEBYTECODE=1 PYTHONPATH="$package:$sqlglot" \
    python3 crates/ferrosql-core-python/tests/test_core.py || status=$?

if [ "${2:-}" = --coverage ]; then
    if [ "${3:-}" = --cargo-tests ]; then
        cargo test -q -p ferrosql-core
    fi
    cargo llvm-cov report --ignore-filename-regex '(dialects/data|dialect_tokenizers|ast/kinds)\.rs'
fi
rm -rf "$package"
exit $status
