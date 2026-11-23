# B-spline displacement: sampling cost and out-of-core notes (open, revisit)

Status: discussion note, 2026-11-23. Nothing here is implemented. To be revisited after the user has
checked the B-spline layers in practice (see `BSPLINE_TRANSFORM_LAYERS.md` for the feature).

## Current state

Both renderers evaluate the cubic B-spline exactly at every sample:

* 2D browser panes: 16 `texelFetch` of the `RG32F` control texture per fragment (4 x 4 taps,
  cubic weights), then one source fetch.
* 3D Palace raycaster: `displace_point(channel, p)` reads the 4 x 4 coefficients from a storage
  buffer (`DISPLACEMENT_BINDING`) at every ray sample before the voxel lookup.

Measured (2D only): GPU 0.06-0.43 ms per frame, input-to-present p95 9-18 ms. The control grid is a
few hundred values and stays in the texture cache, so the 16 reads are likely cheaper than the
(cache-missing) volume reads. Palace 3D cost was not benchmarked (not requested).

## Ways to reduce the 16 reads

1. **Precomputed dense field + one filtered fetch.** On every knot change evaluate D on a grid
   finer than the knots (e.g. 8 samples per knot interval), store as a small RG texture, sample
   with hardware bilinear filtering: 1 fetch. Error: piecewise-linear approximation of a smooth
   field, far below a voxel at 8x; hardware filter weights are ~8-bit (error <= 1/256 of the
   neighbouring-texel difference, negligible on such a grid). Cost: memory x oversampling^2
   (64x at 8x). Palace would need a sampled texture instead of the storage buffer (or a manual
   4-read bilinear lookup).
2. **Exact cubic B-spline with 4 bilinear fetches** (Sigg & Hadwiger, GPU Gems 2 ch. 20: fold the
   cubic weights into shifted linear-filter positions). Exact up to filter precision; reads the
   coefficient grid directly, so **no extra memory**. 3D field: 8 fetches instead of 64.
3. Smaller tricks: D depends on (x, y) only and is smooth over millimetres, so along a ray it can
   be evaluated every few samples and interpolated; rays outside the field support skip it.

## Out-of-core compatibility

The field is not volume data: its size is set by knot spacing and extent, not by voxel resolution
or pyramid level (precomputed 40 x 40 mm at 0.5 mm: 80 x 80 x 2 floats, ~50 KB; even at 50 um
~5 MB). It stays fully resident and keyed by `ScalarDisplacementKey`; volume bricks keep paging as
before. What would break out-of-core is a dense voxel-resolution displacement volume; avoid that.

Precompute multiplies memory by oversampling^2, which could matter for very fine knots over very
large areas. Option 2 is memory-neutral at any scale and is the safer default for Palace; the 2D
shader can use either.

## The actual out-of-core issue (exists today, independent of the above)

Displacement changes which bricks a ray touches. The raycaster's entry/exit box is the
undisplaced source box, so content displaced near the faces can be clipped. If Palace derives
brick requests from what the shader actually samples (GPU feedback), sampling at displaced
positions requests the right bricks automatically; any geometry-based request/bounding step must
be dilated by max |D| (cheap: bounded by max |coefficient| since cubic B-spline weights are a
partition of unity). Not yet checked which applies in the placed multi-source path.

## Suggested order if revisited

1. Dilate ray bounds / brick requests by max |D| (correctness).
2. Palace: 4-fetch exact cubic (option 2), coefficients as a sampled texture.
3. 2D: option 1 or 2, only if profiling shows the field evaluation matters.
