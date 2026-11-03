# Shared property system plan

Status: active; canonical contracts plus tracking/lineage and image-metadata adapters are implemented.

Goal: let ROZT attach typed properties to image metadata, authored annotations, detections,
tracks, lineages, division events, tracking links, trace graphs, graph nodes and graph edges while
reusing validation, querying, gating, editing and presentation code. Domain topology, scientific
state and persistence lifecycles remain strongly typed and independently owned.

This plan follows parallel audits of protocol/domain, server/storage and UI code. The audits found
that ROZT already uses traits well at genuine behavioral boundaries (`DatasetReadPort`, job
execution/publication ports, `CollectionQueryEngine`, and annotation projection). Property handling
is the exception: it has almost no shared trait boundary and materially duplicates the same ideas.

## 1. Existing representations and duplication

Today at least five incompatible models represent property-like data:

- `LineagePropertyValue` supports boolean, category, number and text, but has no shared schema.
- `ImageMetadataProperty` repeats display name, unit and description inside each value.
- authored annotations split numeric `measurements` from string `metadata`.
- trace graphs, nodes and edges each use unchecked `BTreeMap<String, String>` attributes;
  vessel tracing serializes structured algorithm state, numbers and booleans into those strings.
- object/collection columns use separate physical schemas and repeat gate/color/format decisions.

Consequences already visible in the code:

- image-metadata conversion and formatting are exhaustively matched in server catalog, collection,
  job and UI modules;
- track and lineage property editors are nearly identical but create only category values;
- gateable/numeric column discovery is repeated across object gating, sidebar coloring, tracking
  plots and analysis views;
- object and collection range predicates are validated and evaluated separately;
- property-key and finite-number validation differs among metadata, lineage, annotations and graphs;
- tracking and image metadata independently implement revision conflicts, mutation and persistence.

This is enough evidence for shared contracts and ports. It is not evidence for replacing all
domain models or persistence with a universal property repository.

## 2. Governing decisions

1. **Concrete wire types, traits behind them.** Persisted and browser-visible contracts use
   exhaustive enums and structs. Trait objects are never the serialized representation.
2. **Layered adoption.** A domain may implement schema discovery, read/query, mutation and remap
   capabilities independently. Read-only measured tables must not acquire write authority.
3. **Properties supplement scientific state.** Division outcomes, daughter calls, graph topology,
   radii, coordinates, geometry and tracking relationships remain typed domain fields/commands.
4. **Separate measurements from assertions.** Reproducible bulk measurements are normally
   immutable columnar data. User/model classifications are sparse, revisioned assignments with
   provenance. They may share values, schemas, predicates and UI components.
5. **Hybrid persistence.** Small authored documents may store inline property bags. High-cardinality
   entities use columnar values plus revisioned delta overlays. No per-object JSON-map hot path.
6. **Dataset-local values.** The catalog indexes property schema, location and revision, not all
   values. Rendering receives resolved style/selection results, never arbitrary property bags.
7. **Stable identity is mandatory.** Merge, split, retracking and graph edits explicitly remap,
   preserve or invalidate attached properties; silent attachment by row position is forbidden.

## 3. Canonical concrete contract

Add `newvolim-protocol::properties` with:

- `PropertyKey`: validated, namespaced key. Canonical keys use a stable namespace such as
  `user:phenotype` or `rozt:trace-method`; legacy readers may accept old persisted keys.
- `PropertyValue`: `Boolean`, `Integer`, finite `Number`, `Text`, and `Category`.
- `PropertyValueKind` and `PropertyDefinition`: display name, description, unit, category
  dictionary, gateable/indexed/colorable flags and allowed subject kinds.
- `PropertyProvenance`: user/import/model/job source, actor or producer, source revision,
  timestamp, optional confidence and optional method/configuration reference.
- `PropertyAssignment`: key, value and optional provenance override. A batch/document may provide a
  default provenance so columnar data does not repeat it per row.
- `PropertyPredicate`: existence, equality/inequality, category membership and numeric range.
- `PropertyPatch`: typed set/remove operations, applied under a domain-owned expected revision.
- `PropertySubjectKind` and exhaustive `PropertySubject` variants for annotation, detection,
  track, lineage, division, tracking link, trace graph, graph node and graph edge.
- `PropertyScope`: dataset/source authority and source/document revision surrounding a subject or
  batch. High-cardinality rows store local stable IDs rather than repeating this scope.

