# ROZT three-round correctness remediation

Status: active
Started: 2026-11-01
Baseline commit: `b8a13cd`

This ledger preserves the findings from the fresh post-remediation parallel audit. A finding is
complete only when both the immediate failure and the design weakness that allowed it are fixed.
Every fix must identify one state-transition owner, use typed/authority-qualified identity, make
terminal bookkeeping unconditional where applicable, bound resource use before allocation, and
add focused invariant evidence. Cosmetic changes do not count.

All Cargo verification is release-only. Work is batched by non-overlapping ownership domain.

## Round protocol

1. **Round 1:** fix all 25 baseline findings below and verify focused invariants.
2. **Round 2:** run a new parallel audit against the round-1 tree, append every concrete finding,
   fix all of them with the same design standard, and verify again.
3. **Round 3:** repeat the independent parallel audit and remediation once more.
4. Finish only after native server/UI and WASM release builds, focused tests, actionable lint,
   formatting, diff checks, and module-size enforcement pass, and the final parallel audit has no
   remaining actionable correctness-by-design finding.

## Round 1 — UI lifecycle and authority

- [x] **R1-U1 — Tab-safe terminal bookkeeping.** Settings writes and scene mutations retain their
  originating tab owner/store and always settle its state machine after success, failure,
  cancellation, or deactivation. Stale completion may suppress presentation but never cleanup.
  Reactivation reconciles uncertain server state.
- [x] **R1-U2 — Owner-aware inactive-tab close.** Closing any tab addresses its stable owner key,
  checks that owner's dirty state, cancels its resources, removes it from the registry, and updates
  the visible projection in one transition.
- [x] **R1-U3 — Transactional catalogue reconciliation.** Catalogue projection, tab registry,
  active route, mutable locator, unavailable owners, publication replacement, and dirty-state
  confirmation reconcile through one owner/transaction.
- [x] **R1-U4 — Per-tab time selection policy.** Move time-selection policy into the dataset owner
  and include it in typed scene-settings capture/restore so tab switching cannot leak policy.
- [x] **R1-U5 — Source-qualified analysis identity.** Collection sources/object references and
  analysis request/cache keys use source-qualified dataset authority plus pinned publication and
  revision, never first-match bare strings.
- [x] **R1-U6 — Authority-qualified lineage saves.** Lineage mutation uses an exact workspace,
  source, object, and request-generation ticket; only that owner can accept completion.
- [x] **R1-U7 — Event-driven review synchronization.** Remove unconditional three-second review
  polling. Use revision/publication events with a visibility-aware, backed-off reconnect audit.

## Round 1 — Jobs, security, filesystem, and catalogue durability

- [x] **R1-J1 — Reachable cleanup retry transition.** `CleanupFailed` can atomically claim a retry,
  execute cleanup once, and reach a valid terminal state; the state machine has focused tests.
- [x] **R1-J2 — Non-evicting view-session admission.** Public session requests cannot churn the
  global registry or evict active render scopes. Reuse/bind scopes and rate-limit issuance by an
  appropriate browser/principal authority.
- [x] **R1-J3 — Conservative fingerprint transitions.** `Some/None` fingerprint transitions and
  metadata-read failure invalidate publication state rather than silently retaining stale caches.
- [x] **R1-J4 — Durable output-reservation release/reaping.** Release is Result-bearing and durable;
  corruption is visible/quarantined; a periodic idempotent reaper handles post-restart grace
  without requiring another restart.
- [x] **R1-J5 — Capability-owned recursive cleanup.** Verification, quarantine, and deletion of
  generated output/table/model trees use retained descriptor authority without pathname TOCTOU.
- [x] **R1-J6 — Claimed deferred launch.** Accepted jobs durably transition to a unique launching
  claim before task/backend creation; duplicate calls are idempotent and cannot clean a live run.
- [x] **R1-J7 — Bounded upload/job admission.** Enforce durable per-owner/global session, queued-job,
  task, file, reserved-byte, and received-byte quotas with expiry/reaping and a bounded scheduler.
- [x] **R1-J8 — Rate-limited nonblocking authentication.** Login backoff limits source+username;
  password hashing occurs in a bounded blocking pool after releasing SQLite locks.

