# ROZT desktop app

The desktop app (`crates/newvolim-desktop`, product name **ROZT**) is the browser UI in a native
window. It runs the complete ROZT server inside the app, privately on a random `127.0.0.1` port,
and points the window at it. The page uses exactly the same HTTP and WebSocket routes as in a
browser, so viewing, annotation, segmentation, registration, jobs and every other server feature
work the same way. Nothing listens on a public address.

## Installing

Bundles are built by CI (`.github/workflows/desktop.yml`) for every push. Open the workflow run
on GitHub (Actions → **desktop**), and download the artifact for your system:

| artifact | contents | how to run |
|---|---|---|
| `rozt-desktop-linux-x86_64` | `ROZT_<version>_amd64.AppImage`, `ROZT_<version>_amd64.deb` | `chmod +x ROZT_*.AppImage && ./ROZT_*.AppImage`, or `sudo apt install ./ROZT_*_amd64.deb` and start **ROZT** from the menu (`rozt` on the command line) |
| `rozt-desktop-macos-arm64` | `ROZT_<version>_aarch64.dmg` (Apple silicon) | open the DMG and drag **ROZT** to Applications. The app is not signed: the first time, right-click it and choose **Open**, or run `xattr -dr com.apple.quarantine /Applications/ROZT.app` |
| `rozt-desktop-windows-x86_64` | `ROZT_<version>_x64-setup.exe` (NSIS installer) | run the installer. It is not signed, so SmartScreen asks for confirmation (**More info → Run anyway**). It installs the WebView2 runtime if Windows lacks it |

With the GitHub CLI: `gh run download -R henriksson-lab/rozt -n rozt-desktop-linux-x86_64`
(the latest successful run of the branch is used with `gh run list -w desktop` and `--run-id`).

## Using it

On first start ROZT asks for a folder containing OME-Zarr datasets. The **Data** menu adds more
folders (**Add Data Folder…**, Ctrl/Cmd+O) or removes them; each folder becomes a tab on the
dataset page (`--catalog-source`) and is allowed for reading and writing annotations
(`--allow-root`). The server reads its folders at startup, so a change restarts the app; running
jobs are separate processes and are reattached afterwards.

**Open in Web Browser** opens the same session in the system browser (useful for a browser with
WebGPU); links that open new windows (shared views, job outputs) also open there. Downloads go to
the Downloads folder.

The app keeps its state in the platform's per-user application data directory (**Data → Show App
Data Folder**):

| platform | directory |
|---|---|
| Linux | `~/.local/share/org.henrikssonlab.rozt` |
| macOS | `~/Library/Application Support/org.henrikssonlab.rozt` |
| Windows | `%LOCALAPPDATA%\org.henrikssonlab.rozt` |

It contains `desktop-settings.json` (the folder list), `state/` (review state, bookmarks,
catalogue; the server's `--state-dir`), `jobs/` (`--job-dir`), `auth.sqlite3` and `outputs/`,
the job output root (`--job-output-root outputs=…`) where jobs publish new datasets.
`ROZT_DESKTOP_DATA_DIR` overrides the directory and `ROZT_PAGE_DIR` the UI bundle.

Jobs run through the local-process backend. The desktop executable is also the job runner: the
server launches it with the job manifest in its environment (`--job-runner`), so no second binary
is shipped. Slurm, model-job executables (Cellpose, StarDist) and the bead workflow are not
configured by the desktop app; use the standalone server for those.
The runner's path is part of each job's manifest. An AppImage is mounted at a new path on every
start, so a job still running when an AppImage session ends cannot be reattached later; the `.deb`
and the macOS and Windows installs have fixed paths.

## Platform support

| | Linux | macOS | Windows |
|---|---|---|---|
| viewing, annotation, catalog, jobs | yes | yes | yes |
| GPU (server-side wgpu renderer) | Vulkan, GL | Metal | DX12, Vulkan |
| native Palace Vulkan renderer (fallback path) | with a Vulkan driver | only with a Vulkan loader (MoltenVK) installed | with a Vulkan driver |
| in-page WebGPU rendering | WebKitGTK: not enabled; the page uses server-side frames, or **Open in Web Browser** | WKWebView: with the WebGPU of macOS 26 and later | WebView2: yes |
| pause / resume a running job | yes | yes | no (cancel works; Windows has no process-group stop) |
| writable-directory checks | descriptor-relative (race-free) | path-checked | path-checked |

On macOS and Windows the server's writable-directory capabilities (annotation saves, catalog
directories and moves, job publication) use a path-checked implementation that rejects symbolic
links and junctions but re-resolves paths, so it is not race-free against another local process
swapping folders. This is acceptable for a private single-user server and is enabled only by the
desktop build (`desktop-path-capability` feature); the standalone server keeps failing closed
there. The embedded server has authentication off: any program of any user on the same computer
that finds the loopback port can use it, as with a locally started `newvolim-server`.

## Building

Release builds only (see `AGENTS.md`). Requirements: the Rust toolchain with the
`wasm32-unknown-unknown` target, [trunk](https://trunkrs.dev) and the Tauri CLI
(`cargo install tauri-cli --version '^2' --locked`), plus the sibling checkouts described in
`.github/workflows/build.yml`. Linux needs the WebKitGTK 4.1 development packages listed in that
workflow.

```bash
(cd crates/newvolim-ui && trunk build --release)          # the UI bundled into the app
(cd crates/newvolim-desktop && cargo tauri build --bundles appimage,deb)   # Linux
#                                     macOS: --bundles app,dmg     Windows: --bundles nsis
```

Bundles land in `target/release/bundle/`. To run without bundling:

```bash
cargo build --release -p newvolim-desktop
target/release/newvolim-desktop          # uses crates/newvolim-ui/dist directly
```

Headless checks (no window):

```bash
target/release/newvolim-desktop --smoke-server /path/to/scratch   # embedded server + job runner
target/release/newvolim-desktop --smoke-local /path/to/image.ome.zarr   # Palace rendering
cargo test --release -p newvolim-desktop
```

`cargo tauri build` names the executable `rozt` (`target/release/rozt`); a plain `cargo build`
leaves it as `newvolim-desktop`. The `job-bead` feature of the desktop crate enables the bead
workflow adapter. Running the workflow requires the Blockflow `bead-layer-distance` executable.