`CollectionColumn`, object table columns and physical Parquet/NGFF schemas remain storage DTOs.
They derive a logical `PropertyDefinition`; they do not become the same type.

## 4. Narrow reusable traits

Traits are application/storage ports, not serde contracts and not one inheritance hierarchy:

```rust
trait PropertySubjectAdapter {
    fn property_subject(&self) -> PropertySubject;
}

trait PropertySchemaSource {
    type Error;
    fn definitions(
        &self,
        scope: &PropertyScope,
        kind: PropertySubjectKind,
    ) -> Result<Vec<PropertyDefinition>, Self::Error>;
}

trait PropertySubjectResolver {
    type Error;
    fn validate_subject(
        &self,
        scope: &PropertyScope,
        subject: &PropertySubject,
    ) -> Result<(), Self::Error>;
}

trait PropertyQuerySource {
    type Error;
    fn read(&self, request: PropertyReadRequest) -> Result<PropertyBatch, Self::Error>;
    fn query(&self, request: PropertyQueryRequest) -> Result<PropertySelection, Self::Error>;
}

trait PropertyMutationPort {
    type Revision;
    type Error;
    fn patch(
        &self,
        expected: Self::Revision,
        patch: PropertyPatch,
    ) -> Result<PropertyMutationReceipt<Self::Revision>, Self::Error>;
}
```

Additional optional domain capability:

- `PropertyRemapper` maps old subjects to retained/replaced/deleted subjects during merge, split,
  retracking or topology edits. It is invoked by the domain transaction, not as an afterthought.

Rules:

- do not add a `PropertyRepository` supertrait;
- do not require every domain to implement mutation or remapping;
- resolve a source once and evaluate columnar batches without dynamic dispatch per row;
- revisions remain associated types/domain tokens because tracking, annotations and metadata use
  different authorities;
- a small inline `PropertyBag` is a concrete validated helper, not another trait.

## 5. Domain adoption

### Tracking and lineage — first adapter

- Adapt `LineagePropertyValue` to the canonical value without changing its existing wire format;
  initially retain a compatibility alias/reader.
- Extend subjects from track/lineage to detection, division and tracking link.
- Share key/value validation, schema and revisioned patch mechanics.
- Keep daughter observations, `DaughterOutcome`, suggestion acceptance, lineage topology and
  derived event outcome as dedicated scientific commands.
- Extract a reusable typed versioned-document/CAS helper only after tracking demonstrates the
  common atomic-write behavior; domain repositories remain separate.

### Image metadata

- Adapt current metadata values/documents to common value/schema/provenance projections first.
- Preserve existing persistence and bulk patch API during the first migration.
- Move kind access, formatting, schema extraction and Blockflow conversion into one adapter rather
  than repeating exhaustive matches across catalog, collection, jobs and UI.
- Replace string-parsed conflicts with typed repository errors when the adapter is stable.

### Authored annotations

- Expose existing numeric measurements and string metadata through one property adapter.
- New native writes use typed values; backward readers preserve both legacy maps.
- Keep geometry and annotation semantic role outside the property bag.
- Preserve unknown QuPath fields for lossless interchange, under a foreign/reserved namespace
  where surfaced; do not reinterpret them automatically as native ROZT schema.

### Trace graphs and vessel-derived graphs

- First split editable scalar properties from typed `TraceProvenance` and algorithm state.
  Structured requests, required point matches and trace configuration must not remain encoded as
  editable strings.
- Add typed graph-, node- and edge-level scalar properties with reserved system namespaces.
- Retain dual readers for existing string attributes and migrate lazily.
- Vessel is one semantic producer/consumer of the generic graph property adapter.

### Object, measurement and collection tables

- Reuse existing stable-ID measured-feature bindings as the columnar reference design.
- Expose logical property/column descriptors from physical table metadata.
- Compile common scalar predicates once against a `PropertyBatch` and evaluate vectorized columns.
- Keep polygon gates, temporal frame selection, track aggregates and other domain expressions above
  the scalar property predicate layer.

## 6. UI reuse

Add DOM-independent property models and pure operations for parsing, formatting, comparison,
validation and draft editing. Presentation consumes these models; catalog/application code must not
import formatting from Leptos view modules.

Use narrow UI ports rather than `Session` or asynchronous trait objects:

