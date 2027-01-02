<p align="center"><img src="docs/rozt-logo.svg" alt="ROZT logo" width="144"></p>

# ROZT

**Rusty OmeZarr Tiles** is a browser-based viewer and workbench for large OME-Zarr images, volumes and their
annotations. A Rust server reads the data and runs analyses; you use it from a web browser.

![ROZT displaying the cells3d dataset](docs/rozt-cells3d.png)

## Features

- **Fast viewing of large images.** OME-Zarr (including sharded Zarr v3), from small images up to terabyte volumes,
  loaded progressively through the resolution pyramid. Linked XY / XZ / YZ slices and 3D volume rendering, drawn on the
  server or in the browser (WebGPU).
- **Channels and time.** Named channels with colours and contrast (estimated automatically when missing), all common
  pixel types, time series, calibrated scale bars.
- **Dataset browser.** Finds datasets under the folders you configure and keeps the list up to date; several datasets
  open in tabs; searchable image metadata.
- **Annotations.** Points, shapes, lines and freehand drawing; 3D vessel and neuron tracing (SWC import); surface meshes.
- **Segmentation and labels.** Label overlays, mask editing with merge and undo, interactive SAM2 segmentation with
  propagation through the volume, Cellpose and StarDist jobs.
- **Object analysis.** Measurement tables, histogram and scatter gating, include / exclude review, PCA / UMAP across
  datasets, atlas region counts, exports with provenance.
- **Registration and assembly.** Several images placed in one physical frame, with rigid placements and B-spline
  deformations you can edit in the viewer, for stitching and fitting pieces together. Fittings published by a
  producer add arrangements to switch between and link sets anchored to the layers
  ([fittings](docs/design/FITTINGS_AND_LINK_SETS.md)).
- **Shared views and bookmarks.** A link reopens the exact view (layers, camera, slices, layout) for review and
  collaboration.
- **Jobs.** Run analyses on the server or on a Slurm cluster, with live progress, cancellation, and results published as
  new datasets. Upload images in the browser and have them converted to OME-Zarr.
  The Searches page follows long-running external search jobs (generic `search-status/1` documents): progress,
  an evidence graph, a question queue you answer in the page (answers become catalog decisions), and an event log.
- **Layouts.** Review, gating and profile pane layouts, line profiles, movie rendering.

## Quick start

Upgrading from a checkout with `newvolim-*` packages? Change Cargo dependency names and
crate directories to `rozt-*`, and Rust imports to `rozt_*`. For example, use
`rozt-search-status` in Cargo and `rozt_search_status` in Rust. Rebuild the UI under
`crates/rozt-ui/dist` and update launchers to use `rozt-server`. The pyramid tool is
now `rozt-pyramid`. The desktop app is still named ROZT. Existing viewer documents,
job identities and browser integration keys keep their previous formats.

Cargo fetches pinned revisions of [Blockflow](https://github.com/henriksson-lab/blockflow)
and [Palace](https://github.com/henriksson-lab/palace-dev) from GitHub.
This development revision overrides `blockflow-progress` with the sibling
`../blockflow` checkout for the new job telemetry API. Keep that checkout
beside ROZT until the pinned Blockflow revision includes this API.

Cargo fetches the pinned `img2omezarr` library for the server's `job-convert`
feature. The converter selects its own `bioformats-rs` revision. Neither
repository requires a local checkout.

The server enables `job-sam` by default. Omit it when selecting features with
`--no-default-features` to leave out SAM inference, training, interactive SAM
routes and the `rozt-sam-probe` binary. Saved annotation snapshots still use
their original channel settings without loading a model.

ROZT includes the Bead job adapter. The [Blockflow example executable](docs/server-configuration.md)
is only needed to run that analysis. Viewing OME-Zarr images and `iss_spots` works without it.

Build the server and the browser application with the Rust toolchain.

```bash
cargo build --release -p rozt-server
scripts/build-ui-release.sh
```

Start it, pointing it at a folder that contains OME-Zarr datasets:

```bash
target/release/rozt-server \
  --bind 127.0.0.1:9876 \
  --page-dir crates/rozt-ui/dist \
  --allow-root /path/to/data \
  --catalog-source my-data=/path/to/data
```

Open <http://127.0.0.1:9876/> and pick a dataset.

For a desktop app with the server built in (Linux, macOS, Windows), see [docs/desktop.md](docs/desktop.md).

## Common options

| option | what it does |
|---|---|
| `--catalog-source ID=DIR` | a folder to scan for datasets, shown as its own tab; repeat for several folders |
| `--dataset NAME=PATH` | register one dataset explicitly |
| `--state-dir DIR` | where review state, bookmarks and the dataset catalogue are kept (use a local disk, not NFS) |
| `--job-output-root ID=DIR` | a writable folder where jobs may publish new datasets |
| `--bind ADDR:PORT` | listening address; `127.0.0.1` keeps it private to this machine |

Everything else (job resources, Slurm, model jobs, caches, GPU) is described in
[docs/server-configuration.md](docs/server-configuration.md).

## More documentation

- [docs/server-configuration.md](docs/server-configuration.md): full server reference.
- [docs/design/](docs/design/): design notes and format specifications, for example
  [shared views](docs/design/BOOKMARKS_AND_SHARED_VIEWS_DESIGN.md),
  [B-spline layers](docs/design/BSPLINE_TRANSFORM_LAYERS.md),
  [jobs](docs/design/JOB_LAUNCH_AND_OUTPUT_DESIGN.md) and
  [extending ROZT](docs/design/CAPABILITY_EXTENSION_GUIDE.md).
- [docs/plans/](docs/plans/): plans and trackers. [docs/audits/](docs/audits/): audits, handovers and acceptance records.
  [docs/deployment/](docs/deployment/): deployment notes.
- [docs/workspace-roles.md](docs/workspace-roles.md): what each crate in the workspace is for.
