# Repository serving policy

The repository owner gives standing authorization to run the current ROZT release server for
this checkout with these settings:

- bind to `0.0.0.0:9876`;
- recursively expose every dataset below `/husky/otherdataset/teresa` without authentication;
- use `/tmp/rozt-state` and `/tmp/rozt-jobs` for writable server state;
- stop an existing ROZT process on port 9876 and restart it after builds or configuration changes;
- expose `/husky/otherdataset/teresa` as the `teresa` job output root.

Use `scripts/serve-teresa.sh` so the command and model configuration remain consistent. This is
an explicit persistent user authorization for this repository. A platform approval gate may still
require its own confirmation and takes precedence if it refuses the action.

# Build storage policy

Use release profiles for every Cargo build, check, Clippy run, test, and executable invocation.
Debug artifacts are not retained on this host because they consume excessive space on `/data`.
Repository scripts must pass `--release`, and ad-hoc verification must do the same.

# Renderer change acceptance policy

Any change to a fundamental 2D or 3D rendering, presentation, caching, scheduling, transport, or
tile-selection path must pass real-browser integration tests on representative real datasets before
it is described as complete. The acceptance evidence must cover all of the following:

- time to the first scientifically useful image, not merely DOM readiness or a loading indicator;
- visual correctness of the scientific pixel region in every affected pane; UI chrome, text,
  backgrounds, crosshairs, and overlays must not make a blank or flat image pass;
- sustained pan, zoom, slice, and (for 3D) rotation responsiveness, including input-to-present
  latency and frame cadence;
- intelligent source selection and tile traffic: retained useful pixels stay visible, cached motion
  does not refetch, pyramid transitions do not blank or regress to needlessly coarse data, unrelated
  panes do not reload, and request/upload counts remain bounded;
- representative DPR, plane/layout, channel datatype, pyramid, label/overlay, tab-return, transient
  failure, and remote-latency cases affected by the change.

At least one case must exercise the exact production dataset or data-layout class that motivated the
change. A synthetic/unit test or a whole-pane screenshot variance check is not sufficient evidence.
The browser oracle must isolate the compositor's scientific viewport and compare it against an
expected image, independent reference rendering, or robust content statistics. Performance claims
must come from release builds with hardware acceleration explicitly identified.
