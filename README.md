# ROZT

**Rusty OmeZarr Tiles** is a Rust viewer for OME-Zarr images, multidimensional
volumes, and their annotations.

![ROZT displaying the cells3d dataset](docs/rozt-cells3d.png)

The browser interface talks to `newvolim-server`; the existing crate names
remain internal implementation identifiers. Workspace package roles, including the intentionally
parked assistant contracts and the desktop/tool packages, are documented in
[`docs/workspace-roles.md`](docs/workspace-roles.md).

## Features

- Progressive tiled XY, XZ, and YZ navigation with per-plane multiscale selection and caching
- Linked, equally editable orthogonal slices plus interactive 3D volume rendering
- Server rendering and client-side WebGPU rendering
- Named channels with OME colors, contrast ranges, and opacity controls
- Automatic coarsest-pyramid contrast estimation when display windows are absent
- Multiple image layers from configured OME-Zarr datasets
- Recursive dataset discovery with a collapsible on-disk directory tree and live rescanning
- Multiple open dataset tabs, reached from the ROZT home button
- UInt8/16/32, Float32/64, signed integer, UInt64, and boolean scalar images
- Timepoint navigation for OME-Zarr time series
- Calibrated scale bars from NGFF voxel spacing and spatial units
- Editable point, rectangle, ellipse, polygon, freehand, and line annotations in every orthogonal
  plane, with read-only cross-sections in the other planes
- Topology-preserving vessel/neuron graph annotations with 3D paths, slice-clipped overlays, source-image placement, optional radii and native SWC import ([format](docs/trace-graphs-v1.md))
- Retained indexed GLB mesh annotations from local, HTTPS, or S3 dataset storage, with physical
  placement, depth-correct volume composition, shading, wireframe, picking, and persistent style
- Exact integer label overlays with hashed or NGFF colors, outlines, isolation, and ID inspection
- Mask editing through an editable fragment -> segment map (`ngff-label-map`):
  segment-level colors, outlines and inspection, two-click merge, undo, and revision-checked edits
- Spatially indexed object and measurement overlays with dense-view protection, column coloring,
  numeric filters, and row inspection
- First-class segmentation results with exact label/object identity pairing
- Typed fragment, detection, track, and lineage identities with stable colors, time aware maps,
  revisioned tracking edits, and exact cache generations ([extension specification](docs/identity-graph-v1.md))
- Durable inclusion and deletion review for object tables and labels-only masks, with direct
  context-menu editing, undo, read-only dataset sidecars, and multi-client revision refresh
- Exact 1D histogram and 2D scatter gating with rectangle or polygon gates and click-to-centre
- Typed image metadata with single and bulk editors, cached catalog search, selectable file-list
  columns, and categorical coloring of cross-dataset PCA/UMAP
- All, included-only, and gated-only display modes shared by object markers and label masks
- Population exports with gate and review provenance, plus segmentation trash and restore
- Volume-review, volume-gate, 2D-review, 2D-gate, and 2D-profile pane layouts with draggable splits
- Atlas region names and per-region object counts
- Line profiles with distance in pixels and physical units
- Quaternion-based 3D camera controls linked to the 2D view center
- Interactive SAM2 prompts with sparse changed-tile mask uploads, binary previews, progressive volume-wide z propagation review, and atomic 2D/3D label plus object-table publication
- Durable local or SLURM-ready batch jobs with live chunk grids, logs, cancellation cleanup, and retained history
- Resumable chunked browser uploads with queued native conversion to multiscale OME-Zarr
- Server-controlled separate output datasets with hidden staging, atomic publication, replacement rollback, and automatic discovery
- Optional fixed Cellpose and StarDist executable jobs with immutable executable/model provenance and measured Blockflow cache/I/O provenance

## Build

Build the server and browser application:

```bash
cargo build --release -p newvolim-server
scripts/build-ui-release.sh
```

## Run

Datasets can be discovered recursively below an allowed root:

```bash
target/release/newvolim-server \
  --bind 127.0.0.1:9876 \
  --page-dir crates/newvolim-ui/dist \
  --allow-root /path/to/data \
  --catalog-source lab-data=/path/to/data
```

Repeat `--catalog-source ID=DIR` to expose several local roots as separate tabs on the dataset
page. The older `--dataset-dir DIR` form remains available and derives a tab name from the
directory. Server connection controls are shown below the source tabs. S3 and remote catalog
servers are represented in the catalog API design but are not configured by this release.

Dataset discovery is persisted under `--state-dir`. **Rescan** reuses signed, unchanged source
subtrees and parsed image metadata while keeping the current browser usable; **Full audit** walks
the complete tree to reconcile deep changes made by external tools. See
[INCREMENTAL_CATALOG_DESIGN.md](INCREMENTAL_CATALOG_DESIGN.md) for the consistency model and API.

Use `--dataset example=/path/to/data/example.ome.zarr` to add a stable alias or register one
dataset explicitly. Both options may be repeated and combined. Discovery recognizes groups that
declare NGFF multiscales, including converter stores whose image group is below `example.ome.zarr/0`.

To let output-producing jobs create a separate discoverable dataset, configure one or more
existing writable directories. Browser requests select the root by ID and can never submit a
filesystem path:

```bash
target/release/newvolim-server \
  ... \
  --allow-root /path/to/data \
  --job-output-root derived=/path/to/data/derived
```

Local resource admission uses `--job-local-concurrency`,
`--job-local-total-memory`, and `--job-local-gpu-capacity`. Each admitted job acquires the CPU
slot, memory ceiling, and requested GPUs recorded in its immutable compute profile.
External jobs can be paused and resumed from the Jobs page. Local jobs suspend their complete
process group while retaining admitted resources. A SLURM configuration also supplies
`--slurm-scontrol` so ROZT can invoke scheduler suspend/resume without changing the browser job
contract.

Whole-image SAM results can be held for review before publication. The Jobs page opens the staged
label as a tiled overlay in the source viewer; **Publish** installs its label and object table
together, while **Reject** cancels the result and removes every artifact owned by that attempt.

Open <http://127.0.0.1:9876/> and select the dataset.

Enable configured model jobs by supplying fixed server-side artifacts. ROZT hashes them into every
manifest and only then exposes their forms in the Jobs page:

```bash
target/release/newvolim-server \
  ... \
  --cellpose-job-executable /path/to/cellpose-ome-zarr \
  --cellpose-model /path/to/cpsam.safetensors \
  --stardist-job-executable /path/to/stardist-ome-zarr \
  --stardist-model /path/to/stardist-model \
  --stardist-weights /path/to/stardist-model/weights_best.h5
```

Enable the bead/mucus/epithelium workflow with
`--bead-job-executable /absolute/path/to/blockflow/target/release/bead-layer-distance`.
Build it in the adjacent blockflow checkout using
`cargo build --release -p blockflow-bead-layer-distance`.
In **Jobs → New job → Bead to epithelium distance**, choose the input image and a
separate output dataset name, then select **Analyze beads**. The workflow uses
timepoint 0 with C-Blue beads in channel 0, AF488 epithelium in channel 1, and
AF594 mucus in channel 2. Fitted-surface distance is the default; stained
AF488 distance is experimental and opt-in. CPU/memory allocations, executable
provenance, live block progress, logs, pause/resume, cancellation and retry use
the existing durable job backend. The input stays unchanged; results include
`bjorn-*` labels/tables and `bjorn-report/` with CSVs and QC images. The completed
job also offers report downloads and an **Open output in ROZT** link.

The API definition is `analysis.bead-layer-distance@1`; for example:

```json
{
  "definitionId": "analysis.bead-layer-distance",
  "inputDataset": "<dataset registry ID>",
  "payload": {"distanceCapUm": 600, "stainedEpithelium": false},
  "output": {"kind": "separateDataset", "configuredRootId": "teresa",
    "relativeName": "bjorn/bead-analysis.ome.zarr", "conflictPolicy": "fail"}
}
```