## Round 1 — Rendering, publication, streaming, and wire contracts

- [x] **R1-R1 — Publication-leased installed scenes.** Every render revalidates the installed
  scene's server-issued dataset publication/source epoch, or publication atomically retires it.
  Prepared scientific state cannot mix epochs.
- [x] **R1-R2 — Byte-bounded source chunks.** Plan/admission computes decoded and encoded byte cost
  before IO. Per-request and concurrent leases prevent count-bounded multi-GiB allocations.
- [x] **R1-R3 — Per-view HTTP frame scheduling.** Remove process-global `SessionId(0)`; HTTP frame
  ordering uses the validated view/stream authority or the obsolete endpoint is removed.
- [x] **R1-R4 — Workspace-owned plane stream lifecycle.** Tab owners lease a workspace namespace;
  suspend/close retires volume and every plane stream atomically without enumerating panes.
- [x] **R1-R5 — Retryable prepared-scene failures.** Cache only successfully prepared scenes;
  transient preparation failure leaves the scene retryable while deterministic validation remains
  representable separately.
- [x] **R1-R6 — Coherent interactive completion policy.** Server and UI share one typed request
  history/presentation rule: stale frames are either intentionally presentable under captured keys
  or never transmitted; no duplicate current request churn.
- [x] **R1-R7 — Publication-gated revision computation.** All revision lookup/insertion paths share
  the publication gate or a private already-locked helper, so old metadata cannot re-enter after
  eviction/version bump.

## Round 1 — Remaining durability and defensive contracts

- [x] **R1-D1 — Corruption-safe projection revision.** Corrupt or missing job projection revision
  cannot silently roll back to zero; recovery derives a monotonic value or exposes/quarantines the
  corruption before serving events.
- [x] **R1-D2 — Error-preserving catalogue traversal.** Individual directory/file-type failures
  make a scan partial/failed and preserve the previous subtree; authoritative scans never silently
  delete datasets because iterator errors were filtered out.
- [x] **R1-D3 — Bounded binary volume decode.** The shared decoder validates flags, service pixel
  limits, payload arithmetic, and codec dimensions before canvas allocation/presentation.

## Round 1 verification record

Record focused invariant tests, release build commands, and structural evidence here after the
implementation batches land.

- Native integration: `cargo check --release -p newvolim-server --bins -p newvolim-ui` passes
  without first-party warnings after removal of dead compatibility adapters.
- Browser integration: `cargo check --release -p newvolim-ui --target wasm32-unknown-unknown`
  passes; the only diagnostic is the third-party `proc-macro-error2` future-compatibility notice.
- Server tests compile: `cargo test --release -p newvolim-server --lib --no-run` passes.
- Focused release tests pass for strict binary-frame bounds, browser view-scope reuse/revocation,
  descriptor-confined recursive cleanup, stale/corrupt output reservations, pre-IO byte admission,
  workspace-wide stream retirement, and expired-upload reaping.
- `cargo fmt --all -- --check`, `git diff --check`, and `scripts/check_module_sizes.sh` pass.

## Round 2 findings and verification

Fresh parallel audit completed after Round 1. Findings are grouped by their next semantic owner.

### UI ownership and authority

- [x] **R2-U1 — Canonical authority construction.** `DatasetAuthority::from_record` uses the exact
  immutable source revision published by the server; initial open and descriptor refresh never
  create/repair different owners for the same publication.
- [x] **R2-U2 — One complete owner transition.** Activation, replacement, dirty-state policy,
  socket teardown/setup, annotations, settings, movies, bookmarks, SAM, presentation, and feature
  bootstrap are one transaction; direct close+activate sequences are private/impossible.
- [x] **R2-U3 — Reconcile every publication owner.** Inactive owners are checked against full
  authority and dirty conflicts are surfaced before publication replacement.
- [x] **R2-U4 — Registry-wide dirty guard.** Unload, logout, origin change, and close consult every
  tab owner's unsaved annotations.
- [x] **R2-U5 — Unambiguous catalogue owner index.** One current owner exists per catalogue key, or
  singular operations require the complete tab key; no first `HashMap` match.
