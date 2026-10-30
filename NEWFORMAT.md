# Native object table format

The native object format should be a typed, spatially indexed Zarr table inside the existing
OME-Zarr dataset. ROZT should consume this shared format rather than define it. The current `.rozt-object-cache` sidecar is useful as a cache prototype, but it should
not become the long-term interchange format.

The reusable `ngff-object-table` crate in the Blockflow workspace owns the native schema and
chunked Zarr read/write API. It depends on neither Blockflow nor newvolim. Producer planning, viewer
rendering, and the optional `.rozt-object-cache` remain outside the format crate.

## Proposed layout

```text
tables/
  cellpose-dapi/
    zarr.json
    columns/
      label_id/          uint64
      centroid_x/        float32
      centroid_y/        float32
      area_pixels/       uint32
      area_um2/          float32
      dapi_mean/         float32
      dapi_min/          uint8
      dapi_max/          uint8
    spatial_index/
      tile_offsets/      uint64
      tile_counts/       uint32
      overview_counts/   multiscale occupancy arrays
```

Each column is a compressed, chunked Zarr array. Rows in every column have the same order.

## Spatial organization

Objects should be sorted by a 2D Morton code derived from their centroid. This places nearby
objects next to each other on disk.

Use a fixed spatial tile size, initially around **1024×1024 level-zero pixels**:

- `tile_offsets[i]` gives the first row for tile `i`.
- `tile_counts[i]` gives its object count.
- All objects belonging to a tile occupy one contiguous row range.
- A viewport query first sums tile counts.
- If the count exceeds 5,000, the server returns the dense-view result without reading object
  columns.
- When zoomed in, the server reads only row ranges for intersecting tiles.

The occupancy pyramid can later display density or clusters at wide zoom levels without loading
individual cells.

## Metadata

The group metadata should declare column roles explicitly:

```json
{
  "object_table": {
    "version": 1,
    "row_count": 490379,
    "coordinate_space": "../../",
    "coordinates": {
      "x": "columns/centroid_x",
      "y": "columns/centroid_y",
      "unit": "pixel"
    },
    "identity": "columns/label_id",
    "spatial_index": {
      "kind": "morton-grid",
      "tile_size": [1024, 1024],
      "offsets": "spatial_index/tile_offsets",
      "counts": "spatial_index/tile_counts"
    }
  }
}
```

Every column should also carry:

- Display name
- Data type
- Unit
- Optional valid range
- Semantic role, such as identity, coordinate, measurement, or intensity
- Optional missing-value bitmap
- Optional categorical dictionary

This avoids guessing column names such as `x`, `centroid_x`, or `pos_x`.

## Types for the current Cellpose table

| Column | Proposed type |
| --- | ---: |
| `label_id` | `uint64` |
| `centroid_x` | `float32` |
| `centroid_y` | `float32` |
| `area_pixels` | `uint32` |
| `area_um2` | `float32` |
| `dapi_mean` | `float32` |
| `dapi_min` | `uint8` |
| `dapi_max` | `uint8` |

The uncompressed typed representation should be around **18–22 MB**, compared with the current
42 MB CSV. Zstd with byte or bit shuffling should reduce it further. Morton sorting should also
improve coordinate compression.

`float64` should remain available when subpixel precision requires it. For the current image
dimensions, `float32` provides roughly hundredth-pixel precision near the far edge.

## Stable identity

The viewer should use `label_id` as the stable object identity. Physical row numbers may change
whenever the table is spatially sorted or rebuilt.

Object selection and inspection should therefore use a route such as:

```text
/objects/cellpose-dapi/labels/4127158923
```

rather than exposing the internal sorted row number.

## Import workflow

Add a conversion command:

```bash
rozt import-objects \
  --dataset 2079_merged_registered.zarr \
  --name cellpose-dapi \
  --input cellpose.csv \
  --x centroid_x \
  --y centroid_y \
  --id label_id
```

The importer should:

1. Infer types and allow explicit overrides.
2. Validate coordinates and unique IDs.
3. Sort by spatial tile and Morton code.
4. Write to a temporary group.
5. Verify row counts, ranges, IDs, and sampled records.
6. Atomically install the completed table.
7. Optionally remove the CSV only after verification.

ROZT should prefer this native table while retaining CSV and Parquet import compatibility.

## Why Zarr instead of Parquet

Parquet is compact and typed, but spatial viewport access depends on carefully constructed row
groups and custom bounding metadata. Zarr already fits the surrounding dataset, supports direct
chunk access, and makes the spatial index and occupancy pyramid ordinary arrays.

Parquet remains a useful export format for analysis tools. The spatially indexed Zarr group should
be the format ROZT renders directly.

## Browser transport is a separate format

The on-disk table and the server-to-browser response solve different problems.

The disk format is optimized for durable storage, interoperability, compression, and reading the
rows that intersect a viewport. Its chunks may contain thousands of rows and several columns that
the current display does not need.

The browser response is temporary and specific to one viewport. It should contain only the visible
objects and only the columns needed for drawing, filtering, and inspection. It also needs a cheap
decoder and a small number of allocations in JavaScript or WebAssembly.

Once ROZT can query the spatially indexed on-disk table efficiently, the object response can move
from JSON to a compact binary columnar packet containing, for example:

- Object IDs
- X and Y coordinates
- Selected measurement columns

The server would read the required Zarr chunks, filter exact viewport bounds, enforce the density
limit, and encode this response. The browser would never receive Zarr chunks or the full table.
Keeping these formats separate lets the disk representation evolve for storage and analysis while
the network representation evolves for interactive rendering.
