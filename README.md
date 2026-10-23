# ROZT

**Rusty OmeZarr Tiles** is a Rust viewer for OME-Zarr images, multidimensional
volumes, and their annotations.

![ROZT displaying the cells3d dataset](docs/rozt-cells3d.png)

The browser interface talks to `newvolim-server`; the existing crate names
remain internal implementation identifiers.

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
cd crates/newvolim-ui
trunk build --release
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
`PATCH /v1/datasets/{dataset}/physical-objects/{id}` accepts `label`, `color_srgb`, `visible`
and `wireframe`, plus `opacity` (0–1), `color_override_srgb` and `reset_color`; `DELETE` on that entity removes only it. `GET` on the collection exports it.