- [x] **R2-U6 — Preserve analysis authority through transport/navigation.** Pending image, HTTP
  requests, cache keys, and Open Dataset keep source-qualified authority without string downgrade.
- [x] **R2-U7 — Connection-qualified analysis requests.** Every analysis lifecycle key includes
  connection generation and is retired on same-origin reconnect.
- [x] **R2-U8 — Live review revision events.** Cross-user review and segment-map changes publish
  affected-owner events; focus/visibility refresh is reconnect auditing only.

### Server, jobs, auth, upload, and catalogue

- [x] **R2-J1 — Transactional login/session issuance.** Admission precedes persistence; failed view
  issuance rolls back DB/memory allocations; guest and successful login remain rate-accounted;
  sessions/audit rows have explicit caps and retention.
- [x] **R2-J2 — Bounded pre-hash login queue.** Cheap admission occurs before a bounded nonblocking
  Argon queue; excess callers receive 429/503 without occupying unlimited tasks.
- [x] **R2-J3 — Bounded storage executor.** Upload and job persistence run as atomic operations in a
  bounded blocking executor with backpressure, never on Tokio request workers.
- [x] **R2-J4 — Atomic bulk admission.** Batch cardinality and remaining per-user/global slots are
  claimed before output resolution/reservation and consumed atomically by child persistence.
- [x] **R2-J5 — Bounded TTL limiter registry.** Login/view limiter keys expire globally and have a
  hard cardinality cap.
- [x] **R2-J6 — Isolated corrupt uploads.** Corrupt manifests are quarantined/visible without
  disabling admission for every upload.
- [x] **R2-J7 — Migrate/expire legacy uploads.** Zero timestamps derive a durable conservative
  migration time and cannot consume quota forever.
- [x] **R2-J8 — Error-preserving non-UTF8 discovery.** Traversable non-UTF8 directory names are
  handled from `OsStr` bytes or make the scan explicitly partial, never silently omitted.
- [x] **R2-J9 — Stable reservation quarantine.** Reapers scan canonical reservation records only;
  corrupt files move to a separate quarantine directory once.
- [x] **R2-J10 — Post-commit durable dispatcher.** Batch API returns success after durable commit;
  a reconciler claims/launches every child and terminally records launch failure without restoring
  pre-commit semantics.
- [x] **R2-J11 — Durable upload data tree.** Newly created parents and file entries are fsynced;
  completion verifies sizes and syncs the tree before committing `complete=true`.

### Rendering and data contracts

- [x] **R2-R1 — Dataset read lease through presentation.** Publication authority is held across
  source IO, queued render/chunk work, and completion; publication waits or swaps immutable roots,
  with an epoch check before presentation.
- [x] **R2-R2 — Globally unique stream lease.** Workspace stream namespace is page-global,
  activation-qualified, dataset/source-scoped, non-reused, and retired exactly.
- [x] **R2-R3 — Full plane presentation authority.** Progressive fallback keys include origin,
  canonical dataset/publication/revision, and every layer instance/source identity.
- [x] **R2-R4 — Exact response memory lease.** Source encoding has one admitted buffer or charges
  exact peak; the response body owns the lease through drop/transmission.
- [x] **R2-R5 — Typed source capacity errors.** Invalid, superseded, and transient-pressure errors
  map to distinct HTTP statuses and retry policy.
- [x] **R2-R6 — Pane-qualified HTTP rendering.** HTTP frame scheduling carries a render-stream ID
  and keys admission by `(view session, stream)`, or the legacy endpoint is removed.

### Round 2 verification record

- Release native server/UI and WASM UI checks pass; the server release test target compiles.
- Focused release tests pass for transactional view issuance, corrupt/durable uploads, atomic batch
  reservations and recovery, publication acknowledgement, all-layer read leasing, strict binary
  frames, byte admission, stream retirement and namespace uniqueness, scheduler authority, socket
  depth requests, and WebGPU bindings.
- A consolidated server run exposed and led to fixing an internal-directory recovery bug: the
  model registry can no longer be synthesized as a lost job. Fixture-dependent failures from the
  intentionally absent `test-data` directory were not misclassified as product regressions.
