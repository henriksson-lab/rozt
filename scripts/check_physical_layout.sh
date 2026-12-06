#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

status=0

# Raw-plane values are a durable model boundary shared by the orthogonal and analysis panes.
# Keeping them in the transport/planning implementation would let either pane grow another tile
# model and would turn the service back into one mixed physical file.
if [[ -e crates/newvolim-ui/src/app/services/raw_plane_pipeline.rs ]]; then
    echo 'raw-plane pipeline must remain a module family, not a mixed flat file' >&2
    status=1
fi
for owner in \
    crates/newvolim-ui/src/app/services/raw_plane_pipeline/mod.rs \
    crates/newvolim-ui/src/app/services/raw_plane_pipeline/model.rs; do
    if [[ ! -f "$owner" ]]; then
        echo "missing canonical raw-plane owner: $owner" >&2
        status=1
    fi
done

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
# owner. These exceptions are deliberate: the top-level directories of a crate (`src`, Cargo's
# conventional integration `tests/` roots, and asset roots named by the manifest, build or tests
# such as `schema/`, `icons/` or a bundled frontend), a binary root, a test module beside its
# owner, or one small implementation family whose parent owns the public contract.
while IFS= read -r -d '' directory; do
    entries="$(find "$directory" -mindepth 1 -maxdepth 1 -print | wc -l)"
    (( entries == 1 )) || continue
    # A crate's own top-level directory: its manifest or tooling owns it by path.
    [[ "$directory" =~ ^crates/[^/]+/[^/]+$ ]] && continue
    case "$directory" in
        crates/*/src/bin | \
        crates/*/src/*/tests | \
        crates/newvolim-io/src/source/plugin | \
        crates/newvolim-io/src/source/registry | \
        crates/newvolim-portable/src/comparison_slice | \
        crates/newvolim-portable/src/render_budget | \
        crates/newvolim-portable/src/routes/tests/render_invariants | \
        crates/newvolim-render/src/annotations | \
        crates/newvolim-render/src/planner | \
        crates/newvolim-render/src/registry)
            ;;
        *)
            printf '%s: unowned one-child directory; flatten it or add a documented owner exception\n' \
                "$directory" >&2
            status=1
            ;;
    esac
done < <(find crates -type d -print0)

exit "$status"
