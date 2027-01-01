# Workspace package roles

ROZT keeps related packages in one Cargo workspace so every supported contract and application is
release-checked together. The `crates/` directory is a package container, not a claim that every
member is a reusable library. Moving application and tool packages to new top-level directories
would add path churn without changing their ownership, so their current paths are intentional.

| Package | Role | Installed capability |
| --- | --- | --- |
| `rozt-server` | ROZT HTTP/WebSocket server application and composition root | Active |
| `rozt-ui` | Browser/WASM application | Active |
| `rozt-desktop` | Desktop app (Tauri): the UI over an in-process server ([desktop.md](desktop.md)) | Active, separate binary |
| `rozt-decode-bench` | Decode benchmark/tool package | Developer tool only |
| `rozt-api-contracts` | Typed route-contract library shared by server and UI | Active |
| `rozt-protocol` | Stable scientific and application wire contracts | Active |
| `rozt-assistant-protocol` | Provider-neutral assistant contract proposal | Parked; not installed or advertised |
| `rozt-portable` | Headless dataset/session and portable rendering application logic | Active |
| `rozt-render` | Renderer contracts, planning, and composition | Active |
| `rozt-wgpu-frame` | WebGPU frame implementation | Active when selected |
| `rozt-residency` | Chunk residency, page assembly, rays, and point rendering | Active |
| `rozt-io` | Dataset sources, metadata, transforms, and pyramid I/O | Active |
| `rozt-scene` | Scene and annotation geometry models | Active |
| `rozt-cache` | Shared bounded-cache policy | Active |

The assistant package's more detailed activation rule is recorded in its own README. A future
assistant implementation must explicitly register server and UI capabilities before its status in
this table changes. Desktop and decode-benchmark paths should move only as part of a deliberate
workspace-wide package-path migration, not as cosmetic module cleanup.
