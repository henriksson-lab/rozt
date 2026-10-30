# Measured features on lineage bars

ROZT can attach optional numeric features to an existing detections table. The same
joined columns work in lineage bands, time-series plots, population bands, and
numeric gates. Producing a feature is separate from selecting it for display.
Unrequested features have no column or picker entry. A published feature can have
missing observations; those are null, never zero.

## Sidecar contract (version 1)

Publish `tables/<run>/table.csv` (or `table.parquet`) and `.zattrs`:

```json
{
  "type": "feature_table",
  "region": {"path": "../../labels/cells"},
  "rozt_features": {
    "version": 1,
    "objects": "cells",
    "identityColumn": "detection_id",
    "masks": "labels/cells/0",
    "masksSha256": "SHA256 of the mask array tree",
    "columns": {
      "green_sum": {
        "label": "Green sum",
        "unit": "raw camera count",
        "source": "image group and channel index",
        "statistic": "sum",
        "producer": "pipeline name/version"
      }
    }
  }
}
```

The identity column in the file is `detection_id` (other existing label-ID aliases
are accepted). IDs must be exact unsigned integers, unique over the target object
population, not track IDs or row numbers. The file may contain a subset of target
IDs; other observations join as null. Unknown or duplicate IDs are errors. Every
value column needs a descriptor, including columns whose values are all missing.
Only numeric scalar values are currently supported. Blank/nonfinite values become
null. Each feature reference is `<run>::<column>`, preventing collisions between
runs or sources. The target detections must explicitly declare their mask region.

The mask digest is SHA256 over sorted relative UTF-8 file paths and file contents
under the specified array directory. Prefix each path and each content with its
byte length as a little-endian u64. Include array metadata and all stored chunks;
do not follow symlinks. Both the producer and server use this algorithm. Discovery
validates the digest and materializes an ID join once per cached dataset. Relinking
tracks leaves the source features reusable if detection IDs and masks are unchanged.
Changed masks invalidate the attachment. Publish tables atomically and invalidate
the dataset cache/restart the server after adding a run. Later edits require the
same invalidation as other cached feature tables.

A Blockflow measurement plan or a richer workflow may publish this contract.
Measurements on a different object set require an explicit cell mapping or
aggregation before publishing; coincident integer IDs do not establish ownership.
A `provenance.json` alongside the table can retain full input hashes and settings.

## API and display

`ObjectColumn.feature` contains the descriptor for attached columns. Its range is
computed over all finite values in the target population. Existing detection-table
columns remain available. The UI excludes identity/coordinate columns from tree
choices, while allowing other numeric features such as area or texture.

`POST /v1/datasets/{dataset}/tracking/{objects}/series-batch` accepts
`{"tracks":[1,2],"columns":["run::green_sum","area_pixels"]}` and returns
`[{"column":"run::green_sum","lines":[...TrackSeries...]}]`. Limits: 2,000 tracks
and eight columns. Existing single-column GET `/series` remains compatible.

Open Tracking → Lineage and select a lineage row. Feature bands default to the
first two attached sum measurements. Open **Features** to select any available
numeric feature, with up to eight simultaneous bands. Legends give their order,
units and population-wide ranges. Scales remain shared across lineages; colours
are display-only. Measured zero is a dark bin, missing values/frames are hatched.
Hover gives the raw value, frame and detection ID; clicking a bin follows the
existing track/time selection into XY and 3D. No values cross divisions or gaps.
The tree and picker scroll internally within the existing pane layout.

**Display → Traces** replaces colour bins with overlaid line traces inside each
track bar. Each selected feature keeps a distinct line colour and its own shared
population-wide range (legend minimum at the bottom, maximum at the top). This
allows features with different units to share a bar without changing raw values.
Points show the original values on hover and follow cell/time selection on click.
Traces break at null values and absent frames and never connect across different
tracks or divisions. Isolated observations remain visible as points. Switching
between Traces and Color bands reuses the loaded series without new image reads
or measurement requests.

## Incucyte pilot producer

`imaging_karthi/measure_cell_features.py` measures existing native masks using
explicit source group and channel bindings. It verifies matching time/spatial
lattices, reads raw level-zero pixels, preserves uint64 detection identities, and
publishes requested sum/mean plus pixel and finite-pixel counts. It does not run
segmentation or alter tracks. Phase intensity is not implicitly requested.

The initial run `cell-fluorescence-v1` covers all 27 frames of B2-site1, B6-site5,
C2-site5 and C6-site9 (70,392 cell observations), with Green and Red sums and means.
Outputs reside under the existing Teresa pilot datasets, not `/tmp`.
The tracking tables' older `measure_*` columns remain Phase measurements.
