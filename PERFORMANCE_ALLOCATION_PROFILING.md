# Render allocation attribution

ROZT's normal timing telemetry separates scene preparation, planning, overlay preparation, GPU
resolve/readback, presentation, encoding, queueing and browser transport. Timing alone does not
show a phase that is cheap now but creates allocator pressure for later frames, so the server also
has an opt-in allocation profiler for isolated release benchmarks.

The profiler is disabled in ordinary binaries. `allocation-profiling` wraps the system allocator
and attributes allocation calls plus requested bytes to explicit render-phase guards. Because a
global allocator observes every thread, run the focused benchmark alone and with one test thread:

```text
CARGO_TARGET_DIR=/tmp/rozt-allocation-profile \
cargo test --release -p newvolim-server --features allocation-profiling \
  native_warm_camera_frame_attributes_allocations -- --ignored --exact --nocapture \
  --test-threads=1
```

The output reports `scene-prepare`, `plan`, `overlay-prepare`, `renderer`, `presentation` and
`encode` independently. The benchmark also checks the structural warm-frame invariants available
at the ROZT/Palace boundary:

- the installed scene's source path and transfer recipe retain the same `Arc` identities;
- no scientific scene materialization runs for a camera-only request;
- renderer selection and an empty immutable overlay set allocate nothing;
- Palace reports a source-graph cache hit, so the warm camera did not reopen source metadata.

The `renderer` bucket intentionally includes the dedicated Palace worker and therefore reveals its
operator/readback/output allocation traffic. GPU content-upload counts require counters inside
Palace's runtime; they must not be inferred from low CPU time or from source-cache hits. Until that
counter is available, the plan's stronger “zero content upload” gate remains open.

## Camera-invariant recipe change

An installed socket scene now owns `PreparedNativeVolume`: one shared root and one shared scalar
source/transfer slice. Camera and refinement requests clone those handles rather than rediscovering
visible layers, rebuilding transfer functions, allocating source vectors, or copying paths on every
frame. Direct one-shot render calls keep the compatibility preparation path; the interactive socket
dispatcher cannot accidentally choose it because it accepts `PreparedScientificScene` directly.
