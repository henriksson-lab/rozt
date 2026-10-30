# Identity Mapping for Segmentation, Tracking, and Review

Status: implemented, 2026-10-17

## Implementation result

The four phases below are implemented in `ngff-label-map`, Blockflow's time-lapse tracking
writer, and ROZT:

- typed domains, scoped keys, validated graphs, a shared resolver, reverse membership, and exact
  composite generations;
- detection-mask rendering by detection, track, or lineage, including matching marker colors and
  typed 2D/3D selection without a required track-label raster;
- compound-key and per-timepoint relations, domain-bearing review records and gate populations,
  durable allocated track/lineage IDs, stable overlap-based identity preservation after relinking,
  optimistic revisions, atomic state replacement, and an append-only tracking edit log;
- versioned graph metadata from the Blockflow tracking writer, compatible CTC exports, the
  `ngff-identity validate|migrate` tool, and the independent reader contract in
  `docs/identity-graph-v1.md`.

Legacy segment maps, review stores, tracking tables, and materialized track-label pyramids remain
readable through adapters. New requests carry typed entities and generations; legacy numeric ID
fields remain during the compatibility period.

## Purpose

ROZT and Blockflow currently represent several related identities:

- a stored label value;
- a fragment or supervoxel;
- a segmented object in one timepoint;
- a detection row;
- a track;
- a lineage;
- a semantic class or atlas region.

They are handled by working but partly separate paths. This proposal gives them one resolution
model while preserving the different editing rules of segmentation and tracking.

The central rule is:

> Unify identity lookup, rendering, selection, color, revisioning, and caching. Keep the canonical
> segmentation and tracking editors separate because they enforce different invariants.

An editable fragment partition and a temporal tracking graph are not the same data structure. Both
can, however, expose the same read interface: map an ID in one declared domain to an ID in another.

## Current implementation

### Label images and time

ROZT reads label arrays with `t` as a real axis and selects the requested timepoint before reading
a spatial plane. Colors, selection, review filters, and inspection are then applied to the IDs in
that plane.

### Fragment to segment mapping

`ngff-label-map` stores one `u64 -> u64` map per label layer. It supports:

- identity by default;
- dense or sparse storage;
- fast remapping once per distinct ID in a tile;
- reverse lookup from a segment to its fragments;
- append-only merge, assign, undo, and redo records;
- optimistic revision checks.

ROZT applies this map before label coloring, outlining, selection, review, and 3D mask extraction.
The map has no time coordinate. It is safe across a time series only when stored fragment IDs are
unique in the map's declared scope.

### Tracking

The Blockflow time-lapse example makes `detection_id` globally unique by adding
`time_index * frame_voxel_count` to the frame's generated IDs. Its detection table stores both
`detection_id` and `track_id`; tracks and links are separate tables. It can also materialize a
second label pyramid whose pixels have been changed from detection IDs to track IDs.

ROZT recognizes the tracking table extension, follows the session timepoint, and colors categorical
track IDs with the same deterministic function used for label IDs. It has lineage, trails, track
selection, and track-level gates.

### Problems

1. A bare `u64` does not say whether it is a fragment, detection, track, or lineage.
2. Selection and review state are attached to separate label and object paths even when they refer
   to the same biological object.
3. The materialized `*-tracks` label pyramid duplicates the detection mask solely to change IDs.
4. Cache generations are assembled from special-case revisions such as `segmentMapRevision`.
5. An external time series may reuse label IDs in each frame. The current global segment map cannot
   distinguish `(t=3, id=42)` from `(t=8, id=42)`.
6. Track IDs are currently based on the first detection. They are stable during playback, but a
   future relinking edit can change the first detection and therefore the displayed identity/color.
7. A track and a lineage have different meanings. A division ends one unbranched track and starts
   daughter tracks, so stable track color does not imply one color for a whole lineage.

## Compatibility constraints

