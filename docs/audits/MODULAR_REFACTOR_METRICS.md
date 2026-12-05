# Modular refactor structural metrics

This report records the characterized baseline and the repeatable structural checks used by
`docs/plans/MODULAR_REFACTOR_TRACKER.md`. It is an architecture signal, not a substitute for release builds
or invariant tests.

## Characterized baseline

The baseline is the last pre-migration checkpoint described in
`docs/design/MODULAR_CAPABILITY_ARCHITECTURE.md` and the first rendering/data audit:

| owner | baseline Rust LOC | issue |
|---|---:|---|
| `newvolim-ui/src/app.rs` | 25,565 | UI composition, resources, requests, rendering, and feature domains shared one file |
| `newvolim-server/src/main.rs` | 20,546 | bootstrap, routing, frame service, and domain workflows shared one file |
| `newvolim-portable/src/routes.rs` | 11,113 | request validation, planning, execution, and overlays shared one file |
| `newvolim-server/src/feature_store.rs` | 8,899 | discovery, arrays, objects, gates, review, and tracking shared one file |
| `newvolim-portable/src/session.rs` | 7,976 | session model, source opening, chunks, caches, and annotations shared one file |
| `newvolim-server/src/job_store.rs` | 4,576 | repository coordination and every job definition shared one file |
| `newvolim-server/src/job_store/store.rs` | 4,726 | persistence, cleanup, publication, execution, and recovery shared one file |
| `newvolim-io/src/lib.rs` | about 3,700 | source adapters and data-domain logic shared one file |
| `newvolim-render/src/lib.rs` | about 3,900 | contracts, planning, composition, and overlays shared one file |
| `newvolim-wgpu-frame/src/main.rs` | about 2,900 | reusable renderer was embedded in the binary |

The baseline additionally had duplicate string/match authorities for jobs, renderer fallback,
source providers, and UI capability composition; Leptos-owned cache/request state; and temporary
visibility/re-export bridges. The correctness audit that froze those contracts is tracked in
`docs/audits/POST_REMEDIATION_AUDIT_2026-11-01.md`.

## Current repeatable snapshot

Run these from the repository root using the release build of `rust_refactor`:

```sh
/home/mahogny/github/claude/rust_refactor/target/release/rust-refactor module-size-check \
  --manifest-path Cargo.toml --max-lines 5000
/home/mahogny/github/claude/rust_refactor/target/release/rust-refactor module-coupling-stats \
  --manifest-path Cargo.toml --format text
/home/mahogny/github/claude/rust_refactor/target/release/rust-refactor visibility-stats \
  --manifest-path Cargo.toml --semantic --format text
```

The 2026-11-02 in-progress snapshot checked 250 production files with no 5,000-line violation.
The semantic coupling graph contained 255 source modules, 240 directed module edges, 3,861
resolved cross-module references, 111 private-boundary accesses, 224 restricted-visibility bridge
uses, 237 compatibility glob imports, and eight strongly connected components. These figures are
the cleanup baseline: the final gate must not add compatibility globs or unexplained cycles, and
every remaining bridge/re-export must either be removed or documented with its owner and removal
condition.

The final post-split snapshot contains 285 source modules and 280 directed edges, with 4,342
resolved cross-module references, 110 private-boundary accesses, 242 restricted-visibility bridge
uses, and ten strongly connected components. The larger module count is intentional ownership
extraction. The remaining cycles are facade/domain pairs (typed endpoint catalogue, IO source and
array interpretation, portable render/session owners, protocol wire families, render
planner/registry, scene geometry, and UI API/tracking); none is an adapter-to-domain dependency
inversion. `scripts/check_architecture_boundaries.sh` enforces zero production parent-glob imports
and a 2,500-line ceiling. Semantic visibility review confirms that remaining crate-public registry
and wire values are public contracts, while the narrow job callback and dataset-lease bridges are
documented in `docs/audits/PHASE_F_REMEDIATION.md`.

The hard policy is `scripts/check_module_sizes.sh 5000`. Its soft warning is intentionally lower:
files near the hard limit require a reviewed ownership split rather than an exception. Test-only
owners may be larger when marked and kept out of the production policy.

## Public-surface policy

`visibility-stats --semantic` is the authoritative candidate inventory. Reductions are applied only
when the tool proves all workspace consumers and the affected release targets compile. Public
protocol/domain contracts remain public; sibling-only implementation details target `pub(super)`;
crate-internal service wiring targets `pub(crate)`; everything else is private. A mechanical move
must never widen visibility merely to make an intermediate layout compile.

The final architecture audit records:

- remaining `pub use` compatibility bridges and why each is a real crate contract;
- remaining `use super::*` imports and why explicit imports are not practical;
- strongly connected module groups that represent intentional mutually recursive domains;
- files above the 2,500-line design target and the cohesive owner that justifies each one.
