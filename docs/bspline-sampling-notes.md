# B-spline displacement: sampling cost and out-of-core notes (open, revisit)

Status: discussion note, 2026-11-23. Step 1 below is implemented; the rest is not. To be revisited after the user has
checked the B-spline layers in practice (see `docs/design/BSPLINE_TRANSFORM_LAYERS.md` for the feature).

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

## Out-of-core and bounds in Palace: findings from the code (2026-11-23)

Read in `palace-core/src/operators/raycaster/{raycaster.glsl,mod.rs}` and
`palace-frame/src/lib.rs` (placed-scene setup).

**Brick paging is already correct.** Bricks are requested only by GPU feedback: every sample calls
`try_sample` at the *displaced* source position and, if the brick is not resident, inserts it into
the request table and stops the ray until the next round. Nothing in this path predicts bricks from
geometry, so the right bricks (and only those) are paged in, out of core, at every LOD. Since D is
smooth, displaced rays keep the same brick locality as undisplaced ones.

**The real gap is the ray box (clipping).** The placed path builds one ray box as the union of the
*undisplaced* placed source boxes (`palace-frame` lib.rs, the `scene_min`/`scene_max` loop) and
marches only between its entry and exit points. With the pull-back, scene point x shows source
content at P^-1 x + D. Content within |D| of a box face that is displaced outward is never marched,
so it is cut off. Samples whose displaced position falls outside the source are already handled
(`SAMPLE_RES_OUTSIDE` -> transparent), so only the box needs fixing.

Fix (cheap, exact, conservative): before the corner loop, dilate each displaced source's box along
the field's two axes by

    B_axis = unit_scale * max_k |c_axis,k|

The cubic B-spline weights are non-negative and sum to <= 1 (exactly 1 inside the grid; the shader
treats coefficients outside the grid as zero), so |D_axis(p)| <= B_axis everywhere. Transform the
dilated corners with the placement as now. This is the 3D counterpart of what the 2D browser path
already does (conservative box planning with a quantised |D| bound in the content key).

**Things that are fine today only because the placed path is restricted**, and that would need
care if displacement were added to the fast single-volume path:

* Empty-space skipping (const-brick table) computes the skip length from a straight path in source
  space. With displacement the source-space path is bent by the Jacobian J of D, so a skip can
  overshoot into the next brick. The placed path passes no const-brick table, so no skipping
  happens. If it were enabled: shrink the skip by 1 / (1 + L), where L bounds |J|. The derivative of
  a cubic B-spline is a quadratic B-spline of coefficient differences, so
  L <= unit_scale * max |c_k+1 - c_k| / knot_spacing, computable on the CPU per field.
* Phong shading would need the gradient mapped by (I + J)^T. The placed path requires
  `Shading::None`. The error is negligible at small strain anyway.
* Step size and LOD come from undisplaced geometry; the source-space step is scaled by at most
  (1 + L). That is negligible for realistic fields (L of a few percent).

**Folding (affects 2D and 3D).** x -> x + D(x) is injective if L < 1. Knot edits are not clamped,
so a long drag can fold the field. The render is then duplicated or missing content that still looks
plausible. Suggest computing L (bound above, or exact on a fine grid) when an edit is committed, and
warning in the layer card when L >= ~0.5 (and refusing or flagging at >= 1). The same L also gives
the skip bound above.

**Field key and progressive state.** A changed field changes `ScalarDisplacementKey`, and with it
the transfer equality, which restarts the progressive raycast. This is correct. Already-resident
bricks are reused, and only bricks newly reached by the displaced samples are requested.

## Suggested order if revisited

1. **Done (2026-11-23; see `docs/design/BSPLINE_TRANSFORM_LAYERS.md` section 11).** Decided by the user
   on 2026-11-23: do all of step 1, with clamping, after the merged main is published on 9876.
   Implemented as specified, with one addition: knots outside the grid count as zero neighbours.
   Server PUTs clamp a single changed knot and reject other folding grids with 400.
   * Dilate the placed ray box by B = unit_scale * max |c| per field axis (palace-frame).
   * Clamp knot edits so the field cannot fold. Use the sufficient condition: every Jacobian
     entry |dD_i/dx_j| <= unit_scale * |c_k+1 - c_k| / knot_spacing (neighbour differences along
     x_j of component i) is at most L_ENTRY. Since ||J||_2 <= ||J||_F <= 2 * max entry, an entry
     limit of 0.25 keeps ||J||_2 <= 0.5 (injective with margin). During a drag, the dragged
     coefficient (both components) is clamped into the interval allowed by its 4 neighbours. The
     knot then stops following the pointer at the limit, and the card shows that it is clamped.
     The same clamp applies server side to `PUT .../deformation`, so scripts cannot bypass it.
     Fields loaded from a sidecar that exceed the limit are shown as they are and marked as
     exceeding it; they are not silently altered. "Reset to file" restores them.
   * The same L gives the empty-space-skip bound if skipping is ever enabled with displacement.
2. Palace: 4-fetch exact cubic (option 2), coefficients as a sampled texture.
3. 2D: option 1 or 2, only if profiling shows the field evaluation matters.