- Final source review tightened analysis source-revision admission and made composed scene leases
  cover every layer through final presentation.
- `cargo fmt --all -- --check`, `git diff --check`, and the module-size gate pass.

## Round 3 findings and verification

Fresh parallel audit completed after Round 2. Exact evidence and remediation are retained here.

### UI ownership and deferred work

- [x] **R3-U1 — Conflict owners fail closed.** A declined republish leaves the old owner visibly
  cached but explicitly conflicted/read-only; no request can use a route whose current catalogue
  authority differs from its complete owner authority.
- [x] **R3-U2 — Deferred work retains its owner.** Socket callbacks, browser render completions,
  timers, and movie preview capture an owner-scoped handle/cancellation token; they never resolve
  the current store after completion or compare store-local generations across owners.
- [x] **R3-U3 — Pending analysis view is publication-pinned.** Pending image state carries full
  authority, is consumed only after exact activation, and is cleared on failure/conflict.
- [x] **R3-U4 — One descriptor-authority contract.** Dataset descriptors validate dataset,
  publication, source revision, and source identity at every cache and presentation boundary.

### Server transactions, recovery, and publication

- [x] **R3-J1 — Commit-before-swap job projections.** A single transaction constructs and durably
  commits the next projection before swapping memory/notifying, with an explicit post-commit
  reconciliation outcome; direct summary mutation is unavailable.
- [x] **R3-J2 — Cancellation-safe batch coordinator.** An owned coordinator, not the HTTP future,
  drives admission claims, reservations, journal, child creation, and rollback/commit; incomplete
  journals are reconciled while the server remains live.
- [x] **R3-J3 — Durable clear state machine.** Single and bulk clear share Prepared, Tombstoned,
  Retired, and Purged phases spanning audit DB, memory, and filesystem with recovery and fsync.
- [x] **R3-J4 — Credential-version session transaction.** Session insertion revalidates enabled
  state and the verified credential revision in one SQLite transaction; password update and
  revocation are atomic, including guest/passwordless issuance.
- [x] **R3-J5 — Logout cannot leak a view capability.** Replacement anonymous view sessions are
  either returned with their cookie or not allocated at all.
- [x] **R3-J6 — Publication requires a proof.** Job/root/destination/name/conflict/discovered
  identity/revision are bound in a typed proof; empty, ambiguous, unauthorized, and mismatched
  publication cannot be acknowledged.
- [x] **R3-J7 — Unified publication invalidation.** Targeted and full publication retire sessions,
  features, annotations, prepared scenes, and root caches through one authority transition.
- [x] **R3-J8 — Corrupt intents use normal failure cleanup.** Corrupt publication intent is
  quarantined then handled by the durable failure/cleanup coordinator, never by direct state
  assignment with ignored persistence errors.
- [x] **R3-J9 — Upload lifecycle and lease reconciliation.** Orphan sessions and malformed/stale
  leases are quarantined/reaped against durable active jobs; deletion is rename-and-purge and
  failed lease removal is not ignored.

### Rendering, caching, and binary contracts

- [x] **R3-R1 — Label-content authority.** Raw label requests/cache keys bind dataset publication,
  source revision, label identity and content revision; the server holds a read lease and validates
  that authority before IO and response.
- [x] **R3-R2 — Authority-bearing plan requests.** Scene/source plan requests carry and lease the
  primary plus every layer authority; response verification and `SourcePlanLayerKey` include each
  publication.
- [x] **R3-R3 — Volume scenes pin every layer.** Installed scenes carry ordered complete layer
  authorities and validate them at installation, admission, and final presentation.
- [x] **R3-R4 — Per-document render-client authority.** Reused view cookies cannot make browser
  tabs collide: scheduling and retirement include server-issued document/client identity plus
  workspace and pane.
- [x] **R3-R5 — Bounded allocation-free label decode validation.** Label dimensions/payload are
  checked before allocation, decoding does not re-encode, and tile-specific pixel bounds apply.
- [x] **R3-R6 — Retirement cancels admitted work.** A retained batch lease/epoch treats absent or
  retired authority as superseded and keeps tombstones until admitted work releases.
