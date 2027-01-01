#!/bin/sh
set -eu

# Release-only feature matrix. Keep this deliberately small: it proves that envelopes remain
# compilable without implementations, that defaults retain today's complete server, and that one
# backend plus one independently selected job capability is a coherent deployable unit.
cargo check --release -p newvolim-server --no-default-features
minimal=$(cargo tree -p newvolim-server --no-default-features -e normal,build --prefix none)
if printf "%s\n" "$minimal" | grep -Eq "^(sam2-rs|candle-transformers) "; then
  echo "Minimal server unexpectedly includes SAM dependencies" >&2
  exit 1
fi
cargo check --release -p newvolim-server
if command -v nvcc >/dev/null 2>&1; then
  cargo check --release -p newvolim-server --all-features
else
  # `sam-cuda` is the only hardware/toolchain-qualified feature. Exercise every portable server
  # capability on CPU-only builders rather than silently pretending that CUDA was checked.
  cargo check --release -p newvolim-server --no-default-features --features \
    backend-local,backend-slurm,job-inspect,job-convert,job-measure,job-collection,job-movie,job-bead,job-registration,job-pyramid,job-sam,job-cellpose,job-stardist,renderer-native,renderer-portable,overlay-scientific
fi
cargo check --release -p newvolim-server --no-default-features \
  --features backend-local,job-inspect,renderer-portable
cargo check --release -p newvolim-server --no-default-features \
  --features backend-local,job-sam,renderer-portable,overlay-scientific

