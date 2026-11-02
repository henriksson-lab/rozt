#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

# rust_refactor is developed beside ROZT and is deliberately not made a build dependency of the
# product workspace. CI/audits may select another release binary explicitly.
rust_refactor_bin="${RUST_REFACTOR_BIN:-../rust_refactor/target/release/rust-refactor}"
if [[ ! -x "$rust_refactor_bin" ]]; then
    printf 'release rust-refactor binary not found at %s; set RUST_REFACTOR_BIN\n' \
        "$rust_refactor_bin" >&2
    exit 2
fi
if ! command -v jq >/dev/null 2>&1; then
    echo 'jq is required to validate the versioned module-coupling report' >&2
    exit 2
fi

report="$(mktemp)"
progress="$(mktemp)"
trap 'rm -f "$report" "$progress"' EXIT

"$rust_refactor_bin" module-coupling-stats \
    --manifest-path Cargo.toml \
    --all-features \
    --format json >"$report" 2>"$progress"

if ! jq -e '
    .schema == "rust-refactor.module-coupling-stats/v1" and
    .summary.cyclicComponentCount == 0 and
    (.stronglyConnectedComponents | length) == 0
' "$report" >/dev/null; then
    echo 'semantic module dependency cycles detected:' >&2
    jq '{summary: .summary, stronglyConnectedComponents: .stronglyConnectedComponents}' \
        "$report" >&2
    exit 1
fi

jq -r '
    "module coupling: \(.summary.moduleCount) modules, " +
    "\(.summary.edgeCount) edges, 0 cyclic components"
' "$report"
