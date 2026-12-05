# Workspace package roles

ROZT keeps related packages in one Cargo workspace so every supported contract and application is
release-checked together. The `crates/` directory is a package container, not a claim that every
member is a reusable library. Moving application and tool packages to new top-level directories
would add path churn without changing their ownership, so their current paths are intentional.

| Package | Role | Installed capability |
| --- | --- | --- |
| `newvolim-server` | ROZT HTTP/WebSocket server application and composition root | Active |
| `newvolim-ui` | Browser/WASM application | Active |
| `newvolim-desktop` | Desktop app (Tauri): the UI over an in-process server ([desktop.md](desktop.md)) | Active, separate binary |
| `newvolim-decode-bench` | Decode benchmark/tool package | Developer tool only |
| `newvolim-api-contracts` | Typed route-contract library shared by server and UI | Active |
| `newvolim-protocol` | Stable scientific and application wire contracts | Active |
| `newvolim-assistant-protocol` | Provider-neutral assistant contract proposal | Parked; not installed or advertised |
| `newvolim-portable` | Headless dataset/session and portable rendering application logic | Active |
| `newvolim-render` | Renderer contracts, planning, and composition | Active |
| `newvolim-wgpu-frame` | WebGPU frame implementation | Active when selected |
| `newvolim-residency` | Chunk residency, page assembly, rays, and point rendering | Active |
| `newvolim-io` | Dataset sources, metadata, transforms, and pyramid I/O | Active |
| `newvolim-scene` | Scene and annotation geometry models | Active |
| `newvolim-cache` | Shared bounded-cache policy | Active |

The assistant package's more detailed activation rule is recorded in its own README. A future
assistant implementation must explicitly register server and UI capabilities before its status in
this table changes. Desktop and decode-benchmark paths should move only as part of a deliberate
workspace-wide package-path migration, not as cosmetic module cleanup.
