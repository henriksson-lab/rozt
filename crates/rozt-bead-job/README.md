# ROZT Bead job adapter

The ROZT server and job runner use this library for `analysis.bead-layer-distance@2`.
It validates the job payload and executable identity, passes resource limits and
progress settings to Blockflow, and checks outputs before writing `result.json`.
The analysis itself lives in Blockflow's `examples/bead-layer-distance`.
See [server configuration](../../docs/server-configuration.md) for deployment.

From the ROZT workspace root, build and test the standalone adapter with

```sh
cargo test --release -p rozt-bead-job
cargo build --release -p rozt-bead-job
target/release/rozt-bead-job --payload-schema
```

To use this binary with Blockflow's `run-comparison.sh`, set
`BEAD_ADAPTER` to the absolute path of `target/release/rozt-bead-job`.
The comparison script runs in place and writes results into its input datasets.
