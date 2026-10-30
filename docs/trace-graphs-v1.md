# Trace graph annotations

ROZT stores a vessel or neuron network as one typed **graph annotation**, preserving topology rather than saving unrelated lines. It uses ordinary annotation layers, so visibility, colour, saving, image ownership and shared views use the existing controls.

A graph has a stable `graphId`, nodes with stable string IDs and XYZ positions, and edges with stable IDs and source/target node references. An edge may carry a full 3D polyline, including its endpoint nodes; otherwise it is straight. Forks, cycles, parallel edges, disconnected pieces and isolated nodes are allowed. A directed flag and arbitrary node types/attributes retain producer semantics. Directed edges are currently drawn without arrowheads.

Node radii and per-path-vertex edge radius profiles are optional. Known radii must be positive and finite and have an explicit `radiusUnit`. Unknown radius is absent, not zero. Radii are retained metadata; the current renderer draws centreline strokes, not variable-caliber tube surfaces. The screen-space stroke width is a display setting, not a biological diameter.

## Coordinates and validation

Positions use **source level-zero XYZ voxel centres**: integer zero is the centre of voxel zero. `coordinateSystem` records the dataset ID, exact source revision, XYZ axes, units and `space: "levelZeroVoxelCenter"`. Physical inputs must first be converted through their image's calibration. Import does not infer axis orientation, handedness, registration or an anatomical identity.

Duplicate IDs, missing endpoint nodes, nonfinite coordinates, mismatched polyline endpoints, invalid radius profiles and oversized graphs are rejected. Source dataset/revision mismatches are rejected on import/edit and checked when binding a graph to an image. Node and edge IDs are local to their graph; they are not cross-image correspondence IDs.

The current per-object limits are 100,000 nodes, 200,000 edges and 2,000,000 path samples, under the annotation payload limit. These are validation limits, not a whole-brain throughput guarantee. Large networks will need chunking/indexing rather than an unbounded single browser object.

## Display

- XY, XZ and YZ show the actual intersections with the selected slice slab, not a projection of the complete network onto every plane.
- 3D uses the full physical polylines and optional node glyphs. Strokes have a minimum screen width so micrometre-calibrated data does not turn continuous traces into subpixel dots.
- Graphs follow their source image instance's placement. Source coordinates and radii are unchanged by this display mapping.
- Graphs default to embedded 3D centreline ribbons: their true depth is integrated into the volume ray march, so tissue in front attenuates the graph. The display width is screen-based, not biological caliber. Enable **Show through volume** in the graph inspector for an unoccluded inspection overlay instead. Legacy graphs without `showThroughVolume` use embedded rendering. Stored positions/radii and 2D slice intersections are unchanged.
- Select the graph in **Annotations** to inspect node/edge counts or toggle **Show graph nodes**. Colour, visibility and opacity use normal annotation controls.
- Whole-network import/replace, selection, styling and save are supported. This is not an interactive node/edge tracing editor.

Graph annotations cannot be marked as dense pixel regions or supervision strokes. ROI-box export rejects graphs because it cannot preserve their 3D topology. Export GeoJSON to retain the network.

## Native import adapter

Build the small converter:

```sh
cargo build --release -p newvolim-protocol --bin rozt-trace-convert
```

Its positional interface is:

```text
rozt-trace-convert FORMAT INPUT FRAME_JSON DATASET SOURCE_REVISION GRAPH_ID NEW_OUTPUT_GEOJSON
```

Formats are `native-mm` (nodes `position_mm`, edges `source`, `target`, optional `polyline_mm` and `radii_mm`), `swc-voxel`, `swc-um`, and `swc-mm`. SWC keeps original node IDs, types, parent connectivity, forests and known node radii. The unit choice is explicit; SWC axes must already match the image axes. It is not an automatic SWC-to-image registration.

`FRAME_JSON` contains source `shape_xyz`, `spacing_mm` and `origin_mm`; values refer to voxel centres. For a native JSON graph with an embedded frame, it must match this calibration. Obtain dataset identity/revision from `GET /v1/datasets/{dataset}/image`. The converter refuses to overwrite its output.

Create a new ordinary annotation layer, then import the resulting GeoJSON through **Annotate → Annotations → Import GeoJSON**, or use:

```text
POST /v1/datasets/{dataset}/annotations
{"name":"traces","kind":"annotation"}

PUT /v1/datasets/{dataset}/annotations/{layer}/geojson
<the generated FeatureCollection>

POST /v1/datasets/{dataset}/annotations/{layer}/save
```

The JSON annotation API represents the extension as `semantic: {"kind":"graph","data": ...}`; GeoJSON stores it in `properties.roztSemantic`. The 2D compatibility geometry is not the spatial authority. Graph semantics survive GeoJSON save/reload exactly.

## Review overlays

An overlay group can reference an existing image using its `overlay.version: 1` and `overlay.source` attributes. Annotation APIs save under the overlay root; image calibration/revision comes from the referenced image. This separates review changes from an immutable source and avoids copying its intensity volume. The Ahlgren examples also copy small mask label groups for independent mask/graph toggles.

The historical `clearmap-ng` graph code has moved to Blockflow's `examples/vessel-graph`. Its exporters and neuron tracers can target this same schema or an explicit-calibration adapter; the annotation model assumes neither vasculature nor a tree.
