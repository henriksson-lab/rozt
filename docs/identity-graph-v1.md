# ROZT identity graph extension, version 1

This extension states what integer IDs mean and how a reader can move between stored label
pixels, detections, tracks, lineages, classes, and regions. It supplements OME-Zarr label and
table metadata. Removing it leaves an ordinary valid Zarr dataset.

## Graph metadata

Store `identity_graph` in the `attributes` object of a label group and in the extension map of
related object tables. The complete schema is represented by
`ngff_label_map::IdentityGraphMetadata`.

```json
{
  "identity_graph": {
    "version": 1,
    "stored_domain": "cells.detections",
    "default_display_domain": "cells.detections",
    "domains": {
      "cells.detections": {"role": "detection", "scope": "dataset"},
      "cells.tracks": {"role": "track", "scope": "dataset"},
      "cells.lineages": {"role": "lineage", "scope": "dataset"}
    },
    "relations": [
      {
        "name": "tracking",
        "kind": "column",
        "from": "cells.detections",
        "to": "cells.tracks",
        "parameters": {
          "table": "../../tables/cells",
          "source_column": "detection_id",
          "target_column": "track_id"
        }
      },
      {
        "name": "lineage",
        "kind": "graph_component",
        "from": "cells.tracks",
        "to": "cells.lineages",
        "parameters": {"links": "../../tables/cells-links"}
      }
    ]
  }
}
```

Domain names contain ASCII letters, digits, `.`, `_`, or `-`. ID zero is background. A dataset
scoped entity is `{domain, localId}`. A timepoint scoped entity also requires `timepoint`.
Relations form an acyclic graph and there must be exactly one path between any requested source
and target.

Relation kinds are `partition`, `column`, `graph_component`, `lookup`, and `identity`.
`unmapped` is `missing`, `zero`, or `identity`. An editable relation identifies the subsystem
which owns mutations; tracking links are never edited through a segmentation partition map.

## Timepoint scoped relations

A global numeric map is invalid for an editable timepoint scoped source. Two explicit formats are
supported through relation parameters:

- `{"storage":"compound_key","path":"relations/segments.json"}` stores a serialized
  `ScopedRelation`. Each entry has typed `source` and `target` keys.
- `{"storage":"per_timepoint","path":"relations/segments-by-time.json"}` stores
  `{"revision":4,"maps":{"0":{"7":100},"1":{"7":200}}}`. ROZT expands it to the same
  compound-key relation during discovery.

The source and target scopes in stored data must equal the declared domain scopes. Discovery
rejects a writable global partition over timepoint scoped IDs.

## Generations and cache correctness

Each canonical relation supplies a revision. A resolved path reports a `Generation`, the ordered
list of relation names and exact revisions. ROZT publishes one generation for every reachable
render domain and places the selected value in tile and selected-mask requests. A stale request
returns HTTP 409. This makes cache correctness depend on declared state rather than manually
remembering which subsystem changed.

## Tracking edits

Blockflow writes `tracking/<layer>/identity-state.json`. It contains explicit detection-to-track
and track-to-lineage assignments, forward-time detection links, monotonic allocators, and a
revision. Track and lineage IDs therefore remain durable when links change. ROZT appends accepted
records to `identity-edits.jsonl` and atomically replaces the state. Operations are `link`,
`unlink`, `assign_track`, and `assign_lineage`; link kinds encode continuation, division, merge,
or gap. Every edit includes an expected revision.

The ordinary detection, track, and link tables remain the interoperable immutable result. A
materialized track-label pyramid remains an optional cache or export for Cell Tracking Challenge
consumers. ROZT can color the detection raster by track or lineage and can project a selected
track or lineage back to its current mask without that duplicate pyramid.

## Review and gates

New review stores declare their identity domain. Review mutations may carry typed `EntityKey`
values; numeric `ids` remain a legacy adapter. Gate evaluation returns a typed population
reference consisting of its domain, generation, count, and server token. This keeps a detection,
track, and lineage action distinguishable even when their numeric values happen to match.

## Tools

The Blockflow `ngff-label-map` crate installs:

```text
ngff-identity validate LABEL_GROUP
ngff-identity migrate LABEL_GROUP LAYER_NAME
```

`validate` checks graph structure, scopes, paths, and time aware editable storage. `migrate`
preserves existing Zarr metadata and adds a version 1 graph for a legacy plain label or
fragment-to-segment label. It is idempotent and deliberately does not infer tracking semantics
from arbitrary column names.
