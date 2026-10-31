#!/usr/bin/env bash
set -euo pipefail

max_lines="${1:-5000}"
soft_lines="${MODULE_SOFT_LIMIT:-4500}"
status=0

while IFS= read -r -d '' source; do
    if head -n 1 "$source" | grep -q '^// rust-refactor: test-only$'; then
        continue
    fi
    lines="$(wc -l < "$source")"
    if (( lines > max_lines )); then
        printf '%s: %d lines (maximum %d)\n' "$source" "$lines" "$max_lines" >&2
        status=1
    elif (( lines > soft_lines )); then
        printf '%s: %d lines (soft limit %d; plan an ownership split)\n' \
            "$source" "$lines" "$soft_lines" >&2
    fi
done < <(find crates -type f -name '*.rs' -print0)

exit "$status"
