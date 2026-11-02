#!/usr/bin/env bash
set -euo pipefail

# Keep capability identities compiling without presentation adapters, then exercise the default
# browser and representative independent feature families. All checks follow the release-only
# repository policy.
cargo test --release -p newvolim-ui --lib --no-default-features
cargo check --release -p newvolim-ui --target wasm32-unknown-unknown --no-default-features
cargo test --release -p newvolim-ui --lib
cargo check --release -p newvolim-ui --target wasm32-unknown-unknown
cargo check --release -p newvolim-ui --target wasm32-unknown-unknown --no-default-features \
  --features ui-all-browser
cargo check --release -p newvolim-ui --target wasm32-unknown-unknown --no-default-features \
  --features ui-page-jobs,ui-job-analysis,ui-ribbon-sam,ui-pane-gating,ui-overlay-labels
