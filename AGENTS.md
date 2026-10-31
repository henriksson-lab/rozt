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