- OME-Zarr 0.6 defines integer label images, time axes, label colors, properties, and source-image
  references. It does not define a canonical segmentation-to-track relationship or an editable
  fragment partition.
- Napari's track model is a table of `track_id, t, [z,] y, x`, plus an optional parent graph. It
  does not link dense mask values to detections by itself.
- The Cell Tracking Challenge commonly exports masks relabeled with stable track labels plus a
  lineage table. ROZT should retain this as an export option.
- Custom relations therefore belong in versioned extension metadata, while ordinary images and
  tables remain valid OME-Zarr/Zarr data.

## Identity domains

Every ID belongs to an explicit domain. A domain gives meaning and scope to its numeric values.

```text
fragments  ->  detections  ->  tracks  ->  lineages
                     |
                     +----> classes / ontology terms
```

Recommended standard roles:

| Role | Meaning | Expected scope |
|---|---|---|
| `fragment` | Atomic raster region used for proofreading | dataset or timepoint |
| `detection` | One segmented object at one timepoint | dataset |
| `track` | One maximal unbranched temporal path | dataset |
| `lineage` | A connected family of tracks | dataset |
| `class` | User or model supplied semantic type | project/dataset |
| `region` | Atlas or other spatial region identity | dataset |

The role is descriptive. The stable identifier of a domain is a dataset-local string such as
`cells.fragments` or `cells.tracks`.

Internally, use a typed key rather than passing bare IDs through application state:

```rust
struct EntityKey {
    domain: DomainId,
    local_id: u64,
    timepoint: Option<u32>,
}
```

`timepoint` is present only for a timepoint-scoped domain. It must not be packed into `local_id` as
a public format convention. Packing makes overflow, migration, inspection, and interoperability
harder. First-party Blockflow writers should continue producing dataset-scoped globally unique
fragment and detection IDs because that is the fast path.

Background remains ID zero for raster domains and is never an entity.

## Typed relations

A relation maps source entities to target entities. Each relation declares:

- source and target domains;
- relation kind;
- storage or derivation source;
- revision identity;
- whether it is editable;
- behavior for an unmapped source (`identity`, `zero`, or `missing`).

The initial relation kinds are:

| Kind | Example | Canonical storage |
|---|---|---|
| `partition` | fragment -> detection | `ngff-label-map` snapshot and edit log |
| `column` | detection -> track | typed object-table columns |
| `graph_component` | track -> lineage | derived from tracking links, optionally cached |
| `lookup` | detection -> class | typed table or immutable lookup array |
| `identity` | stored labels already are track IDs | metadata only |

Relations form a directed acyclic graph for resolution. ROZT validates cycles and rejects ambiguous
paths unless metadata selects a preferred path.

### Do not turn tracking into segment-map edits

Both systems expose `source ID -> target ID`, but their mutations differ:

- segmentation edits move fragments between detections and use spatial adjacency for splitting;
- tracking edits add/remove temporal links, validate time direction and division/merge rules, and
  recompute affected tracks and lineages.

The read path should use one `IdTransform` interface. The write path must dispatch to the owner of
the relation. This shares rendering logic without losing tracking invariants.

## Metadata proposal

Use a versioned, non-OME extension until a community specification exists. A label layer declares
the domain stored in its pixels and the identity graph to use:

```json
{
  "identity_graph": {
    "version": 1,
    "stored_domain": "cells.fragments",
    "default_display_domain": "cells.detections",
    "domains": {
      "cells.fragments": {"role": "fragment", "scope": "dataset"},
      "cells.detections": {"role": "detection", "scope": "dataset"},
      "cells.tracks": {"role": "track", "scope": "dataset"},
      "cells.lineages": {"role": "lineage", "scope": "dataset"}
    },
    "relations": [
      {
        "name": "segmentation",
        "kind": "partition",
        "from": "cells.fragments",
        "to": "cells.detections",
        "path": "segment-map",
        "editable": true,
        "unmapped": "identity"
      },
      {
        "name": "tracking",
        "kind": "column",
        "from": "cells.detections",
        "to": "cells.tracks",
        "table": "../../tables/cells",
        "source_column": "detection_id",
        "target_column": "track_id"
      },
      {
        "name": "lineage",
        "kind": "graph_component",
        "from": "cells.tracks",
        "to": "cells.lineages",
        "links": "../../tables/cells-links"
      }
    ]
  }
}
```

