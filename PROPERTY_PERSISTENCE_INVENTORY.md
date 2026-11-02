# Persisted property compatibility inventory

This inventory is the boundary map for the canonical property system. The compatibility adapters
project each retained storage contract into `PropertyValue`/`PropertyBag`; they do not silently
rewrite old documents. Named fixtures under `fixtures/property_compat/` pin those contracts.

| Domain | Persisted/wire representation | Keys and values | Canonical projection | Compatibility evidence |
|---|---|---|---|---|
| Tracking and lineage | Lineage annotation snapshot JSON (`revision`, `tracks`, `divisions`, `lineages`, plus optional `divisionProperties` and `trackingLinkProperties`) | Legacy keys are arbitrary non-empty strings up to 128 bytes. Values are tagged boolean, category, finite-compatible number, or text. Daughter outcomes and topology stay dedicated typed fields. | `LegacyLineagePropertyKey` gives a stable namespaced identity without changing stored spelling; `LineagePropertyValue` converts to/from `PropertyValue`. Subjects cover track, lineage, division, and tracking link. | `lineage-v0.json`; `tracking::contracts::legacy_snapshot_reader_and_writer_keep_the_v0_shape`; lineage key/value conversion tests. |
| Image metadata | NGFF image metadata document schema 1 (`schemaVersion`, `properties`, optional provenance) | Unqualified stored key; property variants `categorical`, `string`, `boolean`, `integer`, `float`, with optional display name/unit/description. | `image:<stored-key>` (already-namespaced keys stay unchanged); every variant converts through `PropertyValue`. Text display, matching, and categorical projection delegate to canonical scalar behavior. | `image-metadata-v1.json`; `sources::metadata::legacy_wire_is_unchanged_and_projects_to_canonical_properties`. |
| Authored annotations | Native annotation document fields `measurements: map<string,f64>`, `metadata: map<string,string>`, and optional typed `properties: PropertyBag` | Measurement/metadata names may contain spaces and Unicode. Native keys are strict namespaced keys. | Reversible encoded `measurement:k<hex>` / `metadata:k<hex>` keys plus native bag assignments. Legacy maps reject provenance and retain their original fields on write. | `authoring::properties::legacy_maps_project_losslessly_and_typed_patches_are_transactional`. |
| QuPath interchange | GeoJSON FeatureCollection/Feature/geometry/properties, including measurements, metadata, classification, and `roztProperties` | QuPath-defined members are typed where understood; every unknown collection, feature, geometry, nucleus, classification, and property member is opaque JSON. | Known scalars enter the authored-annotation adapter; native typed values use `PropertyBag`. Unknown fields stay under the QuPath foreign envelope and are merged back on export. | `qupath-foreign.geojson`; `unknown_qupath_members_and_native_typed_properties_round_trip_losslessly` verifies unknown-field and native-property round trips. |
| Graphs, vessels, and other networks | `TraceGraphData` JSON with graph/node/edge `attributes: map<string,string>` and optional native `properties`/algorithm `provenance` | Legacy attribute names are arbitrary strings; values are strings. Operational `traceRequest`, `traceResult`, and related producer fields are not editable properties. | Reversible `legacy-graph:`, `legacy-node:`, and `legacy-edge:` encoded keys for non-operational attributes; native bags stay typed. Operational strings project read-only to `TraceAlgorithmRecord`. | `trace-graph-legacy.json`; `graph_annotation::properties::legacy_attributes_roundtrip_but_operational_state_is_not_editable_property_data`. |
| Object and measurement collections | Collection manifest schema 1/2 plus columnar observation tables. Manifest stores `CollectionColumn` type/role/scope/categories and source-level image metadata; row values remain columnar. | Column names identify measured/classification/population/feature values. Supported scalar kinds map to boolean, signed/unsigned integer, float, string, and categorical columns. `label_id`/identity and locator columns are operational, not user properties. | `PropertyValueKind -> CollectionColumnType`; image-level values reuse `ImageMetadataProperty`. High-cardinality row values deliberately do not become one `PropertyBag` per object. | `object-collection-v1.json`; `objects::collection::legacy_collection_column_and_image_property_fixture_is_stable`. |

## Intentionally retained legacy fields

- Tracking keeps unqualified key spelling and the four-value `LineagePropertyValue` wire enum.
  Integers remain unsupported by that old wire contract.
- Image metadata keeps schema version 1 and its five historical type tokens.
- Annotations keep `measurements` and `metadata` beside native `properties`; QuPath foreign JSON is
  retained because discarding vendor fields would make export destructive.
- Trace graphs keep graph/node/edge string `attributes`. Operational trace JSON remains readable as
  provenance but cannot be mutated through the property API.
- Collection manifests keep legacy `datasetId` locators and v1 column descriptors. Newly admitted
  data can add canonical authority, but old manifests require catalog resolution rather than an
  implicit rewrite.
- Object values stay in their source columns. Converting every observation to an inline property
  bag would alter the storage format and destroy the intended scale characteristics.

These fields should be retired only by explicit migration tooling with backward readers; accepting
a document through a compatibility adapter is not itself a migration.

## Key-space and reserved-field registry

| Key space or field | Owner | Write rule |
|---|---|---|
| `user:*` and other validated native namespaces | `PropertyBag` in the owning document | Typed values and optional provenance; must not collide with a compatibility namespace. |
| `image:<legacy-key>` | Image metadata adapter | Projection only. Persist the original metadata key, without adding `image:`. Already-namespaced legacy keys remain unchanged. |
| `measurement:k<utf8-hex>` / `metadata:k<utf8-hex>` | Authored annotation adapter | Projection only. Write back to the corresponding legacy scalar map; native bags may not claim either namespace. |
| `legacy-graph:k<utf8-hex>`, `legacy-node:k<utf8-hex>`, `legacy-edge:k<utf8-hex>` | Trace-graph adapter | Projection only. Write text back to the subject's `attributes`; native bags may not claim any `legacy-*` namespace. |
| `backgroundThreshold`, `changedEdgeIds`, `darkLumen`, `method`, `requiredPointMatches`, `roiOriginXYZ`, `roiShapeXYZ`, `sourceChannel`, `sourceTimepoint`, `traceMethod`, `traceRequest`, `traceSearchTruncated` | Legacy graph algorithm provenance | Read-only operational attributes. Never expose as editable properties. |
| Collection column names | Object/measurement source schema | Keep as column identifiers. Identity, locator, embedding-coordinate, and image-metadata roles are interpreted through their typed column descriptors. |
