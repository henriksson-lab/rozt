#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

status=0

# Empty Rust files make a completed move look like a live owner and are invisible to ordinary
# module-coupling checks. Production placeholders must either contain the reviewed module owner or
# be removed; generated output is not stored below `crates/*/src`.
while IFS= read -r source; do
    printf '%s: empty production Rust source; remove the stale file or implement its owner\n' \
        "$source" >&2
    status=1
done < <(find crates -path '*/src/*.rs' -type f -empty -print | sort)

while IFS= read -r directory; do
    printf '%s: empty source directory\n' "$directory" >&2
    status=1
done < <(find crates -type d -empty -print | sort)

# One-child directories are normally a sign that a token namespace was created instead of an
# owner. These exceptions are deliberate: crate roots/assets, a test module beside its owner, or
# one small implementation family whose parent owns the public contract.
while IFS= read -r -d '' directory; do
    entries="$(find "$directory" -mindepth 1 -maxdepth 1 -print | wc -l)"
    (( entries == 1 )) || continue
    case "$directory" in
        crates/*/src | \
        crates/*/src/bin | \
        crates/newvolim-desktop/gen | \
        crates/newvolim-desktop/icons | \
        crates/newvolim-io/src/source/plugin | \
        crates/newvolim-io/src/source/registry | \
        crates/newvolim-portable/src/comparison_slice | \
        crates/newvolim-portable/src/render_budget | \
        crates/newvolim-portable/src/routes/tests/render_invariants | \
        crates/newvolim-render/src/annotations | \
        crates/newvolim-render/src/planner | \
        crates/newvolim-render/src/registry | \
        crates/newvolim-scene/src/trace_graph | \
        crates/newvolim-ui/src/app/view/raw_plane_components)
            ;;
        *)
            printf '%s: unowned one-child directory; flatten it or add a documented owner exception\n' \
                "$directory" >&2
            status=1
            ;;
    esac
done < <(find crates -type d -print0)

exit "$status"