`serve-teresa.sh` enables this job when the adjacent release binary exists;
`ROZT_BEAD_EXECUTABLE` can override that executable path. The server depends on
the workflow adapter in `../imaging_bjorn/crates/rozt-bead-job`.

Probe the same ROZT plane composition and Blockflow SAM adapter without starting the server:

```bash
cargo run --release -p newvolim-server --bin rozt-sam-probe -- \
  --zarr /path/to/image.ome.zarr \
  --checkpoint /path/to/sam2.1_hiera_tiny.safetensors \
  --output /tmp/sam-probe.png
```

The probe writes a diagnostic mask overlay and reports plane composition, model load, image
encoding, first prompt decode, repeated cached decode, and resident host memory.


### Physical surface entities

The **Surfaces** sidebar lists the current dataset's registered physical surfaces automatically.
Select a row to edit its name, opacity, color override, visibility or wireframe style, or delete that entity. Color overrides can be reset to the original surface color.
Changes persist in the server state directory independently of image layers and QuPath ROIs.
There is no surface file picker. Producers register a version-2 physical-object document with
`POST /v1/datasets/{dataset}/physical-objects`; the server validates the canonical source root,
matching XYZ units, mesh geometry and rendering budget, and assigns stable entity IDs.
`PATCH /v1/datasets/{dataset}/physical-objects/{id}` accepts `label`, `colorSrgb`, `visible`
and `wireframe`, plus `opacity` (0–1), `colorOverrideSrgb`, `resetColor`, `smoothShading`
and `twoSided`; `DELETE` on that entity removes only it. `GET` on the collection exports it.

Large polygon surfaces use `AnnotationGeometry::MeshAsset`. The annotation record is persisted in
ROZT's ordinary physical-object store; its immutable GLB remains a relative asset in the dataset's
local, HTTPS, or S3 backend. A required SHA-256 pins the exact geometry revision. ROZT accepts one
indexed triangle primitive in a binary glTF 2.0 file and retains its indexed GPU and CPU-picking
structures rather than expanding it into one annotation per triangle. See
[`POLYGON_MESH_ANNOTATIONS.md`](POLYGON_MESH_ANNOTATIONS.md) for the complete contract.

## Images with different pixel types

Same-field image groups appear as ordinary channels in one **Channels** card. Opening an
Incucyte fluorescence image automatically makes its matching site's **Phase** and **Cell-by-Cell
Seed** available beside Green and Red, initially unchecked. All use the same checkbox, contrast,
color and opacity controls. Sources retain their native pixel types, arrays and pyramids.
Other sites remain separate images under **Other images…**.

Association requires a shared field identity and matching non-channel shapes, units and physical
transforms. ROZT recognizes the Incucyte reader's exact `Vessel … … Site …` names. Other writers
can set the same `attributes.rozt.channelGroup` string on sibling image groups; this is a ROZT
convention, not OME-Zarr metadata. Equal image sizes alone never establish channel membership.
Images explicitly placed differently or hidden independently remain separate in the GUI.

`GET /v1/datasets/{dataset}/image-group` returns registered siblings with `sameField` and
`defaultEnabled` flags. The existing image-layer and channel APIs retain each source's own ID;
the unified channel list does not renumber or rewrite the stored channels.

## Development

ROZT's static plugin model, ownership boundaries, unavailable-capability behavior, and release
verification workflow are documented in [CAPABILITY_EXTENSION_GUIDE.md](CAPABILITY_EXTENSION_GUIDE.md).
The architecture migration and its auditable completion ledger live in
[MODULAR_CAPABILITY_ARCHITECTURE.md](MODULAR_CAPABILITY_ARCHITECTURE.md) and
[MODULAR_REFACTOR_TRACKER.md](MODULAR_REFACTOR_TRACKER.md).