```rust
trait PropertyEditorPort {
    type Subject: Clone + Eq;
    fn snapshot(&self, subject: &Self::Subject) -> PropertySnapshot;
    fn dispatch(&self, patch: RevisionedPropertyPatch);
}

trait PropertyColumnSource {
    fn columns(&self) -> Vec<PropertyColumnDescriptor>;
}
```

Domain adapters own request admission and translate generic edit intent into typed domain
commands. Reuse:

- a headless `PropertyDraft`;
- typed value inputs and validation messages;
- property chips/table rows;
- schema-aware property editor;
- column picker descriptors used by gating, coloring, sizing and plots.

Convert the duplicated track and lineage editors first. Image metadata follows through an adapter.
Do not expose generic annotation/graph editing until revisioned mutation APIs and reserved namespaces
exist, otherwise users could corrupt operational attributes.

## 7. Persistence and scale

- Inline, revisioned property bags: small annotation and graph documents.
- Columnar NGFF/Parquet: high-cardinality detections, tracks, links and object measurements, keyed by
  stable typed IDs with schema stored once and categories dictionary-encoded.
- User edits over columnar sources: immutable/revisioned delta overlays with later compaction.
- A delta records subject ID, property key, set/remove value, provenance and revision authority.
- Discovery indexes store schema/location/revision only; values stay with the dataset or declared
  result root.
- Query adapters project only requested columns and never materialize one map per entity.
- Renderers receive resolved color, visibility, selection and labels—not property assignments.

## 8. Implementation sequence

- [x] Inventory persisted keys/schemas and commit legacy wire fixtures for lineage, metadata,
      annotations and graphs.
- [x] Add canonical key, finite value, definition, provenance, subject/scope, patch and predicate
      types with validation and serde tests.
- [x] Add compatibility projections for existing representations; remove duplicated formatting and
      conversion code without changing storage.
- [x] Add the narrow schema, resolver, query and mutation traits plus typed errors. Document which
      domains implement each capability.
- [x] Adapt tracking/lineage first, preserving its wire/storage contract; add division/link subjects
      and focused remap/invalidation rules.
- [x] Add shared pure UI drafts, inputs, chips and column descriptors; replace duplicated track and
      lineage property editors.
- [x] Unify scalar predicate compilation/evaluation for object and collection columns; migrate
      gating/color/plot pickers to shared descriptors. Object, collection and tracking-style row
      evaluation now share null/non-finite/range semantics; identity, locator and embedding
      columns are excluded by descriptor policy rather than picker-local name rules.
- [x] Adapt image metadata while preserving its current document persistence and bulk operations.
- [x] Add annotation adapter and typed revisioned mutation operations with QuPath round-trip tests.
- [x] Split trace algorithm provenance from editable graph properties, add graph/node/edge adapters
      and legacy string-attribute readers.
- [x] Add columnar delta overlays only for domains whose scale requires them; benchmark query/edit
      behavior before generalizing. The 100k/500k release evidence does not justify a generic delta
      store: arbitrary high-cardinality property mutation is not exposed, while review state
      already has its purpose-built sparse overlay.
- [x] Lazily migrate legacy data and retire old fields only after backward readers, explicit
      migration tooling and compatibility fixtures exist. This batch retires no legacy field;
      committed fixtures and backward readers remain the gate for any future retirement.

## 9. Acceptance criteria

- A single property editor can edit a track, lineage or image-metadata property through distinct
  adapters without receiving unrelated domain authority.
- A division and tracking link can carry additional properties, while daughter outcomes and
  topology remain typed and internally consistent.
- Graph/node/edge properties are typed; trace algorithm configuration is no longer an editable
  string convention; old graphs still load.
- Annotation numeric/string legacy fields and unknown QuPath data round-trip correctly.
- The same logical scalar predicate gives identical results for object, collection and tracking
  column adapters, with null distinct from zero.
- High-cardinality queries are columnar/vectorized and do not allocate per-object maps or send
  property bags to rendering paths.
- Edits reject stale revisions and invalid subjects; merge/split/retracking/topology edits produce
  an explicit remap or invalidation receipt.
- New property kinds or domains require an adapter/registry entry, not new formatting, gating and
  editor implementations in several unrelated modules.

## 10. Non-goals

- Replacing domain objects with generic property objects.
- Representing wire values, subjects or schemas through trait objects.
- One universal read/write repository or storage format.
- Turning division outcomes, topology, geometry, radii, coordinates or model trace state into
  arbitrary key/value data.
- Making physical table columns identical to logical property definitions.
- Bulk-rewriting all existing datasets during the first implementation.
