#!/usr/bin/env bash
# Development/acceptance server for the B-spline layer branch. It never touches the production
# Teresa service (port 9876) or its review state: port, state and job directories are separate.
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
target_dir=${CARGO_TARGET_DIR:-/big/henriksson/cargo-target/newvolim-bspline}
port=${ROZT_BSPLINE_PORT:-9877}
scratch=${ROZT_BSPLINE_SCRATCH:-/big/henriksson/temp/rozt-bspline}
data_root=${ROZT_BSPLINE_DATA:-/husky/otherdataset/teresa/ahlgren/stitched/slab_face_fitting_v1/bspline_test}
mkdir -p "$scratch/state" "$scratch/jobs"

exec "$target_dir/release/newvolim-server" \
  --bind "127.0.0.1:$port" \
  --allow-root "$data_root" \
  --catalog-source "bspline=$data_root" \
  --page-dir "${ROZT_PAGE_DIR:-$repo_root/crates/newvolim-ui/dist}" \
  --state-dir "$scratch/state" \
  --job-dir "$scratch/jobs" \
  --palace-cpu-cache-bytes 1073741824 \
  --palace-gpu-cache-bytes 1073741824 \
  --palace-device 0
