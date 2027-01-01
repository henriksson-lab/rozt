# Session application boundaries

`Session` is the browser composition root, not a feature store. The files below it are grouped by
application capability so request authority, state transitions, and effects for one feature stay
together:

- `lifecycle/`: connection, active-dataset identity, tab resources, request generations and shell;
- `rendering/` and `render/`: plane/volume presentation and renderer transport;
- `annotation/`, `segmentation/`, `tracking/`, and `vessel/`: scientific editing workflows;
- `analysis/`: measurement, gating, object lookup, and plate statistics;
- `catalog/`, `jobs/`, and `movie/`: workspace-level applications.

New asynchronous work must be owned by the relevant feature controller and admitted through a
captured dataset/request authority. Do not add independent request generations, mutable feature
state, or transport callbacks directly to `Session`. `Session` may compose controllers and route a
cross-feature lifecycle transition, but feature operations belong on their controller/store.

Progressive renderers keep three states separate:

1. immutable decoded cache entries;
2. the newest desired camera/plane;
3. the currently presented composition.

Cancellation retires desire and presentation only. A validated immutable response is published to
the cache before cancellation is observed, and a visual fallback is never promoted to exact state
for a newer request.
