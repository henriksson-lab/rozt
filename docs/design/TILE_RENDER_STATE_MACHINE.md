# Tile rendering state machine

ROZT treats each orthogonal pane as a transactional renderer. Network completion order must not
decide which pixels remain on screen.

## State

Each intensity renderer and label renderer owns:

- `desired`: the tile frame implied by current application state;
- `committed`: the most recent frame for which every required tile decoded successfully;
- `epoch`: a monotonically increasing transaction number;
- `pending`: the immutable tile URLs still required by the current epoch;
- `decoded`: URLs that decoded earlier in this browser session.

A frame's semantic key contains dataset, source, plane, cut, timepoint, and render recipe
generation. Its viewport and pyramid level are placement details. A tile URL contains the full
semantic and source placement identity, including the timepoint.

## Transitions

1. **View change:** derive `desired`, increment `epoch`, and set `pending` to desired URLs absent
   from `decoded`.
2. **Already decoded:** if `pending` is empty, commit `desired` immediately.
3. **Tile decoded:** add its URL to `decoded`. Remove it from `pending` only when the callback's
   epoch equals the current epoch. Commit when that removal empties `pending`.
4. **Stale tile decoded:** it may warm `decoded`; it cannot mutate `pending` or `committed`.
5. **Semantic change:** keep the committed frame visible and keep the desired frame hidden until
   it commits. This prevents a mixture of cuts, timepoints, or rendering recipes.
6. **Placement-only change:** keep the committed frame visible and reveal decoded desired tiles
   progressively. Both frames describe the same pixels, so overlap is safe.

Continuous pointer motion updates placement immediately. Semantic cut changes are coalesced for
75 ms before deriving a new desired frame. This bounds obsolete side-plane requests without
delaying pan feedback.

The committed DOM layer stays mounted. Starting a transition does not reconstruct the only known
good image.

## Invariants

1. A visible, fully active frame equals `desired` for the current epoch.
2. Only the current epoch can change `committed`.
3. `committed` is complete; a partly decoded frame is never recorded as committed.
4. Frames with different semantic keys are never composited together.
5. While a replacement is incomplete, a previously committed frame remains available.
6. The same immutable URL cannot denote different timepoints or pixel recipes.

These rules do not depend on HTTP response order, browser cache eviction, or whether a DOM node
survives a reactive update.
