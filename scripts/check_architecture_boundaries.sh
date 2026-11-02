#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

status=0
design_limit="${MODULE_DESIGN_LIMIT:-2500}"

while IFS= read -r -d '' source; do
    case "$source" in
        */tests.rs|*/tests/*) continue ;;
    esac
    if head -n 1 "$source" | grep -q '^// rust-refactor: test-only$'; then
        continue
    fi
    lines="$(wc -l < "$source")"
    if (( lines > design_limit )); then
        printf '%s: %d lines (architecture design limit %d)\n' \
            "$source" "$lines" "$design_limit" >&2
        status=1
    fi
done < <(find crates -type f -name '*.rs' -print0)

# Extracted production owners must declare their dependencies. Test modules may retain the
# conventional parent glob, but a top-level implementation glob recreates the flat namespace the
# modular refactor removed.
while IFS=: read -r source line content; do
    case "$source" in
        */tests.rs|*/tests/*) continue ;;
    esac
    test_start="$(rg -n -m1 '^#\[cfg\(test\)\]' "$source" | cut -d: -f1 || true)"
    if [[ -n "$test_start" ]] && (( line >= test_start )); then
        continue
    fi
    printf '%s:%s: production parent glob import is forbidden: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^(pub\([^)]*\)[[:space:]]+)?use super::\*;' crates -g '*.rs' || true)

# A parent module must not recreate a child facade with a glob re-export. Scan complete files and
# all Rust visibility spellings; limiting this to the prologue previously missed late re-exports.
while IFS=: read -r source line content; do
    case "$source" in
        */tests.rs|*/tests/*) continue ;;
    esac
    test_start="$(rg -n -m1 '^#\[cfg\(test\)\]' "$source" | cut -d: -f1 || true)"
    if [[ -n "$test_start" ]] && (( line >= test_start )); then
        continue
    fi
    printf '%s:%s: production child glob re-export is forbidden: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*pub(\([^)]*\))?[[:space:]]+use[[:space:]]+(self::|super::|crate::)[^;]*::\*;' crates -g '*.rs' || true)

exit "$status"
