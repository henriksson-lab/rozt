# Surface painting deployment — 2026-11-08

Port 9876 runs the release backend with the versioned UI selected by `target/teresa-ui-current`. Port 9877 keeps its existing process, backend, configuration and `crates/newvolim-ui/dist` assets. Source AF and existing label payloads were not changed by this deployment. New weak-label publication was a separate coordinated operation.

The deployed backend SHA-256 is `96928e299613e9d93d7f58b2636780854e65f4482c6640c3cac454c340ae6029`. The complete executable/UI/configuration identities, state manifests and recovery checks are in `docs/deployment/SURFACE_PAINTING_DEPLOYMENT.json`; exact receipt hashes are indexed in `docs/deployment/SURFACE_PAINTING_EVIDENCE_INDEX.json`. These identify a dirty development checkout, not merely its base Git commit.

## Persistence

Live state is `/home/mahogny/.local/state/rozt/teresa-review-state` on local ext4. `scripts/serve-teresa.sh` follows the local XDG state convention, with `ROZT_STATE_DIR` override; `ROZT_PAGE_DIR` can select the versioned UI. `/tmp/rozt-state` is a compatibility symlink. Jobs remain in `/tmp/rozt-jobs`.

For the current C39 derived images, state subdirectories are `14aaf504c9fe425f` (5a) and `1d136c6930342184` (6a). New-layer metadata is in `<state>/<dataset>/authored-labels/<name>/`; current sparse overrides and complete drag history are in `<state>/<dataset>/label--<name>/dense-label-edits.json`. New layers use zero fill and create no source-volume chunks. Protect the live state root and export valuable reviews with source/current-label revisions.

The original temporary state, validated cold Husky copies and raw recovered SAM DB/WAL/SHM files were preserved. The live state was moved off NFS after checking filesystem type and SQLite WAL requirements. File hashes matched before restart; SQLite quick/full integrity checks and WAL replay passed. The previously unlinked SAM database contained zero work areas; collections retained eight entries. No active state or logs were deleted.

## Recovery and rollback

The full receipts are under `/husky/henriksson/for_imaging_ulf_stitch/rozt/deployment_backups/`, with initial recovery at `surface-paint-20261108T094844Z` and final local migration at `surface-paint-local-state-20261108T095714Z`.

The initial backup includes `server-previous`, its hash, and the exact previous argv. Its UI remains untouched in `crates/newvolim-ui/dist`. If code rollback becomes necessary, first coordinate the current 9876 owner, stop only that service, then launch the preserved executable with the recorded previous arguments from the checkout directory. The recorded `/tmp/rozt-state` argument resolves to the current local durable root. Do **not** replace current state with an older snapshot: that would discard subsequent reviews. Older code may not display authored layers, but their metadata/history must be retained. Port 9877 needs no restart.

## Verified delivery

All eight fresh review links in `docs/deployment/SURFACE_REVIEW_URLS.md` passed actual served scientific-pixel toggles and exact AF-only restoration. The three 2D views issued no volume requests; 3D checks waited for finalized frames. Standard sparse absent chunks returned ID0 in all three weak layers. Test annotations were confined to disposable isolated-server state; published images received none.
