# Extending ROZT capabilities

ROZT extensions are statically linked Rust implementations. Cargo features decide which
implementations are installed; persisted IDs and versions remain readable when an implementation is
absent. Do not add a second switch beside a registry, silently substitute another implementation,
or put lifecycle ownership in an Axum/Leptos adapter.

## Common contract

Every capability has:

1. a stable typed ID and explicit schema/implementation version;
2. one descriptor in its canonical registry;
3. a typed factory or adapter owned by that registry entry;
4. deterministic ordering and duplicate-ID rejection;
5. an explicit unavailable projection for persisted references;
6. one Cargo feature controlling advertisement and implementation;
7. parity tests proving that what is advertised is exactly what can execute.

Registries describe and construct implementations. Services own admission, authorization, caches,
cancellation, persistence, recovery, and cleanup. Wire strings are parsed once at the boundary and
become typed identities before dispatch.

## Capability owners

| family | canonical owner | lifecycle owner |
|---|---|---|
| UI page/ribbon/pane/tool/job form | `newvolim-ui::ui_capabilities` | UI application services |
| job definition | server job definition registry | `JobCoordinator` |
| compute backend | `ComputeBackendRegistry` | backend runtime plus `JobCoordinator` |
| dataset source | `newvolim-io` dataset-source registry | dataset/resource services |
| renderer | `newvolim-render::RendererRegistry` | render service/portable executor |
| scientific overlay | `newvolim-render::OverlayRegistry` | overlay service and typed loaders |

Catalogue overlay datasets and scientific render overlays are related inputs but not the same
capability: catalogue discovery identifies dataset relationships; the overlay registry decides how
scientific payloads are loaded and composed.

## Adding a capability

1. Define or reuse a GUI/framework-independent domain contract. Keep Leptos, Axum, filesystem
   ambient authority, and transport JSON out of it.
2. Add the stable ID/version and persisted unavailable representation before the implementation.
3. Implement the narrow port. Read-only dataset sources must implement `DatasetReadSource`; only an
   explicit mutation capability may cross publication/cleanup boundaries.
4. Add exactly one registry entry with its typed factory/adapter and deterministic presentation
   metadata.
5. Add a default-off or default-on feature deliberately. A disabled implementation must not be
   advertised, but its persisted identity must still decode and display as unavailable.
6. Route adapters decode/authorize, issue one typed service command, and encode the result. UI
   adapters render a projection and issue one typed command.
7. Add uniqueness, advertised/dispatch parity, exact-unavailable, and no-fallback tests.
8. Run the release matrix relevant to the capability, including minimal and selected-feature
   configurations and WASM when browser code is affected.

## Resource and state rules

- Cache keys include server/source authority, immutable dataset revision, and semantic request
  identity. Presentation generations are not content revisions.
- A pane leases shared resources. Closing one pane releases only its lease and cancellation scope.
- Stale completions carry typed stream/generation identities and cannot publish into a replacement
  request.
- Multi-resource mutation belongs to a coordinator with durable intent, idempotent recovery, and a
  defined external commit point.
- Renderer receipts prove the exact planned backend and scientific composition semantics; execution
  cannot invent fallback order.

## Required release checks

Use release profiles only:

```sh
scripts/check-server-features.sh
scripts/check-ui-capabilities.sh
scripts/check_module_sizes.sh 5000
cargo fmt --check
```

Also release-check and test the directly affected crate. CUDA-qualified all-feature checks may be
reported separately on hosts without `nvcc`; portable features must still be checked together.

Mechanical moves use `/home/mahogny/github/claude/rust_refactor`. Only one writer may own a durable
transaction at a time. If the tool refuses a macro/cfg-sensitive move, document the refusal, make an
audited `apply_patch` move without widening visibility, and run the same release verification.
