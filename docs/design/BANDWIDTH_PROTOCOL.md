# ROZT bandwidth protocol

Status: implemented and release-validated (2026-11-03).

## Design rules

1. Scientific pixels stay typed. Two-dimensional intensity transport uses native-width scalar
   fragments and browser-side LUT/compositing; it is not converted to server-colored images.
2. Immutable identities are explicit. Cache keys include dataset publication/source revision,
   level, channel, plane/cut and, for high-zoom transport, the exact storage-chunk-relative crop.
3. Compression belongs to the representation owner. Typed JSON is negotiated centrally; already
   encoded images are not generically recompressed; fingerprinted static assets are precompressed.
4. Large numeric tables use versioned columnar binary envelopes. Ordinary control messages remain
   typed JSON because replacing small JSON with a generic binary serializer would add complexity
   without meaningful byte savings.
5. Supersedable interaction may be lossy and resolution-adaptive. Settled/final scientific views
   remain lossless. Policy decisions use measured render, encode, delivery and byte costs.
6. Bytes which the client will not present must not be sent. Coalescing and refinement checkpoint
   policy are server-owned; presentation disposition is measured at the client.
7. Every new representation has strict length/version validation and a byte-budget regression.

## Baseline evidence

Measured against the release server before this work:

- fingerprinted Wasm: 65,885,435 bytes uncompressed; 3.60 MB Brotli q5, 7.98 MB gzip-fast;
- dataset catalog: 1,325,306 bytes uncompressed; 247.5 KB gzip-fast, 175.6 KB zstd-fast;
- `2079_merged_registered` cold 2-D source fragments: 158,690 native bytes, 18,582 bytes gzip;
- `bjorn-2466-center` cold 2-D source fragments: 65,692 native bytes, 50,555 bytes gzip;
- analysis PCA sample: 1,835,554 bytes for 3,781 row-JSON points;
- 400x300 3-D interaction: 19,710 bytes lossless WebP versus 14,328 bytes lossy WebP;
- a camera command is 88 protocol bytes and a volume frame has 212 protocol bytes before
  attachments, so render framing is not a meaningful optimization target.

## Implemented protocol directions

- Prebuild Brotli and gzip variants for fingerprinted Wasm/JS/CSS. Serve them by content
  negotiation. Only fingerprinted assets are immutable; `index.html`, helpers and every `/v1/`
  response retain representation-appropriate validation.
- Compress sizable typed JSON at the typed route boundary. The catalog additionally has an exact
  body validator. Direct dataset URLs resolve a partial one-record catalog and its exact source
  revision through the same cache used by image descriptors; they do not mount a provisional tab
  or transfer the complete catalog. The complete catalog hydrates once when the browser or Jobs
  dataset selectors need it.
- Preserve `RZC1` native scalar fragments. Source plans and fragments are single-flight. At high
  magnification, fixed transport regions crop from the decoded server chunk cache, avoiding
  whole-512x512-plane transfer for a small visible area.
- Label tiles choose the smallest strict representation among raw u64, row-bounded RLE, and a
  palette with bit-packed local indices.
- Analysis embeddings use `RZEC`, a versioned, dictionary-coded columnar MessagePack envelope.
  Dataset/table/domain/revision strings occur once; fixed arrays carry identifiers, locators,
  coordinates and optional color columns.
- The render binary envelope is versioned when reserved bytes gain meaning. Interactive requests
  carry a policy-selected WebP quality; final requests ignore it and remain lossless.
- Intermediate refinement continues on the server, but nonfinal checkpoint images are not emitted
  when the client would discard them.
- Typed transport telemetry aggregates bytes by message kind, codec, progress and client
  disposition (presented, cached, superseded or discarded), and records effective throughput.

## Release acceptance

- Static cold transfer is content-encoded and the Wasm transfer is below 10 MB.
- A full catalog negotiates compression, a matching validator returns 304, and a direct dataset
  open does not transfer the full catalog.
- Pane startup issues at most one in-flight source plan for each immutable plan key.
- A high-zoom crop transfers no more scalar values than its intersecting transport subtiles.
- Adaptive label and columnar embedding round trips preserve the domain model exactly and beat
  their raw/row baselines in committed byte-budget tests.
- A camera burst emits useful monotonic preview/final frames, no discarded refinement checkpoint,
  and records typed byte dispositions.
- Automatic motion policy can enter and leave lossy mode from measured costs; final frames are
  always lossless.

## Validation evidence

- The release UI build produces a 66,069,303-byte identity Wasm asset and a 3,631,112-byte
  Brotli representation. The server negotiates `content-encoding: br` and serves the fingerprinted
  representation with `public, max-age=31536000, immutable`; `index.html` remains `no-cache`.
- The catalog negotiates gzip with `Vary: accept-encoding`, publishes a weak semantic ETag that is
  valid across content codings, and returns `304 Not Modified` for a matching validator.
- A direct open requests only its exact one-record catalog before dataset bootstrap. The guarded
  provisional fallback requests only the descriptor, then starts features, annotations, settings
  and rendering under the exact authority; superseded cold requests are never launched.
- All 95 release protocol tests pass, including columnar embedding byte budgets, adaptive label
  encoding selection, corrupt/version rejection, and render-envelope v5 compatibility checks.
- Focused release tests pass for fixed high-zoom subtiles, decoded-full versus transmitted-crop
  admission accounting, and server-side refinement without redundant checkpoint transmission.
- The release Wasm target and release server build pass. The frame-socket benchmark/parser suite
  passes all 12 protocol-v5 tests.
- The deployed Nedal PCA query transfers 486,688 bytes as `RZEC` instead of 1,835,554 bytes as
  row JSON (73.5% fewer bytes). A live Palace/Vulkan camera burst coalesces three requests into
  two monotonic preview frames, and a following final request is delivered losslessly.
- A real cache-cold Chromium run recovers from an injected first-request HTTP 503 with exactly one
  retry; no duplicate source-plan fan-out is observed.

