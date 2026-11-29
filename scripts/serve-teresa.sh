#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$repo_root"

# Review labels/history are valuable training data; keep them outside temporary storage.
review_state_base=${XDG_STATE_HOME:-"$HOME/.local/state"}
review_state_dir=${ROZT_STATE_DIR:-"$review_state_base/rozt/teresa-review-state"}
# A versioned Teresa bundle keeps another service sharing dist on its own UI/backend pair.
default_page_dir="$repo_root/crates/newvolim-ui/dist"
if [[ -f "$repo_root/target/teresa-ui-current/index.html" ]]; then
  default_page_dir="$repo_root/target/teresa-ui-current"
fi
page_dir=${ROZT_PAGE_DIR:-"$default_page_dir"}
echo "serve-teresa: UI bundle $(readlink -f "$page_dir")" >&2
# The pinned bundle only changes through scripts/publish-teresa-ui.sh. Warn when the server binary
# is newer than the UI being served: a backend/UI pair from different builds can silently lack
# (or mis-handle) newer features.
if [[ target/release/newvolim-server -nt "$page_dir/index.html" ]]; then
  echo "serve-teresa: WARNING target/release/newvolim-server is newer than the served UI bundle." >&2
  echo "serve-teresa:   publish the current UI build with scripts/publish-teresa-ui.sh, or set ROZT_PAGE_DIR." >&2
fi

server_args=(
  --bind 0.0.0.0:9876 \
  --allow-root /husky/otherdataset/teresa \
  --catalog-source teresa=/husky/otherdataset/teresa \
  --page-dir "$page_dir" \
  --state-dir "$review_state_dir" \
  --job-dir /tmp/rozt-jobs \
  --job-output-root teresa=/husky/otherdataset/teresa \
  --job-cpus-per-node 8 \
  --job-max-memory-per-node 34359738368 \
  --palace-cpu-cache-bytes 34359738368 \
  --palace-gpu-cache-bytes 4294967296 \
  --palace-gpu-cache-max-bytes 6442450944 \
  --source-cache-bytes 8589934592 \
  --palace-device 0
)

bead_executable=${ROZT_BEAD_EXECUTABLE:-"$repo_root/../blockflow/target/release/bead-layer-distance"}
if [[ -x "$bead_executable" ]]; then
  server_args+=(--bead-job-executable "$bead_executable")
fi

# Model repositories can be moved independently of ROZT. A missing optional checkpoint must not
# take down the image server; the server supplies its inspectable development predictor whenever
# no native checkpoint is configured. The server takes one SAM1 checkpoint: micro-SAM's light
# microscopy ViT-B (vit_b_lm) segments light-sheet vessel lumens far better than the EM organelles
# model (vit_b_em_organelles.pt, same directory).
sam2_checkpoints=${ROZT_SAM2_CHECKPOINT_DIR:-/home/mahogny/github/claude/sam2-rs/checkpoints}
sam1_checkpoint=${ROZT_SAM1_CHECKPOINT:-/home/mahogny/github/em/found/micro-sam-rs/checkpoints/vit_b_lm.pt}
optional_checkpoints=(
  "--sam-checkpoint:$sam2_checkpoints/sam2.1_hiera_tiny.safetensors"
  "--sam2-small-checkpoint:$sam2_checkpoints/sam2.1_hiera_small.safetensors"
  "--sam2-base-plus-checkpoint:$sam2_checkpoints/sam2.1_hiera_base_plus.safetensors"
  "--sam2-large-checkpoint:$sam2_checkpoints/sam2.1_hiera_large.safetensors"
  "--sam1-checkpoint:$sam1_checkpoint"
)
for checkpoint in "${optional_checkpoints[@]}"; do
  option=${checkpoint%%:*}
  path=${checkpoint#*:}
  if [[ -f "$path" ]]; then
    server_args+=("$option" "$path")
  else
    echo "serve-teresa: WARNING $option checkpoint $path not found; model not offered." >&2
  fi
done

# The server cannot share its port: name the process holding it instead of failing on bind.
if command -v ss >/dev/null && ss -Hltn 'sport = :9876' | grep -q .; then
  holder=$(ss -Hltnp 'sport = :9876' | grep -o 'pid=[0-9]*' | head -1 | cut -d= -f2)
  echo "serve-teresa: port 9876 is already in use${holder:+ by PID $holder ($(ps -o args= -p "$holder" | cut -c1-80))}." >&2
  echo "serve-teresa:   stop it first (kill ${holder:-<pid>}), then run this script again." >&2
  exit 1
fi

exec target/release/newvolim-server "${server_args[@]}"
