#!/usr/bin/env bash
# Publish the current UI build (crates/newvolim-ui/dist) as a versioned Teresa bundle and point
# target/teresa-ui-current at it, so scripts/serve-teresa.sh serves it. Build first with
# scripts/build-ui-release.sh (or trunk build --release). Missing precompressed variants of
# fingerprinted assets are created in the bundle copy. Restart the 9876 server afterwards.
#
# usage: scripts/publish-teresa-ui.sh [NAME]   (bundle target/teresa-ui-NAME; default: date+commit)
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$repo_root"
dist=crates/newvolim-ui/dist
[[ -f "$dist/index.html" ]] || { echo "no UI build in $dist; run scripts/build-ui-release.sh" >&2; exit 1; }

name=${1:-"$(date -u +%Y%m%dT%H%M%SZ)-$(git rev-parse --short HEAD)"}
bundle="target/teresa-ui-$name"
[[ -e "$bundle" ]] && { echo "$bundle already exists" >&2; exit 1; }

mkdir -p target
exec 9>"target/rozt-ui-release.lock"   # same lock as build-ui-release.sh: never copy a half-written dist
flock 9

tmp="$bundle.partial"
rm -rf "$tmp"
cp -a "$dist" "$tmp"
find "$tmp" -maxdepth 1 -type f \( -name '*.wasm' -o -name '*.js' -o -name '*.css' \) -print0 |
while IFS= read -r -d '' asset; do
  [[ "$(basename -- "$asset")" =~ -[[:xdigit:]]{16}(_bg)?\.(wasm|js|css)$ ]] || continue
  [[ -f "$asset.br" ]] || brotli --force --quality=5 --output="$asset.br" "$asset"
  [[ -f "$asset.gz" ]] || gzip -9 -n -c "$asset" > "$asset.gz"
done
mv "$tmp" "$bundle"

ln -sfn "teresa-ui-$name" target/teresa-ui-current.new
mv -T target/teresa-ui-current.new target/teresa-ui-current
echo "target/teresa-ui-current -> teresa-ui-$name (restart the 9876 server to serve it)"
