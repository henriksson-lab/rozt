#!/usr/bin/env bash
# Decisions written by ROZT's search status page are catalog entries the assembly manager can read:
# build a throwaway binary against both crates, write answers the way the server does, ingest them
# with asm-catalog and compare keys and content. Release build only (AGENTS.md).
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/.." && pwd)
ASM=${ASM_CATALOG:-/data/henriksson/github/claude/imaging_ulf_stitch/assembler/crates/asm-catalog}
WORK=${WORK:-/big/henriksson/temp/search-status-interop}
TARGET=${CARGO_TARGET_DIR:-/big/henriksson/cargo-target/search-status-interop}
rm -rf "$WORK/project" "$WORK/catalog"
mkdir -p "$WORK/project/src" "$WORK/catalog"
sed -e "s#ASM_CATALOG_PATH#$ASM#" -e "s#NEWVOLIM_SEARCH_STATUS_PATH#$REPO/crates/newvolim-search-status#" \
  "$HERE/search-status-asm-interop/Cargo.toml" > "$WORK/project/Cargo.toml"
cp "$HERE/search-status-asm-interop/src/main.rs" "$WORK/project/src/main.rs"
CARGO_TARGET_DIR="$TARGET" cargo run --release --offline --quiet --manifest-path "$WORK/project/Cargo.toml" -- "$WORK/catalog"
