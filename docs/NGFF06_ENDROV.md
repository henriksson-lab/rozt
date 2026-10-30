# Endrov recordings in OME-Zarr 0.6

ROZT, img2omezarr, and Blockflow share this contract for Endrov OST recordings.
It preserves acquired samples rather than resampling unlike channel grids onto
one array.

## Scene and images

- The recording root is an OME-Zarr 0.6 `scene`.
- Every acquired camera channel is an explicitly related scene input image.
  Derived Endrov products remain discoverable images but are not scene members.
- A channel remains a native `(t,c,z,y,x)` pyramid. Channels may have different
  shapes, voxel sizes, Z sampling, and acquisition times.
- The dataset-level `sequence` maps array coordinates into a named native
  coordinate system. A multiscale `byDimension` then replaces native time with
  an exact coordinate array and leaves the other dimensions unchanged.

The exact-time coordinate array is `coordinateTransformations/time/0`, with
shape `[T,1]`, dimensions `[t,coordinate]`, and float64 values in the declared
time unit. This is the normative coordinate-field ordering: the vector
component axis follows the one input axis. The current official generic image
JSON schema requires either two array axes or two spatial axes, so it cannot
validate a purely temporal one-input coordinate field as a standalone image.
The recording scene and channel images do validate. Our semantic tests enforce
the coordinate-field clauses directly; fake spatial axes are not added merely
to satisfy that schema limitation.

## Spatial coordinates

Endrov metadata displacement has positive world-space sign. Endrov integer XY
coordinates address pixel corners, while NGFF integer coordinates address
pixel centres. For level zero:

```text
x/y translation = Endrov displacement + 0.5 * level-0 spacing
z translation   = Endrov displacement
```

For average-downsampled levels, the spatial translation also advances by half
the enlargement of the sample footprint. This follows Endrov source
(`EvChannel.loadMetadata`, `EvStack.setDisplacement`, and its Java2D raster
transform), not an inferred visual alignment. Lineage positions and radii stay
in physical coordinates and retain native Endrov frame ids as provenance.

## Time selection

The scene cursor is physical time. Every image and label layer independently
maps it through its own exact timeline. ROZT supports:

- `nearest` (default), with the earlier sample winning an exact tie and the
  nearest endpoint winning outside the timeline;
- `hold-previous`, hiding before the first acquisition;
- `exact-or-hide`.

Cache identity includes the resolved native time index, not only scene time.
Movies, snapshots, and annotations must use the same mapping.

## Labels and lineage

Raster labels project the source image's corrected transform with only the
channel axis removed. They carry their own `[T,1]` exact-time coordinate field
and 0.6 `image-label` metadata. Blockflow's Endrov importer keeps spatial
coordinates, radii, names, tracks, parent/child divisions, elapsed seconds,
native frame ids, and source provenance in its tables.

## Metadata-only migration

`img2omezarr migrate-ost06 --dry-run RECORDING` validates an existing 0.5 OST
store and hashes all acquired chunk assets without writing. A real run:

1. copies every metadata document it will replace into
   `.ngff06-backup/`;
2. writes exact coordinate fields and 0.6 image/label/scene metadata;
3. recomputes the acquired-asset manifest and refuses completion if any byte
   differs;
4. publishes `.ngff06-migration.json` only after the comparison succeeds.

The operation is idempotent after the completion marker exists. To recover an
interrupted migration, retain the store, restore the mirrored `zarr.json`
files from `.ngff06-backup/`, and remove only coordinate fields created by the
failed attempt after auditing them. Raw OST archives are never deleted.

