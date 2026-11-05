#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
ui_root="$repo_root/crates/newvolim-ui"

# Trunk shares its staging directory within a checkout. Serialize publication so
# concurrent developers cannot remove another build's in-progress asset bundle.
mkdir -p "$repo_root/target"
exec 9>"$repo_root/target/rozt-ui-release.lock"
flock 9

command -v trunk >/dev/null || { echo "trunk is required" >&2; exit 1; }
command -v brotli >/dev/null || { echo "brotli is required" >&2; exit 1; }
command -v gzip >/dev/null || { echo "gzip is required" >&2; exit 1; }

(cd "$ui_root" && env NO_COLOR=false trunk build --release)

# Only content-fingerprinted assets are precompressed. index.html and stable helper names must
# continue to revalidate across deployments. Keep both encodings: Brotli is substantially smaller,
# while gzip covers older browsers and intermediaries.
find "$ui_root/dist" -maxdepth 1 -type f \
  \( -name '*.wasm' -o -name '*.js' -o -name '*.css' \) -print0 |
while IFS= read -r -d '' asset; do
  [[ "$(basename -- "$asset")" =~ -[[:xdigit:]]{16}(_bg)?\.(wasm|js|css)$ ]] || continue
  brotli --force --quality=5 --output="${asset}.br" "$asset"
  gzip -9 -n -c "$asset" > "${asset}.gz"
done