- [x] **R3-R7 — Bounded label texture identity.** Per-tile keys use an owner-scoped texture
  generation rather than duplicating selected/hovered ID vectors across every tile.
- [x] **R3-R8 — Strict camera binary reserved fields.** Booleans accept only 0/1 and reserved bytes
  must be zero, with mutation tests.

### Round 3 verification record

- Native release checks pass for protocol, server binaries/library, and UI; the WASM UI release
  check passes.
- Focused release tests pass for full descriptor authority, strict render-wire decoding,
  render-client request serialization, auth transactions (6), upload lifecycle (5), scheduler
  retirement, publication, and the changed job recovery/clear paths.
- Job projection changes now commit before memory swap; batch work is owned outside request
  cancellation; clearing, publication, invalidation, and upload recovery use durable coordinators.
- UI owners fail closed on publication conflicts and all deferred render/movie/timer work is
  owner-qualified. Analysis handoff and descriptors preserve complete source authority.
- Label tiles, plans, and volume scenes pin every source publication through final presentation;
  per-document render identities prevent shared-cookie tab collisions; binary decode and texture
  identities are bounded.
- `cargo fmt --all -- --check`, `git diff --check`, and the production module-size gate pass.

## Final post-fix audit

The confirmation audit found the following bypasses. Each reopens its parent invariant until
fixed and reverified.

- [x] **F-U1 — Owner-qualified frame decode.** Async image-bitmap decode/bookkeeping retains the
  originating render/measurement stores and only presents to the still-active exact owner.
- [x] **F-U2 — Owner-qualified clipboard completion.** Copy/paste awaits retain workspace identity;
  paste cannot mutate a newly active tab and status cannot leak across owners.
- [x] **F-U3 — Conflict recovery transition.** Exact catalogue authority can transition a cached
  conflicted owner back to Current with a fresh request scope and transport/bootstrap.
- [x] **F-J1 — Upload admission/delete exclusion.** Lease admission revalidates manifest, data,
  and session identity after lock acquisition and cannot recreate a renamed session directory.
- [x] **F-J2 — Atomic guest mutation/revocation.** Guest credential/permission update and existing
  session revocation commit in one SQLite transaction.
- [x] **F-J3 — Corrupt clear intent isolation.** A torn/malformed clear intent is quarantined and
  cannot abort recovery of every job.
- [x] **F-J4 — Journal-before-reservation batch admission.** Preparing state durably records planned
  reservations before any reservation is acquired, so panic/live recovery can release them.
- [x] **F-R1 — Canonical label authority construction.** UI uses the pinned canonical dataset ID,
  never a legacy route name cast to `CanonicalDatasetId`.
- [x] **F-R2 — Lease-before-label validation.** The server acquires the dataset lease before
  resolving and validating publication/label content, closing the TOCTOU window.
- [x] **F-R3 — Captured render-client retirement.** Stream owners retain `RenderClientId`; delayed
  cleanup retires the namespace that created the stream, not the current global client.

### Final confirmation verification record

- Late bitmap and clipboard completions retain exact owner stores/identity; conflicted owners have
  an explicit exact-authority recovery transition with a fresh request scope.
- Upload lease admission revalidates after locking; guest mutation/revocation is transactional;
  corrupt clear intents are isolated; durable batch journals precede every reservation.
- Label requests use pinned canonical identity with lease-before-validation ordering; stream fetch
  and retirement use the client identity captured by the owner. `BatchLease` now references the
  scheduler that admitted it rather than a global singleton.
- Focused release regression tests pass for each server crash/race fix and all seven source chunk
  scheduler tests; native protocol/server/UI and WASM UI release checks pass.
- The final narrow proof review found and fixed two last bypasses: quarantined clear intents are
  scanned only as canonical active records, and persistent dataset owners remain the authority for
  render-client identity across same-origin reconnects. Two-pass recovery and reconnect/scheduler
  checks cover these paths.
- All three final reviewers report no remaining actionable bypass in their assigned invariants.
  Final native and WASM release checks, server test-target compilation, actionable Clippy gate,
  formatting, and diff hygiene pass.