The object table should declare the same domain names in an `identity_graph` extension. Its identity
column owns the detection domain; foreign-key columns name their target domains. This extends the
current tracking extension instead of guessing semantics from column names.

Metadata references are relative and validated like existing label/table references. ROZT should
continue reading current `segment_map` and `tracking` metadata and synthesize this graph in memory.
Writers can migrate later without requiring datasets to be rewritten.

## Resolution service

Add a shared resolver in Blockflow, used by ROZT:

```rust
trait IdentityResolver {
    fn resolve(&self, source: EntityKey, target: DomainId) -> ResolveResult;
    fn resolve_many(&self, source: DomainId, ids: &[ScopedId], target: DomainId)
        -> ResolvedBatch;
    fn members(&self, target: EntityKey, source: DomainId, time: Option<u32>)
        -> MemberSet;
    fn generation(&self, source: DomainId, target: DomainId) -> Generation;
}
```

`resolve_many` is the renderer's operation. It should retain `ngff-label-map`'s optimization of
evaluating a chain once per distinct ID in a tile. `members` powers selected masks, fragment counts,
track-wide review actions, and lineage navigation.

`Generation` is an opaque value derived from every relation on the chosen path. Cache keys use this
single typed value rather than manually appending individual revisions. The API response also says
which path and generation produced it, making stale results detectable.

## Rendering and colors

Each label layer has two independent choices:

1. **display domain**: which boundaries and identities are shown;
2. **color source**: explicit color, display identity, another identity domain, or a measurement.

Examples:

| Display | Color by | Result |
|---|---|---|
| detection | detection | per-frame segmentation colors |
| detection | track | cell keeps its color over time, detection boundaries retained |
| detection | lineage | related branches share a family color |
| fragment | detection | proofreading structure with segment color |
| track | track | track identity view, equivalent to current `*-tracks` labels |

Color lookup receives an `EntityKey`, not a bare integer. Explicit NGFF colors win when they apply
to the selected domain; otherwise ROZT hashes `(domain stable salt, local ID)`. Hashing the domain
prevents unrelated ID 7 in every layer from receiving the same color. A lineage color mode can use
one base hue per lineage and vary lightness or a secondary mark by branch depth.

The materialized `labels/<layer>-tracks` pyramid becomes an optional cache/export artifact. ROZT can
render the ordinary detection label through the detection-to-track relation without duplicating all
mask pixels. Keep reading existing track-label pyramids for compatibility and allow Blockflow to
write them for Cell Tracking Challenge or other consumers.

## Stable identity under edits

Stable color requires stable entity IDs, not merely deterministic coloring.

- Fragment IDs remain immutable.
- A segmentation merge retains one detection ID according to a documented rule; a split allocates
  a fresh detection ID for one side.
- Tracks receive durable allocated IDs. They should no longer derive their identity solely from the
  first detection once interactive relinking is supported.
- A tracking edit preserves an existing track ID for the branch with the strongest continuity and
  allocates IDs only for newly created tracks. The edit record stores the decision.
- Lineages receive durable IDs or durable roots. Recomputing graph components must preserve the
  surviving lineage ID when possible.

Use a dataset-local monotonic allocator with the same writer lock and revision discipline as edit
logs. Random IDs are unnecessary and make compact storage worse.

## Review, selection, and gating

Replace bare selected IDs with `EntityKey`. One selected biological entity can then be projected to
the current timepoint:

- selected track -> its detection at current `t`;
- selected detection -> its fragments and track;
- selected lineage -> its tracks and current detections.

