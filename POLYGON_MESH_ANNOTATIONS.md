# Retained polygon-mesh annotations

## Contract

ROZT supports one external polygon asset format: binary glTF 2.0 (`.glb`) containing one indexed
triangle primitive. A mesh is an annotation, not an image layer, not an S3-only feature, and not
an opaque renderer object.
Its annotation owns stable identity, label, color/opacity/visibility, placement and selection. The
large immutable geometry remains a dataset-relative asset and is read through `DatasetReadPort`, so
the same document works for local, HTTPS and S3 dataset sources. The annotation document itself is
durable ROZT state on disk; only the immutable geometry bytes remain in the selected dataset
backend. Moving a dataset between local disk and S3 changes the source adapter, not the annotation
or renderer model.

Every mesh reference carries a required lowercase SHA-256 content revision. Cache identity is the
tuple `(source identity, normal relative asset path, content revision)`; an ETag or mtime may reject
stale work but may not replace the content revision. Asset paths cannot escape the dataset root.
Mesh-local positions are multiplied by `physicalUnitsPerAssetUnit` and then transformed by the
annotation's rigid placement into the dataset's declared physical XYZ coordinate system.

The admitted GLB subset is deliberately narrow and deterministic:

- one GLB JSON chunk and one BIN chunk;
- one mesh, one triangle-list primitive, indexed with unsigned 16- or 32-bit indices;
- one identity mesh node in one default scene; physical transform belongs to the annotation;
- finite `POSITION` float32 VEC3, optional finite `NORMAL` float32 VEC3;
- no material, animation, skinning, morph targets, sparse accessors, Draco/meshopt extension or external URI;
- absent normals are generated once from indexed faces;
- bounded bytes, vertices and triangles; malformed or degenerate faces reject the complete asset.

## Renderer boundary

Decoded geometry becomes an immutable indexed mesh packet: one interleaved position/normal vertex
array, one index array and one small style/object record. It is not expanded into
`OverlayPrimitive::Triangle`. Palace retains GPU buffers by the packet's immutable revision.
Rotation uploads only camera/style uniforms; changing color or opacity does not upload geometry.

Mesh projection, tile admission and rasterization are fused with the volume frame before its single
presentation readback. Coverage tests against the volume first-opacity distance. All visible mesh
annotations share the same nearest-fragment resolve so declaration order cannot make hidden
surfaces appear in front. Smooth/flat shading, two-sided rendering and wireframe are explicit style
flags. Picking uses the same indexed geometry and stable annotation ID.

## Persistence and UI

Blockflow producers and ROZT share the `spatial-mesh-asset` leaf crate. It owns the bounded GLB
codec, content hashing, immutable publication, and the storage-neutral `MeshAssetRef` and
`MeshObject` interchange records. The canonical portable dataset layout is
`annotations/meshes/assets/<sha256>.glb` plus
`annotations/meshes/objects/<object-id>.json`. Producers publish geometry first and the small
object record last. Local publication is atomic; S3 implementations use the same reader/writer
traits and immutable-key rule. ROZT maps the neutral asset reference into its annotation model;
visibility, color, selection and review history remain viewer state and are not geometry identity.

The physical-object collection accepts inline small `TriangleMesh` annotations for compatibility
and retained `MeshAsset` annotations for durable meshes. The Surfaces card exposes visibility,
opacity, color override, filled/wireframe, smooth/flat shading and two-sided controls. Deleting an
annotation removes its reference and review state, never the dataset asset.

## Acceptance

Release browser evidence must use a real volume plus a mesh of at least 10,000 faces. It must verify
scientific viewport pixels, correct volume/mesh occlusion, first useful frame, sustained rotation,
one asset fetch/decode/upload per immutable revision, bounded traffic, tab return, hidden-volume
mode, picking, and atomic behavior for truncated/hash-mismatched assets.

The release browser oracle is `scripts/test_mesh_annotation_browser.cjs`. Its fixture generator is
`scripts/generate_mesh_acceptance_fixture.py`; generated data is test evidence, not a required runtime
asset. The 2026-11-13 acceptance used a real Bjorn volume plus a 10,368-face mesh at DPR 1 and 2.
It checked scientific volume and mesh pixels independently, every rotation sample, retained tab
return, mesh-only display, HTTP failures and bounded physical-object requests. The server renderer
was Palace WGPU on an NVIDIA Quadro RTX 5000 through Vulkan. Focused release tests additionally
cover strict GLB validation, hash failure atomicity, single-read geometry reuse, style-only GPU
reuse, depth occlusion and a 20,000-face picking BVH.

`scripts/benchmark_mesh_only_browser.cjs` is the performance oracle. It instruments actual canvas
presentations and never screenshots or reads pixels in the hot loop. On 2026-11-13, the release
server's Vulkan renderer on an NVIDIA Quadro RTX 5000 presented the retained 10,368-face mesh at
60.0 fps (41.6 ms first response, 16.8 ms median and 22.5 ms p95 intervals). With a visible
5,000-segment trace graph beside it, it presented 58.5 fps (69 ms first response, 16.3 ms median,
31.5 ms p95, 3 of 160 requests superseded). Both exceed the required 20 presented fps. These are
interactive frames: the adaptive controller used a 609×416 backing frame for the 1220×834 CSS pane;
the settled frame remains full resolution. The hidden-volume plan is `EmptyScene`, so these cases
perform no volume page selection, ray generation, or voxel sampling.

## Deployment

Build the server and UI only in release mode, copy the UI output to a versioned directory, and
atomically point `target/teresa-ui-current` at it. `scripts/serve-teresa.sh` selects that bundle when
present and keeps review-state JSON on persistent local disk. Replacing or deleting the GLB is not
part of annotation deletion: dataset asset lifecycle is deliberately separate from review-state
lifecycle.
