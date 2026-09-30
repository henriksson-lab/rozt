# ROZT

**Rusty OmeZarr Tiles** is a Rust viewer for OME-Zarr images, multidimensional
volumes, and their annotations.

![ROZT displaying the cells3d dataset](docs/rozt-cells3d.png)

The browser interface talks to `newvolim-server`; the existing crate names
remain internal implementation identifiers.

## Features

- Progressive tiled 2D navigation with multiscale pyramid selection and caching
- Linked XY, XZ, and YZ slices plus interactive 3D volume rendering
- Server rendering and client-side WebGPU rendering
- Named channels with OME colors, contrast ranges, and opacity controls
- Automatic coarsest-pyramid contrast estimation when display windows are absent
- Multiple image layers from configured OME-Zarr datasets
- Recursive dataset discovery with a collapsible on-disk directory tree and live rescanning
- Multiple open dataset tabs, reached from the ROZT home button
- UInt8/16/32, Float32/64, signed integer, UInt64, and boolean scalar images
- Timepoint navigation for OME-Zarr time series
- Calibrated scale bars from NGFF voxel spacing and spatial units
- Editable point, rectangle, ellipse, polygon, freehand, and line annotations
- Exact integer label overlays with hashed or NGFF colors, outlines, isolation, and ID inspection
- Spatially indexed object and measurement overlays with dense-view protection, column coloring,
  numeric filters, and row inspection
- First-class segmentation results with exact label/object identity pairing
- Durable inclusion and deletion review for object tables and labels-only masks, with direct
  context-menu editing, undo, read-only dataset sidecars, and multi-client revision refresh
- Exact 1D histogram and 2D scatter gating with rectangle or polygon gates and click-to-centre
- All, included-only, and gated-only display modes shared by object markers and label masks
- Population exports with gate and review provenance, plus segmentation trash and restore
- Volume-review, volume-gate, 2D-review, 2D-gate, and 2D-profile pane layouts with draggable splits
- Atlas region names and per-region object counts
- Line profiles with distance in pixels and physical units
- Quaternion-based 3D camera controls linked to the 2D view center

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
  --dataset-dir /path/to/data
```

Use `--dataset example=/path/to/data/example.ome.zarr` to add a stable alias or register one
dataset explicitly. Both options may be repeated and combined. Discovery recognizes groups that
declare NGFF multiscales, including converter stores whose image group is below `example.ome.zarr/0`.

Open <http://127.0.0.1:9876/> and select the dataset.