Review records should also state their domain. “Delete this detection”, “exclude this whole track”,
and “toggle this lineage” are distinct durable actions. The current object and label review stores
can initially remain on disk; an adapter exposes both through one review service and records the
domain in new stores.

Gates return a typed set `(domain, IDs, generation)`. Showing a gated population becomes a normal
projection from the gate's domain to the display domain. This removes special cases for applying a
track-level gate to detection markers or label masks.

## Timepoint-scoped external labels

ROZT must not assume every producer uses globally unique IDs.

During discovery, metadata declares `scope: dataset` or `scope: timepoint` for the stored domain.
For a timepoint-scoped source, an ID is always handled as `(t, id)`. Supported storage options are:

1. one partition map per timepoint, under a small indexed collection; or
2. a sorted compound-key relation with columns `t, source_id, target_id`.

The resolver hides this difference. New Blockflow output should use dataset-scoped IDs because it
permits dense maps and the cheapest tile path. A validator should reject writable global maps over
a timepoint-scoped source rather than silently editing every occurrence of the same number.

## Revisions and concurrency

Every canonical editable relation keeps its own append-only history and optimistic revision. A
multi-relation action, such as splitting a detection and repairing its tracks, is a transaction with:

- expected input generations;
- planned edits for each relation;
- one transaction ID in every appended record;
- publish-last transaction metadata;
- recovery that treats a partly published transaction as incomplete.

Initially, ROZT should expose segmentation and tracking edits as separate actions. The transaction
format can be added before compound edits are enabled.

## Implementation sequence

### Phase 1: in-memory unification, no disk migration

1. Add `DomainId`, `EntityKey`, relation descriptors, and `IdentityResolver` to Blockflow.
2. Adapt `SegmentMap`, tracking table columns, and lineage components as relation providers.
3. Build an identity graph in ROZT from current `segment_map` and `tracking` metadata.
4. Change selection and color APIs to carry a domain with the ID.
5. Replace ad hoc renderer mappings with one requested source-to-display path.
6. Introduce one composite identity generation in tile and 3D cache keys.

### Phase 2: remove duplicate track rasters from the normal path

1. Let the label UI choose color domain: detection, track, or lineage.
2. Render detection labels through the tracking relation.
3. Keep materialized track labels as an optional cache and export.
4. Verify that raster, markers, trails, inspection, and selection return the same track identity and
   color at every timepoint.

### Phase 3: time-aware and durable editing

1. Add explicit domain scope validation and timepoint-scoped relation storage.
2. Give tracking edits durable allocated track IDs and an append-only log.
3. Make review records and gates domain-aware.
4. Add link, unlink, division, and merge-track actions using the tracking graph editor.
5. Add lineage color mode.

### Phase 4: publish and interoperate

1. Write versioned identity-graph metadata from Blockflow.
2. Add a validator and a migration command for existing output.
3. Export materialized track masks and lineage files for Cell Tracking Challenge compatibility.
4. Document the extension independently so another reader can implement it.

## Required invariants

The implementation should enforce these properties in types and validation:

1. ID zero is background and never resolves to an entity.
2. Every ID is paired with a domain; time is also required for timepoint-scoped domains.
3. A relation's source and target domains are fixed by metadata, not request strings.
4. Resolution paths are acyclic and unambiguous.
5. A rendered result reports the composite generation used to produce it.
6. Selection, color, inspection, review, and mask extraction use the same resolver path.
7. Edits use the canonical relation owner and expected revision.
8. Stable colors derive from stable target identities.
9. Label and table coordinates must reference the same coordinate system before identities are
   joined spatially.

## Recommendation

Implement Phase 1 first. It gives ROZT one identity model and removes the main source of semantic
drift without changing current datasets. Then use that resolver to color detection masks by track
on demand. Do not make the materialized track-label pyramid or a generic segment map the canonical
tracking representation: the detection/track/link tables contain the temporal information needed
for correct edits, while the resolver provides the shared fast rendering interface.
