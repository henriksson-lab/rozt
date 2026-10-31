#!/usr/bin/env sh
# Keep the correctness-oriented Clippy baseline explicit. The full workspace still has substantial
# style/API-shape debt; making every style suggestion fatal would hide the classes that commonly
# signal real ownership, identity, persistence, and concurrency bugs.
set -eu

cd "$(dirname "$0")/.."

LINTS="-A clippy::all \
  -D clippy::suspicious_open_options \
  -D clippy::suspicious_assignment_formatting \
  -D clippy::unnecessary_unwrap \
  -D clippy::map_entry \
  -D clippy::await_holding_lock"

# shellcheck disable=SC2086 # LINTS is intentionally a list of rustc arguments.
cargo clippy --offline --release -p newvolim-server --lib --no-deps -- $LINTS
# shellcheck disable=SC2086
cargo clippy --offline --release -p newvolim-ui --target wasm32-unknown-unknown --no-deps -- $LINTS
