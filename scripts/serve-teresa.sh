#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$repo_root"

exec target/release/newvolim-server \
  --bind 0.0.0.0:9876 \
  --allow-root /husky/otherdataset/teresa \
  --catalog-source teresa=/husky/otherdataset/teresa \
  --page-dir crates/newvolim-ui/dist \
  --state-dir /tmp/rozt-state \
  --job-dir /tmp/rozt-jobs \
  --job-output-root teresa=/husky/otherdataset/teresa \
  --job-cpus-per-node 8 \
  --job-max-memory-per-node 34359738368 \
  --palace-cpu-cache-bytes 4294967296 \
  --palace-gpu-cache-bytes 4294967296 \
  --palace-device 0 \
  --sam-checkpoint /home/mahogny/github/em/found/sam2-rs/checkpoints/sam2.1_hiera_tiny.safetensors \
  --sam2-small-checkpoint /home/mahogny/github/em/found/sam2-rs/checkpoints/sam2.1_hiera_small.safetensors \
  --sam2-base-plus-checkpoint /home/mahogny/github/em/found/sam2-rs/checkpoints/sam2.1_hiera_base_plus.safetensors \
  --sam2-large-checkpoint /home/mahogny/github/em/found/sam2-rs/checkpoints/sam2.1_hiera_large.safetensors \
  --sam1-checkpoint /home/mahogny/github/em/found/micro-sam-rs/checkpoints/vit_b_em_organelles.pt
