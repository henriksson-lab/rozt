# Annotation rendering boundary

ROZT keeps annotation meaning, derived render geometry, and backend packets separate. This is an
ownership and performance boundary, not an attempt to force every visual feature into one data
type.

## Data flow

1. A domain annotation owns its stable identity, semantic content, style, and revision.
2. The exhaustive annotation projection boundary converts a complete revision into an immutable
   `AnnotationPrimitiveBatch` in physical coordinates.
3. Each source annotation has one span into the batch. Renderers use that span for picking,
   visibility, opacity, and source-specific styling without reconstructing domain objects.
4. A camera/backend projection appends directly into renderer-owned reusable storage and returns
   the appended range. Projection is transactional: an invalid source leaves no partial packet.
5. CPU picking walks the same immutable batch and source spans directly; it does not rebuild an
   expanded annotation list for each interaction.
6. Vulkan, WGPU, and 2D presentation consume backend packets or the common physical primitives;
   they do not inspect annotation semantic variants.

The immutable physical batch is the cache unit. It changes when annotation geometry or its derived
style changes, not when the camera moves. Camera projection may change every frame, so the caller
owns and reuses its output buffer. Frame-path code must use the append API rather than allocating a
vector per source span. The native Palace service retains `AnnotationProjectionScratch` across
frames; each source span is converted immediately into the final Palace packet. Opacity comes from
that span, so the hot path builds neither a full-frame intermediate record vector nor an ID map.

Persisted annotations validate geometry and opacity during deserialization and again when entering
a `Scene`. Shared annotation lanes are represented by the opaque `ValidatedAnnotations` handle.
Primitive spans also keep their ranges private and can only be created by the transactional batch
builder, so a renderer cannot fabricate an out-of-bounds span.

## What belongs in the primitive batch

Sparse vector-like content belongs here when it can be represented compactly as batched points,
segments, triangles, or a future explicitly batched mesh primitive. Graph annotations use the same
boundary as other annotations; a vessel graph is one producer of generic graph topology, not a
renderer-specific type.

Dense labels, masks, scalar fields, and image volumes do **not** expand into one primitive per voxel.
They remain texture/volume inputs and use their dedicated chunk, residency, and GPU paths. A derived
surface mesh may use a mesh batch if it has its own revision/cache key and bounded construction
cost; its source volume still remains a volume resource.

## Adding an annotation kind

- Add the semantic content to the canonical exhaustive `AnnotationContent` classification.
- Implement its physical/slice projection at that boundary.
- Preserve one stable source ID span in `AnnotationPrimitiveBatch`.
- Do not add semantic branching to individual 2D, Vulkan, WGPU, or browser renderers.
- Add projection, picking, and cache-revision tests. If the kind is dense, add a dedicated resource
  path instead of pretending it is sparse geometry.

Architecture checks reject renderer-side branching on annotation semantics. This makes partial
integration difficult: a new sparse annotation becomes visible to all primitive consumers through
one projection implementation, while dense capabilities must declare their separate composition
path explicitly.
