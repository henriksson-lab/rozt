#!/usr/bin/env bash
# Decisions written by ROZT's search status page are catalog entries the assembly manager can read:
# build a throwaway binary against both crates, write answers the way the server does, ingest them
# with asm-catalog and compare keys and content. Release build only (AGENTS.md).
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/.." && pwd)
ASM=${ASM_CATALOG:-${ULF_REPO:-$REPO/../ulf_stitch}/assembler/crates/asm-search}
[[ -f "$ASM/Cargo.toml" ]] || { echo "Set ULF_REPO to the ULF checkout" >&2; exit 1; }
TARGET=${CARGO_TARGET_DIR:-$REPO/target/search-status-interop}
mkdir -p "${WORK:-${TMPDIR:-/tmp}}"
WORK=$(mktemp -d "${WORK:-${TMPDIR:-/tmp}}/search-status.XXXXXXXX")
trap 'rm -rf -- "$WORK"' EXIT
mkdir -p "$WORK/project/src" "$WORK/catalog"
sed -e "s#ASM_CATALOG_PATH#$ASM#" -e "s#NEWVOLIM_SEARCH_STATUS_PATH#$REPO/crates/newvolim-search-status#" \
  "$HERE/search-status-asm-interop/Cargo.toml" > "$WORK/project/Cargo.toml"
cp "$HERE/search-status-asm-interop/src/main.rs" "$WORK/project/src/main.rs"
CARGO_TARGET_DIR="$TARGET" cargo run --release --quiet --manifest-path "$WORK/project/Cargo.toml" -- "$WORK/catalog"
