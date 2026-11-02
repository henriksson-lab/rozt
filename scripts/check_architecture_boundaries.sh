#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

status=0
design_limit="${MODULE_DESIGN_LIMIT:-2500}"

# Wire DTO identity must not depend on Cargo feature unification. The protocol owns these types;
# label-map implementations may only appear in explicit adapters in implementation crates.
if rg -n 'ngff[-_]label[-_]map|cfg\([^)]*feature[[:space:]]*=[[:space:]]*"label-map-types"' \
    crates/newvolim-protocol/src crates/newvolim-protocol/Cargo.toml >/dev/null; then
    echo 'protocol label DTOs must be implementation- and feature-independent' >&2
    status=1
fi

# Crate roots must be ordinary module/composition roots. Hiding the implementation in an
# `include!` file defeats rust-analyzer ownership, semantic refactoring, and boundary audits.
while IFS=: read -r source line content; do
    printf '%s:%s: production crate-root include! is forbidden: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*include!\(' crates/*/src/lib.rs crates/*/src/main.rs 2>/dev/null || true)

while IFS= read -r -d '' source; do
    case "$source" in
        */tests.rs|*/tests/*) continue ;;
    esac
    if head -n 1 "$source" | grep -q '^// rust-refactor: test-only$'; then
        continue
    fi
    lines="$(wc -l < "$source")"
    if (( lines > design_limit )); then
        printf '%s: %d lines (architecture design limit %d)\n' \
            "$source" "$lines" "$design_limit" >&2
        status=1
    fi
done < <(find crates -type f -name '*.rs' -print0)

# Extracted production owners must declare their dependencies. Test modules may retain the
# conventional parent glob, but a top-level implementation glob recreates the flat namespace the
# modular refactor removed.
while IFS=: read -r source line content; do
    case "$source" in
        */tests.rs|*/tests/*) continue ;;
    esac
    test_start="$(rg -n -m1 '^#\[cfg\(test\)\]' "$source" | cut -d: -f1 || true)"
    if [[ -n "$test_start" ]] && (( line >= test_start )); then
        continue
    fi
    printf '%s:%s: production parent glob import is forbidden: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^(pub\([^)]*\)[[:space:]]+)?use super::\*;' crates -g '*.rs' || true)

# A parent module must not recreate a child facade with a glob re-export. Scan complete files and
# all Rust visibility spellings; limiting this to the prologue previously missed late re-exports.
while IFS=: read -r source line content; do
    case "$source" in
        */tests.rs|*/tests/*) continue ;;
    esac
    test_start="$(rg -n -m1 '^#\[cfg\(test\)\]' "$source" | cut -d: -f1 || true)"
    if [[ -n "$test_start" ]] && (( line >= test_start )); then
        continue
    fi
    printf '%s:%s: production child glob re-export is forbidden: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*pub(\([^)]*\))?[[:space:]]+use[[:space:]]+(self::|super::|crate::)[^;]*::\*;' crates -g '*.rs' || true)

# Session is the UI application composition owner. Feature, view, and service modules may call
# its application API, but may not grow new inherent implementation fragments of their own.
while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-ui/src/app/application/session/*) continue ;;
    esac
    printf '%s:%s: impl Session must live under app/application/session: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*impl[[:space:]]+Session([[:space:]]|\{)' \
    crates/newvolim-ui/src -g '*.rs' || true)

# Server crate roots compose services; they must not regain rendering implementation or process
# authorities. Those have one canonical owner so route adapters cannot create parallel caches,
# scopes, or request limits.
while IFS=: read -r source line content; do
    printf '%s:%s: server render implementation/authority has a canonical module owner: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n \
    '^(fn render_volume_frame|fn render_palace_native|static (MOVIE_THUMBNAIL_RENDER_LOCK|SCIENTIFIC_SESSION_STORE)|tokio::task_local!.*REQUEST_VIEW_SCOPE|const (MAX_FRAME_PIXELS|MAX_SOCKET_REQUEST_BYTES|MAX_ZARR_ASSET_BYTES))' \
    crates/newvolim-server/src/lib.rs || true)

while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-server/src/render/context.rs) continue ;;
    esac
    printf '%s:%s: render process authority must be declared in render/context.rs: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^(pub\(crate\)[[:space:]]+)?static[[:space:]]+(MOVIE_THUMBNAIL_RENDER_LOCK|SCIENTIFIC_SESSION_STORE)' \
    crates/newvolim-server/src -g '*.rs' || true)

while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-server/src/http/limits.rs) continue ;;
    esac
    printf '%s:%s: request limit must be declared in http/limits.rs: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^(pub\(crate\)[[:space:]]+)?const[[:space:]]+(MAX_FRAME_PIXELS|MAX_SOCKET_REQUEST_BYTES|MAX_ZARR_ASSET_BYTES)' \
    crates/newvolim-server/src -g '*.rs' || true)

# Job application services return typed domain errors. Transport types and reverse dependencies
# on route adapters would collapse the boundary back into the old handler grab-bag.
while IFS=: read -r source line content; do
    printf '%s:%s: jobs/application must not depend on HTTP or jobs/routes: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '(axum::|CanonicalApiError|jobs::routes|super::routes)' \
    crates/newvolim-server/src/jobs/application -g '*.rs' || true)

# Portable sibling modules consume canonical render owners, never the compatibility facade.
while IFS=: read -r source line content; do
    printf '%s:%s: portable sibling imports the routes compatibility facade: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n 'crate::routes' \
    crates/newvolim-portable/src/comparison_slice.rs \
    crates/newvolim-portable/src/overlay_gpu_tests.rs || true)

# Render admission and socket-session state are application owners. HTTP status/problem mapping
# belongs in render/routes.rs, alongside the other transport adaptation.
while IFS=: read -r source line content; do
    printf '%s:%s: render application state depends on HTTP transport: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '(axum::|CanonicalApiError|StatusCode)' \
    crates/newvolim-server/src/render/admission.rs \
    crates/newvolim-server/src/render/socket_state.rs || true)

while IFS=: read -r source line content; do
    printf '%s:%s: job route adapter contains application/storage orchestration: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '(begin_batch_admission|reserve_batch_outputs|commit_batch_admission|resolve_submission|pin_current_dataset_versions|JobBatchStore|staged_label_(levels|tile|plane_tile)|\.coordinator\(\)\.(clear_completed|clear_one))' \
    crates/newvolim-server/src/jobs/routes -g '*.rs' || true)

# HTTP job adapters receive operation-specific capabilities. Extracting the durable owner (even
# through a nominal route-state wrapper) or constructing the broad application store would let a
# read-only endpoint mutate unrelated job state by construction.
while IFS=: read -r source line content; do
    printf '%s:%s: job route exposes broad durable-store authority: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '(JobStoreRouteState|store::owner::JobStore|\bJobApplicationStore\b)' \
    crates/newvolim-server/src/jobs/routes -g '*.rs' || true)

# Control and preview bundles are application capabilities, not public bags of owners. Keeping
# these fields private makes it impossible for route modules to bypass their use-case functions.
if rg -n 'pub\(crate\)[[:space:]]+(jobs:[[:space:]]*JobStore|features:[[:space:]]*FeatureStore|auth:[[:space:]]*AuthStore)' \
    crates/newvolim-server/src/jobs/application/context.rs >/dev/null; then
    echo 'job control/preview contexts must not expose raw store authority' >&2
    status=1
fi

# AuthStore is the authentication composition root, not an injectable service. Production
# consumers receive only AccountStore, AuthenticationService, ViewSessionStore, AuditEventStore,
# or JobClearStore, so unrelated authority cannot be recovered from a route/application context.
while IFS=: read -r source line content; do
    printf '%s:%s: production consumer receives broad AuthStore authority: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '\bAuthStore\b' crates/newvolim-server/src -g '*.rs' \
    -g '!auth_store.rs' -g '!app_state.rs' -g '!bootstrap.rs' -g '!tests.rs' || true)

# AppState owns the composition root, but none of the route-state declarations below it may do so.
if sed -n '/pub(super) struct CatalogRouteState/,$p' crates/newvolim-server/src/app_state.rs \
    | rg -n '\bAuthStore\b' >/dev/null; then
    echo 'route state must receive a narrow authentication capability, not AuthStore' >&2
    status=1
fi

# Catalog readers receive the immutable query capability. Reconstructing the former borrowed
# access bag in consumers, or exposing snapshot installation through CatalogQuery, would restore
# mutation authority and dependency drift to query paths.
if rg -n 'CatalogAccess::new|struct CatalogAccess[[:space:]]' \
    crates/newvolim-server/src -g '*.rs' >/dev/null; then
    echo 'catalog access must be composed once as CatalogQuery' >&2
    status=1
fi
if rg -n 'fn[[:space:]]+(install|publish|rescan|invalidate)' \
    crates/newvolim-server/src/catalog/service.rs >/dev/null; then
    echo 'CatalogQuery must remain immutable and cannot expose publication commands' >&2
    status=1
fi
for source in \
    crates/newvolim-server/src/dataset/context.rs \
    crates/newvolim-server/src/jobs/application/context.rs \
    crates/newvolim-server/src/render/admission.rs \
    crates/newvolim-server/src/sam/application/context.rs \
    crates/newvolim-server/src/vessel_tracing/mod.rs; do
    if rg -n '\b(CatalogSnapshotStore|CatalogScanCoordinator|RegistryConfig)\b' "$source" >/dev/null; then
        echo "$source: query consumer must receive CatalogQuery, not catalog infrastructure" >&2
        status=1
    fi
done

# HTTP is the sole cookie/header adapter. Keeping transport names and HeaderMap out of the core
# prevents persistence/authentication changes from silently changing wire behavior.
if rg -n '(HeaderMap|COOKIE_NAME|CSRF_HEADER_NAME)' \
    crates/newvolim-server/src/auth_store.rs >/dev/null; then
    echo 'authentication core must not parse or format HTTP cookies/headers' >&2
    status=1
fi

while IFS=: read -r source line content; do
    printf '%s:%s: launch-draft route contains blocking/storage orchestration: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '(bounded_storage|JobBatchStore|pin_current_dataset_versions)' \
    crates/newvolim-server/src/jobs/routes/drafts.rs || true)

while IFS=: read -r source line content; do
    printf '%s:%s: upload route contains blocking/durable-store orchestration: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '(bounded_storage|UploadStore|\.uploads\.(create|status|append|complete|remove))' \
    crates/newvolim-server/src/jobs/routes/uploads.rs || true)

# SAM application/domain owners are transport independent. Axum extractors, HTTP statuses, and
# the route adapter must remain at the boundary rather than becoming hidden application inputs.
while IFS=: read -r source line content; do
    printf '%s:%s: SAM application owner depends on HTTP/routes transport: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*use .*\b(axum|CanonicalApiError|StatusCode|sam::routes|super::routes)\b' \
    crates/newvolim-server/src/sam/application crates/newvolim-server/src/sam/{geometry,mask_codec}.rs \
    -g '*.rs' || true)

# Sparse-mask decoding/correction and prompt geometry each have one canonical owner.
while IFS=: read -r source line content; do
    printf '%s:%s: SAM mask/geometry algorithm leaked into route adapter: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^fn (apply_sam_corrections|decode_sam_rle|encode_binary_runs|sam_side_mask_as_xy_slices|sam_mask_digest|sam_correction_counts|sam_prompt_bounds|sam_prompts_have_seed|merge_bounds|ellipse_boundary)' \
    crates/newvolim-server/src/sam/routes.rs || true)

# SAM routes are protocol adapters only. Dataset decoding, model/store access, publication, and
# lifecycle validation belong to the typed application services above.
while IFS=: read -r source line content; do
    printf '%s:%s: SAM route adapter contains application/storage work: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '(scoped_blocking|blockflow::|portable_(xy|plane)_crop|\.sam_masks|\.model_catalog|\.sessions|\.features|\.auth|fn (compute_sam_preview|apply_sam_image_recipe|require_propagation_dataset|sam_propagation_error))' \
    crates/newvolim-server/src/sam/routes.rs || true)

# Durable job records, the cross-process launch lock, and projection revision/snapshot state are
# one repository invariant. They must not return as loose JobStore fields or be accessed by field
# syntax from lifecycle/execution coordinators.
while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-server/src/jobs/repository/owner.rs) continue ;;
    esac
    printf '%s:%s: durable job repository state escaped JobRepository: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '(pub\([^)]*\)[[:space:]]+(root|jobs|launch_state_lock|notification_revision|notification_lock|projection_events|projection_snapshot):|self\.(root|jobs|launch_state_lock|notification_revision|notification_lock|projection_events|projection_snapshot)([^(_a-zA-Z0-9]|$))' \
    crates/newvolim-server/src/jobs/store -g '*.rs' || true)

# Execution is a collaborator selected by JobStore composition, never another scattered inherent
# JobStore implementation owner.
while IFS=: read -r source line content; do
    printf '%s:%s: execution behavior returned to a scattered JobStore impl: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*impl[[:space:]]+JobStore' \
    crates/newvolim-server/src/jobs/execution/service.rs || true)

# Recovery is likewise an explicit collaborator behind the JobStore composition boundary.
while IFS=: read -r source line content; do
    printf '%s:%s: recovery behavior returned to a scattered JobStore impl: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*impl[[:space:]]+JobStore' \
    crates/newvolim-server/src/jobs/recovery/service.rs || true)

# Cleanup/cancellation is one durable state-machine collaborator behind JobStore composition.
while IFS=: read -r source line content; do
    printf '%s:%s: cleanup behavior returned to a scattered JobStore impl: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*impl[[:space:]]+JobStore' \
    crates/newvolim-server/src/jobs/cleanup/service.rs || true)

# Portable rendering has one canonical implementation owner. The former `routes` forwarding
# facade is test-only while its historical invariant fixtures are redistributed by render owner;
# it must never return to the production crate graph or downstream callers.
if rg -n '^[[:space:]]*pub[[:space:]]+mod[[:space:]]+routes[[:space:]]*;' \
    crates/newvolim-portable/src/lib.rs >/dev/null; then
    echo 'portable routes forwarding facade returned to the production API' >&2
    status=1
fi
while IFS=: read -r source line content; do
    printf '%s:%s: workspace caller depends on removed portable routes facade: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n 'newvolim_portable::routes' crates \
    -g '*.rs' -g '!newvolim-portable/**' || true)
if [[ -e crates/newvolim-portable/src/routes/render \
    || -e crates/newvolim-portable/src/routes/render.rs ]]; then
    echo 'portable render implementation returned beneath the routes facade' >&2
    status=1
fi
if rg -n '^[[:space:]]*mod[[:space:]]+render[[:space:]]*;' \
    crates/newvolim-portable/src/routes/mod.rs >/dev/null; then
    echo 'portable routes facade owns render implementation again' >&2
    status=1
fi

# Portable render implementations depend on canonical model/algorithm siblings, never on the
# public `routes` facade or a catch-all `engine` dependency bag.
while IFS=: read -r source line content; do
    printf '%s:%s: portable render child depends on routes facade/engine: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '\b(crate|super(::super)*)::routes(::|[;{])|^[[:space:]]*use[[:space:]]+super::engine(::|[;{])' \
    crates/newvolim-portable/src/render -g '*.rs' || true)

# WGPU library code consumes validated in-memory packets. Source IO and diagnostic image/file
# encodings belong to the opt-in command-line edge and must not leak into reusable implementation.
if ! rg -n '^cli[[:space:]]*=[[:space:]]*\["dep:newvolim-io"\]' \
    crates/newvolim-wgpu-frame/Cargo.toml >/dev/null; then
    echo 'WGPU CLI must explicitly own its optional newvolim-io dependency' >&2
    status=1
fi
if ! rg -n '^newvolim-io[[:space:]]*=.*optional[[:space:]]*=[[:space:]]*true' \
    crates/newvolim-wgpu-frame/Cargo.toml >/dev/null; then
    echo 'WGPU dataset IO must remain optional for library consumers' >&2
    status=1
fi
if rg -n 'newvolim-wgpu-frame\?/source-(local|http|s3)' \
    crates/newvolim-portable/Cargo.toml >/dev/null; then
    echo 'portable source features must not activate WGPU CLI-only IO features' >&2
    status=1
fi
while IFS=: read -r source line content; do
    printf '%s:%s: CLI image/file encoding leaked into WGPU library implementation: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '\bencode_(pgm|ppm|pfm)\b|\b(std::fs|newvolim_io)\b' \
    crates/newvolim-wgpu-frame/src/lib.rs crates/newvolim-wgpu-frame/src/implementation \
    -g '*.rs' || true)

# The render owner is a private crate-root sibling. A direct child reaching above it is coupled to
# crate composition rather than its canonical render siblings.
while IFS=: read -r source line content; do
    printf '%s:%s: top-level portable render child imports above render owner: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*use[[:space:]]+super::super(::|[;{])' \
    crates/newvolim-portable/src/render/*.rs 2>/dev/null || true)

# LocalSession is an application coordinator, not an open extension point. Stable public adapters
# have exactly one canonical owner; domain algorithms live on owned state or explicit read-only
# contexts instead of growing new inherent implementation fragments.
while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-portable/src/session/orchestration.rs) continue ;;
    esac
    printf '%s:%s: impl LocalSession is outside its explicit orchestration owners: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*impl[[:space:]]+LocalSession([[:space:]]|\{)' \
    crates/newvolim-portable/src/session -g '*.rs' || true)

# ChunkRuntime is the single owner of decoded pixels, renderer pages, and the renderer context.
# Reintroducing any of these as sibling LocalSession fields would silently split invalidation and
# cache lifetimes again.
while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-portable/src/session/model/chunk_runtime.rs) continue ;;
    esac
    printf '%s:%s: chunk runtime field must be owned by model/chunk_runtime.rs: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*pub(\([^)]*\))?[[:space:]]+(pixels|packed_pages|portable_renderer):' \
    crates/newvolim-portable/src/session -g '*.rs' || true)

# LayerSceneState atomically owns scene entries and the source/timeline identities behind them.
# The former sibling fields must not return to LocalSession or another session-side owner.
while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-portable/src/session/model/layer_scene.rs) continue ;;
    esac
    printf '%s:%s: layer scene field must be owned by model/layer_scene.rs: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*pub(\([^)]*\))?[[:space:]]+(layer_sources|layer_datasets|scene_time|time_selection_policy|next_layer_id):' \
    crates/newvolim-portable/src/session -g '*.rs' || true)

# DatasetSourceState is the only owner of the opened root, parsed metadata, and matching voxel
# bounds. Splitting these fields makes coordinate transforms capable of observing mixed datasets.
while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-portable/src/session/model/dataset_source.rs) continue ;;
    esac
    printf '%s:%s: dataset source field must be owned by model/dataset_source.rs: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*pub\(super\)[[:space:]]+(dataset_root|metadata|voxel_shape_xyz):' \
    crates/newvolim-portable/src/session -g '*.rs' || true)

# AnnotationSceneState owns the authoritative scene annotation records and every derived index or
# renderer packet. These fields must not be split back across LocalSession orchestration modules.
while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-portable/src/session/model/annotation_scene.rs) continue ;;
    esac
    printf '%s:%s: annotation scene field must be owned by model/annotation_scene.rs: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*pub\(super\)[[:space:]]+(scene|next_annotation_id|landmark_annotation_ids|graph_volume_modes|source_annotation_ids|instance_annotation_owners|annotation_overlays|world_graph_annotations|portable_world_annotations|defer_portable_annotation_fusion|prepared_scene_overlay):' \
    crates/newvolim-portable/src/session -g '*.rs' || true)

# Protocol contracts have canonical module owners. Child modules import those siblings directly;
# the crate root is compatibility export surface only and must not become an internal dependency
# facade again.
if rg -n '^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?(struct|enum|union|trait|type|const|static|fn|impl|macro_rules!)[[:space:]!]' \
    crates/newvolim-protocol/src/lib.rs >/dev/null; then
    echo 'protocol crate root must remain a declaration-free explicit export surface' >&2
    status=1
fi

if rg -n '^[[:space:]]*pub(\([^)]*\))?[[:space:]]+use[[:space:]].*::\*;' \
    crates/newvolim-protocol/src/lib.rs >/dev/null; then
    echo 'protocol crate root must use explicit reviewed exports, not wildcard child facades' >&2
    status=1
fi

while IFS=: read -r source line content; do
    printf '%s:%s: protocol child imports a moved contract through crate root: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n 'crate::(Axis3|Xyz|Zyx|ApiProblem|NoParameters|QueryValueV1)|crate::\{[^}]*\b(Axis3|Xyz|Zyx|ApiProblem|NoParameters|QueryValueV1)\b' \
    crates/newvolim-protocol/src -g '*.rs' -g '!lib.rs' -g '!tests.rs' || true)

# Array decoding consumes only the provider-neutral bounded asset port. Source construction and
# provider registries may depend on array metadata parsers, but the array owner must never depend
# back on the source family.
while IFS=: read -r source line content; do
    printf '%s:%s: array owner depends on source/provider family: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '(crate|super)::source|crate::\{[^}]*source::' \
    crates/newvolim-io/src/array.rs crates/newvolim-io/src/array -g '*.rs' 2>/dev/null || true)

while IFS=: read -r source line content; do
    printf '%s:%s: low-level asset port depends on a higher I/O family: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '(crate|super)::(source|array|metadata)' \
    crates/newvolim-io/src/asset.rs || true)

# Raw V3 interpretation belongs to the array family and consumes only DatasetReadPort. Source
# modules construct/provider-wrap transports but may not own decoders or rebuild wildcard facades.
while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-io/src/array/raw_v3.rs) continue ;;
    esac
    printf '%s:%s: raw V3 decoder declaration is outside array/raw_v3.rs: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^(pub )?(struct|enum|fn) (RawV3U16Volume|RawV3U16VolumeError|read_v3_raw_u16_volume)\b' \
    crates/newvolim-io/src -g '*.rs' || true)

while IFS=: read -r source line content; do
    printf '%s:%s: newvolim-io wildcard facade hides canonical ownership: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*pub(\([^)]*\))?[[:space:]]+use[[:space:]].*::\*;' \
    crates/newvolim-io/src -g '*.rs' || true)

if rg -n '^[[:space:]]*impl[[:space:]]+DatasetRead(Source|Port)[[:space:]]+for[[:space:]]+DatasetSource\b' \
    crates/newvolim-io/src/source -g '*.rs' -g '!model.rs' >/dev/null; then
    echo 'DatasetSource transport delegation must remain owned by source/model.rs' >&2
    status=1
fi

while IFS=: read -r source line content; do
    printf '%s:%s: protocol contract must be declared in its canonical child module: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^pub (struct|enum) (Axis3|Xyz|Zyx|ApiProblem|NoParameters|QueryValueV1)\b' \
    crates/newvolim-protocol/src/lib.rs || true)

while IFS=: read -r source line content; do
    printf '%s:%s: protocol child imports a source/landmark contract through crate root: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n 'crate::(SourceIdentity|LayerSourceAuthority|LabelContentAuthority|LandmarkCoordinateSystem|LandmarkCoordinateSpace|LandmarkPosition|LandmarkData|LandmarkSurfacePickRequest|LandmarkSurfaceTarget|LandmarkSurfacePickResponse)|crate::\{[^}]*\b(SourceIdentity|LayerSourceAuthority|LabelContentAuthority|LandmarkCoordinateSystem|LandmarkCoordinateSpace|LandmarkPosition|LandmarkData|LandmarkSurfacePickRequest|LandmarkSurfaceTarget|LandmarkSurfacePickResponse)\b' \
    crates/newvolim-protocol/src -g '*.rs' -g '!lib.rs' -g '!tests.rs' || true)

while IFS=: read -r source line content; do
    printf '%s:%s: source/landmark contract must be declared in its canonical module: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^pub (struct|enum) (SourceIdentity|LayerSourceAuthority|LabelContentAuthority|LandmarkCoordinateSystem|LandmarkCoordinateSpace|LandmarkPosition|LandmarkData|LandmarkSurfacePickRequest|LandmarkSurfaceTarget|LandmarkSurfacePickResponse)\b' \
    crates/newvolim-protocol/src/lib.rs || true)

while IFS=: read -r source line content; do
    printf '%s:%s: protocol child imports a plane/render/object contract through crate root: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n 'crate::(OrthogonalPlane|PlaneFrame|PerPlane|SamPlane|SamRleMask|RenderClientId|RenderStreamId|RenderStreamRetireQuery|VolumeRenderIntent|ObjectsQuery|ObjectOverlayRequest|SelectedLabel3dRequest|SelectedLabel3dSelection|ObjectMarkersQuery|TrailOverlay|AnnotationLayerKind|AnnotationLayerCreateRequest|LineagePropertyValue)|crate::\{[^}]*\b(OrthogonalPlane|PlaneFrame|PerPlane|SamPlane|SamRleMask|RenderClientId|RenderStreamId|RenderStreamRetireQuery|VolumeRenderIntent|ObjectsQuery|ObjectOverlayRequest|SelectedLabel3dRequest|SelectedLabel3dSelection|ObjectMarkersQuery|TrailOverlay|AnnotationLayerKind|AnnotationLayerCreateRequest|LineagePropertyValue)\b' \
    crates/newvolim-protocol/src -g '*.rs' -g '!lib.rs' -g '!tests.rs' -g '!bin/*.rs' || true)

while IFS=: read -r source line content; do
    printf '%s:%s: plane/render/object contract must be declared in its canonical module: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^pub (struct|enum|type) (OrthogonalPlane|PlaneFrame|PerPlane|SamPlane|SamRleMask|RenderClientId|RenderStreamId|RenderStreamRetireQuery|VolumeRenderIntent|ObjectsQuery|ObjectOverlayRequest|SelectedLabel3dRequest|SelectedLabel3dSelection|ObjectMarkersQuery|TrailOverlay|AnnotationLayerKind|AnnotationLayerCreateRequest|LineagePropertyValue)\b' \
    crates/newvolim-protocol/src/lib.rs || true)

while IFS=: read -r source line content; do
    printf '%s:%s: protocol child imports label/job/gating contract through crate root: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n 'crate::label_map|crate::(GateDefinition|GateClause|TrackStat|TrackGate|FrameGate|RangeGate|PolygonGate|DatasetVersion|PinnedDatasetVersion|JobOutputConflictPolicy|JobLifecycleState|JobViewerLink)|crate::\{[^}]*\b(GateDefinition|GateClause|TrackStat|TrackGate|FrameGate|RangeGate|PolygonGate|DatasetVersion|PinnedDatasetVersion|JobOutputConflictPolicy|JobLifecycleState|JobViewerLink)\b' \
    crates/newvolim-protocol/src -g '*.rs' -g '!lib.rs' -g '!tests.rs' -g '!bin/*.rs' || true)

while IFS=: read -r source line content; do
    printf '%s:%s: label/job/gating contract must be declared in its canonical module: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^pub (struct|enum|type) (GateDefinition|GateClause|TrackStat|TrackGate|FrameGate|RangeGate|PolygonGate|DatasetVersion|PinnedDatasetVersion|JobOutputConflictPolicy|JobLifecycleState|JobViewerLink)\b' \
    crates/newvolim-protocol/src/lib.rs || true)

# Review cache locking and evaluated-gate token lifetime have one state owner. Feature APIs may
# compose that owner, but loose fields/direct lock access would recreate the former split authority.
while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-server/src/features/store/review_gate_store.rs) continue ;;
    esac
    printf '%s:%s: review/gate mutable state escaped ReviewGateStore: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '(reviews:[[:space:]]+Arc<Mutex|gates:[[:space:]]+Arc<Mutex|self\.(reviews|gates)\.lock\()' \
    crates/newvolim-server/src/features -g '*.rs' || true)

if rg -n '^impl JobStore' crates/newvolim-server/src/jobs/publication/embedded.rs \
    crates/newvolim-server/src/jobs/publication/output.rs >/dev/null; then
    echo 'publication state machines must remain collaborator-owned, not scattered JobStore impls' >&2
    status=1
fi

# Overlay rasterizers depend on explicit sibling owners. `overlay/mod.rs` is only the stable public
# export surface; importing values back through it recreates the former camera/raster SCC.
while IFS=: read -r source line content; do
    printf '%s:%s: overlay child imports through the parent facade: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n 'use super::\{|use super::(MAX_MARKER_RADIUS_PIXELS|MIN_MARKER_RADIUS_PIXELS|MarkerPoint|MarkerSegment|MarkerSet|MaskVolume|ProjectionCamera|splat_markers|splat_segments|raycast_masks|overlay_marker_set)' \
    crates/newvolim-render/src/overlay -g '*.rs' -g '!mod.rs' || true)

while IFS=: read -r source line content; do
    printf '%s:%s: overlay raster algorithm must be declared by its canonical owner: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^(pub )?fn (dot|normalize|camera_ray|mask_normal|mask_shade|mask_ray_hit|mask_screen_bounds|raycast_masks_with_volume_depth|raycast_masks|splat_markers|splat_segments|overlay_marker_set|prepare_scene_overlay_fragments|overlay_marker_set_with_volume_depth)\b' \
    crates/newvolim-render/src/overlay/mod.rs || true)

if rg -n 'use super::camera' crates/newvolim-render/src/overlay/math.rs >/dev/null; then
    echo 'overlay shared math must not depend on the camera owner' >&2
    status=1
fi

# Residency retains one temporary external compatibility export, never a second implementation.
if [ -e crates/newvolim-residency/src/points/mod.rs ] ||
    ! rg -n '^pub use newvolim_render::overlay::\*;' \
        crates/newvolim-residency/src/points.rs >/dev/null; then
    echo 'residency points compatibility must be one explicit render-overlay re-export' >&2
    status=1
fi
if rg -n '^(pub )?(struct|enum|fn) (MarkerPoint|MarkerSegment|MarkerSet|MaskVolume|ProjectionCamera|splat_markers|splat_segments|raycast_masks|overlay_marker_set)\b' \
    crates/newvolim-residency/src/points.rs >/dev/null; then
    echo 'residency must not regain render-owned overlay declarations' >&2
    status=1
fi

# The residency root is an external compatibility surface, not an internal dependency facade.
while IFS=: read -r source line content; do
    printf '%s:%s: residency child imports a contract through crate root: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n 'use crate::\{|crate::(PAGE_TABLE_CAPACITY|PAGE_TABLE_PROBES|MAX_ITERATIONS|ClientResidency|assemble_pages|rays_from_words|ChunkCache|ChunkRequest|StepOutcome)' \
    crates/newvolim-residency/src -g '*.rs' -g '!lib.rs' || true)

if rg -n '^pub const (PAGE_TABLE_CAPACITY|PAGE_TABLE_PROBES|MAX_ITERATIONS)\b' \
    crates/newvolim-residency/src/lib.rs >/dev/null; then
    echo 'residency limits must remain owned by limits.rs' >&2
    status=1
fi

# Transport route families depend inward on canonical core helpers and protocol/domain crates.
# Importing contracts or helpers back through `transport/mod.rs` recreates a root/child SCC and
# makes the declaration root an accidental internal prelude.
while IFS=: read -r source line content; do
    printf '%s:%s: UI transport child imports through the parent module root: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n 'use super::\{|use super::[A-Z]|use crate::transport::\{|use crate::transport::[A-Z]' \
    crates/newvolim-ui/src/transport -g '*.rs' || true)

while IFS=: read -r source line content; do
    printf '%s:%s: transport path encoding must remain owned by transport/core.rs: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?fn encode_path\b' \
    crates/newvolim-ui/src/transport -g '*.rs' -g '!core.rs' || true)

# JobStore is a composition root. All inherent methods live in its canonical owner file; durable
# repository and state-machine behavior belongs to collaborators.
while IFS=: read -r source line content; do
    printf '%s:%s: scattered JobStore impl outside canonical owner.rs: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*impl[[:space:]]+JobStore' \
    crates/newvolim-server/src/jobs/store -g '*.rs' -g '!owner.rs' || true)

# Server domain/service modules consume protocol contracts from their canonical crate; they must
# not become secondary protocol facades.
while IFS=: read -r source line content; do
    printf '%s:%s: server module proxy-reexports newvolim_protocol: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*pub(\([^)]*\))?[[:space:]]+use[[:space:]]+newvolim_protocol' \
    crates/newvolim-server/src -g '*.rs' || true)

if rg -n '^[[:space:]]*pub(\([^)]*\))?[[:space:]]+use[[:space:]]+(store::FeatureStore|object_io::trail_event_color)' \
    crates/newvolim-server/src/features/mod.rs >/dev/null; then
    echo 'feature consumers must import canonical child service owners directly' >&2
    status=1
fi

# FeatureStore is only the feature composition root. Label, segment-map, and tracking behavior
# belongs to typed borrowed services under their canonical owner families; no sibling module may
# grow another inherent FeatureStore surface.
while IFS=: read -r source line content; do
    printf '%s:%s: scattered FeatureStore impl outside canonical store.rs: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*impl[[:space:]]+FeatureStore' \
    crates/newvolim-server/src/features -g '*.rs' -g '!store.rs' || true)

for owner in \
    crates/newvolim-server/src/features/store/catalog.rs \
    crates/newvolim-server/src/features/store/labels/state.rs \
    crates/newvolim-server/src/features/store/labels/segment_map.rs \
    crates/newvolim-server/src/features/store/tracking/state.rs \
    crates/newvolim-server/src/features/store/query_store.rs; do
    if [[ ! -f "$owner" ]]; then
        echo "missing canonical feature owner: $owner" >&2
        status=1
    fi
done

# The crate root is an external composition/export surface, not an internal owner. Durable clock
# policy and endpoint-specific query types must remain with their service/contract owners so leaf
# modules cannot create a dependency back into `lib.rs`.
while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-server/src/clock.rs) continue ;;
    esac
    printf '%s:%s: unix_now_ms escaped the clock owner: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?fn unix_now_ms\b' \
    crates/newvolim-server/src -g '*.rs' || true)

if rg -n '^type (LabelValueQuery|RegionQuery|ThumbnailQuery|PlaneProfileQuery)\b' \
    crates/newvolim-server/src/lib.rs >/dev/null; then
    echo 'endpoint query contracts must not be redeclared by the server crate root' >&2
    status=1
fi

# UI application modules consume native cache/state owners directly. Compatibility files which
# merely re-export those owners recreate an app-root prelude and obscure dependency direction.
for facade in \
    crates/newvolim-ui/src/app/services/plane_cache.rs \
    crates/newvolim-ui/src/app/services/scene_mutation.rs; do
    if [[ -e "$facade" ]]; then
        echo "removed UI compatibility facade returned: $facade" >&2
        status=1
    fi
done

if rg -n 'use[[:space:]]+crate::transport::(\*|\{[[:space:]]*self[[:space:]]*,[[:space:]]*\*)' \
    crates/newvolim-ui/src/app -g '*.rs' >/dev/null; then
    echo 'UI implementation imports the transport root as a wildcard' >&2
    status=1
fi

if rg -n '^use[[:space:]]+crate::transport;|use[[:space:]]+crate::transport::\{[^}]*self[[:space:]]+as[[:space:]]+transport' \
    crates/newvolim-ui/src/app -g '*.rs' >/dev/null; then
    echo 'UI implementation aliases the transport root instead of naming its canonical owner' >&2
    status=1
fi

# Protocol DTOs name their protocol owner directly; transport callers name a concrete route family.
if rg -n 'use[[:space:]]+crate::transport::\{|crate::transport::[A-Z][A-Za-z0-9_]*' \
    crates/newvolim-ui/src -g '*.rs' >/dev/null; then
    echo 'UI implementation imports DTOs/helpers through the transport module root' >&2
    status=1
fi

if rg -n 'pub\(in crate::app\)[[:space:]]+use[[:space:]]+crate::tracking_state[[:space:]]+as[[:space:]]+state' \
    crates/newvolim-ui/src/app -g '*.rs' >/dev/null; then
    echo 'tracking state must be imported from its canonical crate owner' >&2
    status=1
fi

if rg -n '^[[:space:]]*pub(\([^)]*\))?[[:space:]]+use[[:space:]]+' \
    crates/newvolim-ui/src/transport/mod.rs >/dev/null; then
    echo 'transport/mod.rs must remain a declaration root, not a forwarding facade' >&2
    status=1
fi

if rg -n '(crate::)?transport::(route_target|route_path|websocket_target|RouteTarget|JsonRoute|decode_websocket_binary|decode_websocket_text|encode_websocket_binary|WebSocketBinaryDecode|WebSocketBinaryEncode)' \
    crates/newvolim-ui/src/app -g '*.rs' >/dev/null; then
    echo 'UI implementation imports typed transport primitives through transport root instead of transport/core.rs' >&2
    status=1
fi

if [[ -e crates/newvolim-ui/src/api.rs || -e crates/newvolim-ui/src/api ]]; then
    echo 'removed UI api compatibility namespace returned; use transport family owners' >&2
    status=1
fi

if rg -n 'crate::app::(feature_store|http_client|measurement_store|dataset_tab_session|request_authority|tracking_state|instance_overlays|proofread)(::|;)' \
    crates/newvolim-ui/src/app -g '*.rs' >/dev/null; then
    echo 'UI implementation imports a canonical child owner through the app.rs prelude' >&2
    status=1
fi

# `app.rs` is the WASM composition root, not an implementation owner or lexical prelude. Child
# modules name canonical owners explicitly; the sole public export is the mounted component.
if rg -n '^use[[:space:]]' crates/newvolim-ui/src/app.rs >/dev/null; then
    echo 'UI composition root must not regain private imports/prelude ownership' >&2
    status=1
fi

if rg -n '^pub[[:space:]]+use[[:space:]]' crates/newvolim-ui/src/app.rs \
    | rg -v '^.*:pub use view::app_component::App;$' >/dev/null; then
    echo 'UI composition root exposes more than the mounted App component' >&2
    status=1
fi

if rg -n '^pub\(in crate::app\)[[:space:]]+use[[:space:]]' \
    crates/newvolim-ui/src/app.rs >/dev/null; then
    echo 'UI composition root must not expose crate-private compatibility aliases' >&2
    status=1
fi

if rg -n '^(pub(\([^)]*\))?[[:space:]]+)?(struct|enum|trait|impl|fn|const|static)[[:space:]]' \
    crates/newvolim-ui/src/app.rs >/dev/null; then
    echo 'UI implementation returned to app.rs instead of a canonical owner' >&2
    status=1
fi

if rg -n '^use[[:space:]]+crate::app(::\{|::[A-Za-z_][A-Za-z0-9_]*;)' \
    crates/newvolim-ui/src/app -g '*.rs' >/dev/null; then
    echo 'UI child imports through the app.rs compatibility prelude' >&2
    status=1
fi

# Metadata dialogs are projections over the typed metadata controller. Keeping routes, task
# spawning, cancellation, and stale-response admission out of the view prevents modal lifecycle
# from becoming a second request authority.
if rg -n '(services::http_client|spawn_local|route_target::<|request_generation|accepts_connection)' \
    crates/newvolim-ui/src/app/view/metadata_components.rs >/dev/null; then
    echo 'metadata presentation regained transport or request-lifecycle ownership' >&2
    status=1
fi

# The tracking view renders controller projections and emits typed commands. Network execution
# and latest-only admission belong to the session tracking controllers; exporting CSV is a local
# browser action and intentionally remains in the view.
if rg -n '\b(get_route|post_route|patch_route|route_target|spawn_local|workspace_requests|RequestAuthority|AtomicU(32|64))\b' \
    crates/newvolim-ui/src/app/features/tracking/view.rs >/dev/null; then
    echo 'tracking presentation regained transport or request-lifecycle ownership' >&2
    status=1
fi

# The catalog page owns search/tree interaction only. Directory discovery, compatibility checks,
# launch drafts, and organizing mutations are admitted by the typed catalog session controller.
if rg -n '\b(get_route|post_route|put_route|patch_route|delete_route|route_target|spawn_local|accepts_connection|RequestAuthority)\b|request_generation' \
    crates/newvolim-ui/src/app/view/catalog_components.rs >/dev/null; then
    echo 'catalog presentation regained transport or request-lifecycle ownership' >&2
    status=1
fi

# Physical-surface controls render application projections and emit typed edits. The session
# controller owns route construction, abort authority, stale completion admission, and cache-safe
# volume refresh effects.
if rg -n '\b(get_route|post_route|put_route|patch_route|delete_route|route_target|spawn_local|workspace_requests|RequestAuthority)\b|request_generation' \
    crates/newvolim-ui/src/app/view/surface_controls.rs >/dev/null; then
    echo 'surface controls regained transport or request-lifecycle ownership' >&2
    status=1
fi

# Raw-plane views are canvas and annotation-geometry adapters. Planning, center-first transport,
# stream retirement, cancellation, cache pinning, and stale completion admission are owned by the
# shared raw-plane pipeline/controller so main and analysis panes cannot diverge.
if rg -n '\b(get_route|get_route_bytes|post_route|post_route_bytes|put_route|patch_route|delete_route|route_target|spawn_local|PaneRenderSession|CancellationToken|RequestToken)\b|services::http_client' \
    crates/newvolim-ui/src/app/view/raw_plane_components.rs \
    crates/newvolim-ui/src/app/view/raw_plane_surface.rs \
    crates/newvolim-ui/src/app/view/raw_plane_annotations.rs >/dev/null; then
    echo 'raw-plane presentation regained transport or request-lifecycle ownership' >&2
    status=1
fi

# Plate presentation owns grid, selection, miniature, and histogram rendering only. Common-feature
# discovery and progressive per-well statistics requests are admitted by the typed plate controller.
if rg -n '\b(get_route|post_route|put_route|patch_route|delete_route|route_target|spawn_local|accepts_connection|RequestAuthority|RequestTicket)\b|request_generation|services::http_client' \
    crates/newvolim-ui/src/app/features/plates/components.rs >/dev/null; then
    echo 'plate presentation regained transport or request-lifecycle ownership' >&2
    status=1
fi

# The analysis source inspector renders a controller projection and reuses the shared raw-plane
# pipeline. Source resolution, descriptor/feature transport, aborts, and stale admission belong to
# its typed controller, so changing the selected object cannot create a second request authority.
if rg -n '\b(get_route|post_route|put_route|patch_route|delete_route|route_target|spawn_local|accepts_connection|RequestAuthority|RequestTicket)\b|request_generation|services::http_client' \
    crates/newvolim-ui/src/app/features/analysis/inspector_components.rs >/dev/null; then
    echo 'analysis inspector presentation regained transport or request-lifecycle ownership' >&2
    status=1
fi

# Instance-overlay presentation is canvas geometry plus typed selection commands. Manifest and
# marker transport, abort ownership, stale admission, and cache publication stay in application
# controllers; the placement store owns their durable projection models below presentation.
if rg -n '\b(get_route|post_route|put_route|patch_route|delete_route|route_target|spawn_local|accepts_connection|RequestAuthority|RequestTicket)\b|request_generation|services::http_client' \
    crates/newvolim-ui/src/app/features/annotations/instance_overlays.rs >/dev/null; then
    echo 'instance-overlay presentation regained transport or request-lifecycle ownership' >&2
    status=1
fi

if rg -n 'features::annotations::instance_overlays' \
    crates/newvolim-ui/src/app/services/placement_store.rs >/dev/null; then
    echo 'placement state must not import instance-overlay models from presentation' >&2
    status=1
fi

# Job HTTP/upload lifecycles are application coordinators, even though their projections are used
# only by the Jobs page today. Keeping them below `features` prevents a page component from becoming
# the owner of upload, draft loading, or registration-channel request semantics.
if find crates/newvolim-ui/src/app/features/jobs -maxdepth 1 -name '*coordinator.rs' -print -quit \
    | rg . >/dev/null; then
    echo 'job request coordinators must remain under app/application/jobs' >&2
    status=1
fi

if rg -n 'features::jobs' crates/newvolim-ui/src/app/application/jobs -g '*.rs' >/dev/null; then
    echo 'job application coordinators must not depend on Jobs-page presentation' >&2
    status=1
fi

# These presentation adapters intentionally retain only browser-local asynchronous behavior:
# orthogonal cut throttling and user-selected File.text() reads. Network routes, request authority,
# and admission must not be added beside those timers/file readers.
if rg -n '\b(get_route|post_route|put_route|patch_route|delete_route|route_target|accepts_connection|RequestAuthority|RequestTicket)\b|request_generation|services::http_client' \
    crates/newvolim-ui/src/app/view/ortho_components.rs \
    crates/newvolim-ui/src/app/view/sidebar_annotations.rs \
    crates/newvolim-ui/src/app/features/annotations/placement.rs >/dev/null; then
    echo 'local timer/file presentation adapters regained network request ownership' >&2
    status=1
fi

# The Jobs page may spawn one browser-local batch loop over selected File objects, but every upload
# and submission operation in that loop is a typed application coordinator command.
if rg -n '\b(get_route|post_route|put_route|patch_route|delete_route|route_target|accepts_connection|RequestAuthority|RequestTicket)\b|request_generation|services::http_client' \
    crates/newvolim-ui/src/app/features/jobs/components.rs >/dev/null; then
    echo 'Jobs-page presentation regained HTTP request ownership' >&2
    status=1
fi

# Typed transport contracts support Axum substates; cohesive route families must not regain the
# full server authority after being migrated.
if rg -n 'State<AppState>' crates/newvolim-server/src --glob '*.rs' >/dev/null; then
    echo 'HTTP handlers must extract cohesive route/application state, never the AppState composition root' >&2
    status=1
fi
if rg -n 'State<AppState>' crates/newvolim-server/src/views/auth.rs \
    crates/newvolim-server/src/views/models.rs \
    crates/newvolim-server/src/views/saved_views.rs \
    crates/newvolim-server/src/views/annotation_snapshots.rs \
    crates/newvolim-server/src/catalog/routes.rs \
    crates/newvolim-server/src/catalog/directories.rs \
    crates/newvolim-server/src/catalog/move_transaction.rs \
    crates/newvolim-server/src/collections/routes.rs >/dev/null; then
    echo 'migrated route families must use their narrow substates, not AppState' >&2
    status=1
fi

# Dataset transports extract a resolver plus their feature/application capability. The server
# composition root must not leak back into an individual dataset route family.
if rg -n 'State<AppState>' crates/newvolim-server/src/dataset --glob '*.rs' >/dev/null; then
    echo 'dataset route handlers must use narrow dataset capabilities, not AppState' >&2
    status=1
fi

# Shell presentation state has one reactive owner. Session and feature code receives read-only
# projections and emits typed shell commands, so a new feature cannot bypass transition ownership
# by retaining a raw writer for status/error/notice/busy/layout state.
if rg -n 'pub\(in crate::app\)[[:space:]]+(layout_tick|status|error|notice|busy):[[:space:]]+RwSignal' \
    crates/newvolim-ui/src/app/application/session/mod.rs >/dev/null; then
    echo 'Session shell projections must remain read-only' >&2
    status=1
fi

if rg -n '(status|error|notice|busy|layout_revision):[[:space:]]+RwSignal' \
    crates/newvolim-ui/src/app/application/session/capabilities.rs >/dev/null; then
    echo 'session capabilities must emit shell commands, not own shell writers' >&2
    status=1
fi

if rg -n 'mod shell_effects|SessionShellEffects' \
    crates/newvolim-ui/src/app/application/session -g '*.rs' >/dev/null; then
    echo 'shell state must remain owned by SessionShellController' >&2
    status=1
fi

# Plate display mode is one domain value shared by request identity and the reactive store. A
# second request-only key recreates conversion drift between presentation and stale admission.
if rg -n '\bPlateDisplayKey\b' crates/newvolim-ui/src -g '*.rs' >/dev/null; then
    echo 'plate request identity must use the canonical PlateDisplayMode' >&2
    status=1
fi

while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-ui/src/plate_domain.rs) continue ;;
    esac
    printf '%s:%s: PlateDisplayMode escaped its domain owner: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*pub([^[:space:]]*)?[[:space:]]+enum[[:space:]]+PlateDisplayMode\b' \
    crates/newvolim-ui/src -g '*.rs' || true)

# DatasetAuthority already contains origin, source, publication, and source revision. Wrapping it
# in a one-field key plus an identity map creates two authorities for the same decoded cache.
if rg -n '\bDatasetResourceKey\b|current_by_authority' \
    crates/newvolim-ui/src/app -g '*.rs' >/dev/null; then
    echo 'decoded dataset resources must be keyed directly by DatasetAuthority' >&2
    status=1
fi

if rg -n 'fn[[:space:]]+(with_datasets|update_datasets|try_update_datasets)\b' \
    crates/newvolim-ui/src/app/application/session/resources.rs >/dev/null; then
    echo 'SessionResources must expose typed decoded-resource operations, not pool closures' >&2
    status=1
fi

# Tab caching, activation generations, and owner cancellation are one registry authority. Session
# consumers use typed projections/commands; arbitrary registry closures or owner handles would let
# them bypass publication reconciliation and workspace restoration.
if rg -n '\b(with_tabs|update_tabs)\b' crates/newvolim-ui/src/app -g '*.rs' >/dev/null; then
    echo 'session consumers must use typed tab-registry projections and commands' >&2
    status=1
fi

while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-ui/src/app/services/dataset_tab_session.rs) continue ;;
    esac
    printf '%s:%s: DatasetTabOwner escaped its registry owner: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '\bDatasetTabOwner\b' crates/newvolim-ui/src/app -g '*.rs' || true)

# Ordered annotation CRUD is an independently owned application workflow. Session keeps only
# UI-friendly delegators; transport, write-lane ordering, stale admission, peer refresh, and shell
# effects stay in the mutation controller rather than spreading across Session impl blocks.
if rg -n 'endpoints::Annotations(Add|Update|Delete|SaveTo|InstanceSources|Layers|RoiTables|LayerCreate|LayerDelete|StateReplace|SaveRoi|RoiImport|GeojsonImport|Renest|Detach)\b' \
    crates/newvolim-ui/src/app/application/session/annotations.rs \
    crates/newvolim-ui/src/app/application/session/instance_annotations.rs >/dev/null; then
    echo 'annotation CRUD transport must remain in AnnotationMutationController' >&2
    status=1
fi

if rg -n 'super::Session|use[[:space:]]+super::(\{|\*)' \
    crates/newvolim-ui/src/app/application/session/annotation_mutation_controller.rs >/dev/null; then
    echo 'AnnotationMutationController must not depend on the Session composition root' >&2
    status=1
fi

if rg --files crates/newvolim-ui/src/app/application/session \
    | rg '/annotations/.*legacy' >/dev/null; then
    echo 'temporary annotation mutation compatibility modules must not remain' >&2
    status=1
fi

# Segment-map synchronization has one revision-admission owner. Measurement views and Session
# keep only typed commands; route construction and peer refresh stay in SegmentMapController.
if rg -n 'endpoints::SegmentMap(Merge|Undo)\b|segment_map_target\(' \
    crates/newvolim-ui/src/app/application/session/measurements.rs >/dev/null; then
    echo 'segment-map transport must remain in SegmentMapController' >&2
    status=1
fi

if rg -n 'super::Session|use[[:space:]]+super::(\{|\*)' \
    crates/newvolim-ui/src/app/application/session/segment_map_controller.rs >/dev/null; then
    echo 'SegmentMapController must not depend on the Session composition root' >&2
    status=1
fi

# Tracking views emit typed commands. CSV construction, download transport and failure reporting
# stay behind TrackingPanelController rather than returning to the presentation component.
if rg -n 'download_bytes|track_id,t,elapsed_seconds,value|tracking_(series_)?target|\b(get|post|patch|delete)_route(_abortable)?\b' \
    crates/newvolim-ui/src/app/features/tracking/view.rs >/dev/null; then
    echo 'tracking view owns export or HTTP transport instead of emitting a typed command' >&2
    status=1
fi

# Durable review revisions and gate-to-review mutations have one request/admission owner.
if rg -n 'endpoints::(LabelsReviewEdit|ObjectsReviewEdit|ObjectGateEvaluate|ObjectReviewFromGate)\b|\b(object_review_target|label_review_target)\(' \
    crates/newvolim-ui/src/app/application/session/measurements.rs >/dev/null; then
    echo 'review synchronization transport must remain in ReviewController' >&2
    status=1
fi

if rg -n 'super::Session|use[[:space:]]+super::(\{|\*)' \
    crates/newvolim-ui/src/app/application/session/review_controller.rs >/dev/null; then
    echo 'ReviewController must not depend on the Session composition root' >&2
    status=1
fi

# Object-plane query generations and stale admission have one transport owner. Session computes
# optional tracking policy and emits typed feature effects only.
if rg -n '\bobjects_target\(|ObjectQueryStarted|object_query_generations\(' \
    crates/newvolim-ui/src/app/application/session/measurements.rs >/dev/null; then
    echo 'measurement object query lifecycle must remain in ObjectQueryController' >&2
    status=1
fi

if rg -n 'super::Session|use[[:space:]]+super::(\{|\*)' \
    crates/newvolim-ui/src/app/application/session/object_query_controller.rs >/dev/null; then
    echo 'ObjectQueryController must not depend on the Session composition root' >&2
    status=1
fi

# Label hover/context/region requests share one latest-only admission owner. Session receives
# typed inspection completions only for proofread and cross-feature coordination.
if rg -n '\blabel_value_target\(|endpoints::(LabelsReviewItem|DatasetRegions)\b|label_hover_generation\(' \
    crates/newvolim-ui/src/app/application/session/measurements.rs >/dev/null; then
    echo 'label inspection transport must remain in LabelInspectionController' >&2
    status=1
fi

if rg -n 'super::Session|use[[:space:]]+super::(\{|\*)' \
    crates/newvolim-ui/src/app/application/session/label_inspection_controller.rs >/dev/null; then
    echo 'LabelInspectionController must not depend on the Session composition root' >&2
    status=1
fi

if rg -n '^(struct (ClipboardViewPosition|CachedVolumeFrame|VolumeRequestStart|VolumeInteractionTelemetry|VolumeInteractionProfile|DatasetResourceKey)|enum VolumeFramePresentation|async fn (write_browser_clipboard|read_view_position_text|dispatch_on_gpu)|fn (write_legacy_browser_clipboard|install_shader|projected_annotations_from_words|should_present_server_volume_frame|unrenderable_text))\b' \
    crates/newvolim-ui/src/app.rs >/dev/null; then
    echo 'browser/render/resource implementation must not return to the UI composition root' >&2
    status=1
fi

while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-ui/src/app/services/chunk_transport.rs) continue ;;
    esac
    printf '%s:%s: shared chunk transport escaped its canonical service: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*(pub\([^)]*\)[[:space:]]+)?async fn (fetch_chunks|fetch_chunk_requests)\b' \
    crates/newvolim-ui/src/app -g '*.rs' || true)

if rg -n '^fn (save_pane_preset|save_gate|load_gate)\b' crates/newvolim-ui/src/app.rs >/dev/null; then
    echo 'pane/gate persistence codecs must not return to the UI composition root' >&2
    status=1
fi

if rg -n '^(const (MIN_VOLUME_ZOOM|INTERACTION_SETTLE_MS|INTERACTION_TARGET_MS|INTERACTION_SCALE_RANGE|INTERACTION_SCALE_BUCKETS)|fn (rotate_xyz|saved_analysis_split_ratio|saved_grid_split_ratio|default_sam_label_schema|scaled_preview_size|nearest_interaction_scale_bucket|interaction_settle_delay_ms|fit_size_to_aspect))\b' \
    crates/newvolim-ui/src/app.rs >/dev/null; then
    echo 'camera, presentation, segmentation, and render policy must not return to app.rs' >&2
    status=1
fi

if rg -n '^impl AnnotationTool\b' crates/newvolim-ui/src/app.rs >/dev/null; then
    echo 'tool capability behavior belongs to ui_capabilities, not app.rs' >&2
    status=1
fi

# Catalog summaries and process-wide session publication each have one lower-level owner. Keeping
# these below AppState/routes prevents the former app-state/metadata and service/session cycles.
while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-server/src/catalog/metadata_summary.rs) continue ;;
    esac
    printf '%s:%s: metadata_key_summaries escaped its catalog owner: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?fn metadata_key_summaries\b' \
    crates/newvolim-server/src -g '*.rs' || true)

if rg -n 'server_services' crates/newvolim-server/src/session_store.rs >/dev/null; then
    echo 'SessionStore must not depend on route/service adapters' >&2
    status=1
fi

if rg -n 'SessionStore|SCIENTIFIC_SESSION_STORE' \
    crates/newvolim-server/src/render/context.rs >/dev/null; then
    echo 'render request context must not own the scientific session registry' >&2
    status=1
fi

# The portable session root is a composition/export boundary. Dataset opening, chunk IO, cache,
# annotation persistence, and session state have canonical child owners; importing the parent as
# a prelude recreates a cycle and makes cache/source identity changes impossible to audit.
if [[ $(wc -l < crates/newvolim-portable/src/session/mod.rs) -gt 250 ]]; then
    echo 'portable session root grew beyond its composition/export responsibility' >&2
    status=1
fi

if rg -n 'use[[:space:]]+super::super::(\*|\{)' \
    crates/newvolim-portable/src/session/{model,open,chunks,annotations,cache} -g '*.rs' \
    -g '!tests.rs' >/dev/null; then
    echo 'portable session child imports its parent as a prelude' >&2
    status=1
fi

if rg -n '^(pub(\([^)]*\))?[[:space:]]+)?(struct|enum|fn)[[:space:]]+(SessionError|LayerDataset|LocalArrayFetcher|LocalOmeZarrSource|image_layer_for_dataset|portable_axis_aligned_transform)\b' \
    crates/newvolim-portable/src/session/mod.rs >/dev/null; then
    echo 'portable session implementation escaped its canonical child owner' >&2
    status=1
fi

# Catalog routes adapt transactions; domain transactions must never call back through route
# services. Stateful job compatibility orchestration similarly sits above admission and the pure
# compatibility evaluator instead of making those two lower owners mutually dependent.
if rg -n 'catalog::routes' \
    crates/newvolim-server/src/catalog/directories.rs \
    crates/newvolim-server/src/catalog/move_transaction.rs >/dev/null; then
    echo 'catalog transactions must not depend on route adapters' >&2
    status=1
fi

if rg -n 'jobs::admission' \
    crates/newvolim-server/src/jobs/application/compatibility.rs >/dev/null; then
    echo 'pure compatibility evaluation must not depend on job admission' >&2
    status=1
fi

while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-server/src/jobs/application/resolution.rs) continue ;;
    esac
    printf '%s:%s: resolve_compatibility escaped its orchestration owner: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*pub\(crate\)[[:space:]]+async fn resolve_compatibility\b' \
    crates/newvolim-server/src/jobs -g '*.rs' || true)

# Durable job IO and repository records have canonical lower owners. Reintroducing either in the
# store root recreates the high-fanout parent/child cycle that previously coupled every job plugin
# to persistence and recovery internals.
while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-server/src/jobs/store/persistence.rs) continue ;;
    esac
    printf '%s:%s: durable job IO escaped persistence.rs: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?fn[[:space:]]+(now_ms|persist_summary|write_json_atomic|sync_directory|remove_file_durable|validate_store_id|append_jsonl|append_text|read_json|read_log_slice)\b' \
    crates/newvolim-server/src/jobs/store -g '*.rs' || true)

if rg -n '^(struct|enum)[[:space:]]+(PersistedLaunchDraft|PersistedJobBatch|BatchCancellationIntent|BatchAdmissionState|StoredJob)\b' \
    crates/newvolim-server/src/jobs/store/mod.rs >/dev/null; then
    echo 'job repository records must remain in store/repository_model.rs' >&2
    status=1
fi

if rg -n '^(pub(\([^)]*\))?[[:space:]]+)?(struct|enum)[[:space:]]+(DatasetPublication|DatasetPublicationPhase|ResolvedJobInput|ResolvedSeparateOutput|OwnedArtifactInventory|OwnedArtifact|DurableClearIntent)\b' \
    crates/newvolim-server/src/jobs/store/mod.rs >/dev/null; then
    echo 'shared job records must remain in store/model.rs' >&2
    status=1
fi

if rg -n '^(pub(\([^)]*\))?[[:space:]]+)?(struct|enum)[[:space:]]+(JobDefinitionDescriptor|MutationContract|JobRetryPolicy|JobPreviewPolicy|SeparateOutputStaging|SubmissionPolicy|OutputReservationGuard|DurableOutputReservation|UploadLeaseGuard)\b' \
    crates/newvolim-server/src/jobs/store/mod.rs >/dev/null; then
    echo 'definition and output-ownership types must remain in their canonical lower owners' >&2
    status=1
fi

if rg -n '^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?fn[[:space:]]+(acquire_upload_lease|release_upload_lease|create_durable_reservation|durable_reservation_path)\b' \
    crates/newvolim-server/src/jobs/store/mod.rs >/dev/null; then
    echo 'upload leases and output reservations must not return to the job-store root' >&2
    status=1
fi

if rg -n 'crate::jobs::store::definition_registry::(DEFINITION_REGISTRY|definition_descriptor)' \
    crates/newvolim-server/src/jobs -g '*.rs' >/dev/null; then
    echo 'job consumers must use the one-way store composition authority' >&2
    status=1
fi

# Compute backends and runner adapters have one physical owner each. Keeping their implementations
# out of the registry/composition roots prevents the old mixed files from silently growing back.
if rg -n '^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?struct[[:space:]]+LocalProcessBackend\b' \
    crates/newvolim-server/src/batch_backend.rs \
    crates/newvolim-server/src/batch_backend/slurm.rs >/dev/null; then
    echo 'local process backend escaped batch_backend/local.rs' >&2
    status=1
fi

if rg -n '^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?struct[[:space:]]+(SlurmBackend|SlurmBackendConfig)\b' \
    crates/newvolim-server/src/batch_backend.rs \
    crates/newvolim-server/src/batch_backend/local.rs >/dev/null; then
    echo 'Slurm backend escaped batch_backend/slurm.rs' >&2
    status=1
fi

if rg -n '^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?(async[[:space:]]+)?fn[[:space:]]+(run_external_model|validate_runner_artifact|validate_model_artifact|run_label_measurement|run_pyramid_job|compute_collection_embedding|read_table_f64|read_table_u64)\b' \
    crates/newvolim-server/src/jobs/runner/mod.rs \
    crates/newvolim-server/src/jobs/runner/collection.rs >/dev/null; then
    echo 'specialized runner implementation returned to a runner composition/assembly root' >&2
    status=1
fi

if rg -n '^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?fn[[:space:]]+(viewer_links|legacy_string|legacy_u64|legacy_dataset|decode_legacy_result|legacy_viewer_links|decode_legacy_execution_event|payload_schema|model_artifact|compiled_in_server_artifact|memory_permits)\b' \
    crates/newvolim-server/src/jobs/store/mod.rs >/dev/null; then
    echo 'legacy, artifact identity, and store policy helpers must remain in canonical owners' >&2
    status=1
fi

if rg -n '^(const[[:space:]]+(MANIFEST_SCHEMA_VERSION|LAUNCH_DRAFT_LIFETIME_MS|OUTPUT_OWNER_FILE)|pub\(crate\)[[:space:]]+enum[[:space:]]+DatasetLeaseGuard)\b' \
    crates/newvolim-server/src/jobs/store/mod.rs >/dev/null; then
    echo 'durable store constants and dataset lease guards must not return to store/mod.rs' >&2
    status=1
fi

# Cleanup is a coordinator over narrow durable/backend/publication capabilities. Depending on the
# concrete store here recreates the store <-> cleanup cycle and exposes unrelated job authorities.
if rg -n '\bJobStore\b' \
    crates/newvolim-server/src/jobs/cleanup/service.rs >/dev/null; then
    echo 'job cleanup coordination must depend on CleanupPort, not the concrete JobStore' >&2
    status=1
fi

while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-server/src/jobs/cleanup/port.rs) continue ;;
    esac
    printf '%s:%s: CleanupPort escaped its canonical lower owner: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*(pub\([^)]*\)[[:space:]]+)?trait[[:space:]]+CleanupPort\b' \
    crates/newvolim-server/src/jobs -g '*.rs' || true)

# Restart reconciliation owns durable recovery policy but receives only the capabilities needed to
# rebuild it. A concrete-store dependency here makes recovery and JobStore mutually authoritative.
if rg -n '\bJobStore\b' \
    crates/newvolim-server/src/jobs/recovery/service.rs >/dev/null; then
    echo 'job recovery must depend on RecoveryPort, not the concrete JobStore' >&2
    status=1
fi

while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-server/src/jobs/recovery/port.rs) continue ;;
    esac
    printf '%s:%s: RecoveryPort escaped its canonical lower owner: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*(pub\([^)]*\)[[:space:]]+)?trait[[:space:]]+RecoveryPort\b' \
    crates/newvolim-server/src/jobs -g '*.rs' || true)

# Scene/API projections and immutable dataset fingerprints are lower data authorities. Session and
# catalog code must not import either behavior from route modules, which closes the annotation /
# session / dataset-scene / app-state cycle.
while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-server/src/scene_projection.rs) continue ;;
    esac
    printf '%s:%s: scene_settings escaped its projection owner: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*(pub\([^)]*\)[[:space:]]+)?fn[[:space:]]+scene_settings\b' \
    crates/newvolim-server/src -g '*.rs' || true)

while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-server/src/dataset_revision.rs) continue ;;
    esac
    printf '%s:%s: zarr_metadata_revision escaped its identity owner: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*(pub\([^)]*\)[[:space:]]+)?fn[[:space:]]+zarr_metadata_revision\b' \
    crates/newvolim-server/src -g '*.rs' || true)

if rg -n 'crate::(dataset::scene|views::(auth|models|saved_views|annotation_snapshots))' \
    crates/newvolim-server/src/session_store.rs >/dev/null; then
    echo 'SessionStore must not depend on dataset or view route adapters' >&2
    status=1
fi

# NGFF node facts/name validation and catalog metadata summaries are data owners below discovery.
# Lifecycle snapshot persistence may consume those owners but must not call back through discovery.
if rg -n 'catalog::discovery' \
    crates/newvolim-server/src/catalog/model.rs \
    crates/newvolim-server/src/catalog/lifecycle/snapshot.rs >/dev/null; then
    echo 'catalog model and snapshot persistence must not depend on discovery orchestration' >&2
    status=1
fi

if rg -n 'dataset::metadata' \
    crates/newvolim-server/src/catalog/discovery.rs >/dev/null; then
    echo 'catalog discovery must consume lower metadata summaries, not dataset routes' >&2
    status=1
fi

while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-server/src/catalog/model.rs) continue ;;
    esac
    printf '%s:%s: NGFF classification helper escaped catalog/model.rs: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*(pub\([^)]*\)[[:space:]]+)?fn[[:space:]]+(read_group_facts|facts_declare_multiscales|facts_declare_overlay|facts_overlay_source|is_dataset_name)\b' \
    crates/newvolim-server/src -g '*.rs' || true)

while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-server/src/catalog/metadata_summary.rs) continue ;;
    esac
    printf '%s:%s: catalog_metadata escaped catalog metadata owner: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*(pub\([^)]*\)[[:space:]]+)?fn[[:space:]]+catalog_metadata\b' \
    crates/newvolim-server/src -g '*.rs' || true)

# Physical placement conversion belongs below both session state and HTTP dataset routes. A route
# helper imported by SessionStore reconnects AppState, annotation/session, and route composition.
if rg -n 'dataset::image_group' \
    crates/newvolim-server/src/session_store.rs >/dev/null; then
    echo 'SessionStore must not depend on dataset image-group routes' >&2
    status=1
fi

while IFS=: read -r source line content; do
    case "$source" in
        crates/newvolim-server/src/image_placement.rs) continue ;;
    esac
    printf '%s:%s: image placement validation escaped its lower owner: %s\n' \
        "$source" "$line" "$content" >&2
    status=1
done < <(rg -n '^[[:space:]]*(pub\([^)]*\)[[:space:]]+)?fn[[:space:]]+(validated_image_placement|physical_length_scale)\b' \
    crates/newvolim-server/src -g '*.rs' || true)

# Annotation codecs depend on the backend-neutral ROI row model, never on the parent store module.
# This keeps adding an import backend from rebuilding a parent/child dependency cycle.
if rg -n 'use[[:space:]]+super::RoiRow|^(pub\([^)]*\)[[:space:]]+)?type[[:space:]]+RoiRow\b' \
    crates/newvolim-server/src/annotation_store/mod.rs \
    crates/newvolim-server/src/annotation_store/anndata.rs >/dev/null; then
    echo 'annotation codecs must import RoiRow from annotation_store::roi_model' >&2
    status=1
fi

# Publication orchestration is parameterized by its narrow durable port. Importing the concrete
# store or dereferencing a wrapper to it would silently restore the publication/store SCC.
if rg -n '\bJobStore\b|impl[[:space:]]+Deref|use[[:space:]].*store::owner::JobStore' \
    crates/newvolim-server/src/jobs/publication/embedded.rs >/dev/null; then
    echo 'publication orchestration must depend on PublicationPort, not concrete JobStore' >&2
    status=1
fi

# Output installation and reservation maintenance use their explicit capability port. A concrete
# JobStore wrapper here recreates the largest remaining jobs-store mutual dependency.
if rg -n '\bJobStore\b|impl[[:space:]]+Deref' \
    crates/newvolim-server/src/jobs/publication/output.rs >/dev/null; then
    echo 'output publication coordinator must depend on OutputPublicationPort' >&2
    status=1
fi

# Execution coordinates repository, backend, lease, and publication capabilities through its
# purpose-built port. Concrete store access would couple every execution handler back to storage.
if rg -n '\bJobStore\b|impl[[:space:]]+Deref' \
    crates/newvolim-server/src/jobs/execution/service.rs >/dev/null; then
    echo 'job execution must depend on ExecutionPort, not concrete JobStore' >&2
    status=1
fi

# Definition lookup and external-runner selection enter execution through its injected authority.
# Reaching into store composition would restore the final jobs module cycle.
if rg -n '\b(DEFINITION_REGISTRY|definition_descriptor|external_execution_for)\b' \
    crates/newvolim-server/src/jobs/execution/service.rs >/dev/null; then
    echo 'job execution must use its injected definition authority, not store composition' >&2
    status=1
fi

# The public job coordinator is a lifecycle/admission orchestration boundary. Its object-safe port
# keeps background clear reconciliation and submission ordering independent of concrete storage.
if rg -n '\bJobStore\b|impl[[:space:]]+Deref' \
    crates/newvolim-server/src/jobs/coordinator.rs >/dev/null; then
    echo 'job coordinator must depend on CoordinatorPort, not concrete JobStore' >&2
    status=1
fi

# Training is an execution implementation, not a child of the runner composition prelude. Shared
# filesystem/time helpers live in execution_support; every domain dependency names its real owner.
if rg -n '^use[[:space:]]+super::(\{|\*)' \
    crates/newvolim-server/src/jobs/runner/training.rs >/dev/null; then
    echo 'runner training must not import through the parent module prelude' >&2
    status=1
fi

# Definition callbacks receive an immutable admission-time runtime record. The registry must not
# regain the full durable store or obtain storage/lifecycle authority through a broad trait.
if rg -n '\bJobStore\b|impl[[:space:]]+Deref' \
    crates/newvolim-server/src/jobs/definitions/registry.rs >/dev/null; then
    echo 'definition registry must depend on DefinitionRuntime, not concrete JobStore' >&2
    status=1
fi

if rg -n '^use[[:space:]]+super::(\{|\*)|super::REGISTERED_DEFINITIONS' \
    crates/newvolim-server/src/jobs/definitions/registry.rs >/dev/null; then
    echo 'definition registry must name lower model owners, not the store composition prelude' >&2
    status=1
fi

if rg -n '^use[[:space:]]+super::(\{|\*)' \
    crates/newvolim-server/src/jobs/repository/artifact_ownership.rs >/dev/null; then
    echo 'artifact ownership must name lower model and protocol owners, not the store composition prelude' >&2
    status=1
fi

if rg -n '\b(DEFINITION_REGISTRY|definition_descriptor|validate_definition_registry)\b' \
    crates/newvolim-server/src/jobs/store/owner.rs >/dev/null; then
    echo 'durable job store must receive definition authority from composition, not import its parent' >&2
    status=1
fi

if rg -n 'crate::jobs::store|super::store' \
    crates/newvolim-server/src/jobs/definitions/catalog.rs >/dev/null; then
    echo 'typed job catalog must remain below server store composition' >&2
    status=1
fi

if rg -n 'crate::jobs::runner' \
    crates/newvolim-server/src/jobs/store/mod.rs >/dev/null; then
    echo 'job store composition must use the lower execution contract, not runner implementation' >&2
    status=1
fi

if rg -n '\b(ServerJobDefinition|execute_external)\b' \
    crates/newvolim-server/src/jobs/runner/mod.rs >/dev/null; then
    echo 'job runner must invoke typed execution authority without importing store definition traits' >&2
    status=1
fi

# V1 compatibility decoding receives exactly the installed-definition authority it needs. It
# must not rediscover the process-global registry through the store composition root.
if rg -n '\b(DEFINITION_REGISTRY|definition_descriptor)\b|^use[[:space:]]+super::(\{|\*)' \
    crates/newvolim-server/src/jobs/repository/legacy_result.rs >/dev/null; then
    echo 'legacy job decoding must use injected definition authority, not store composition' >&2
    status=1
fi

if rg -n '\b(DEFINITION_REGISTRY|definition_descriptor)\b' \
    crates/newvolim-server/src/jobs/repository/owner.rs >/dev/null; then
    echo 'job repository projections must use injected definition authority, not store composition' >&2
    status=1
fi

if rg -n '\b(DEFINITION_REGISTRY|definition_descriptor)\b|use[[:space:]]+crate::jobs::store::\{' \
    crates/newvolim-server/src/jobs/publication/output.rs >/dev/null; then
    echo 'output publication must use injected definition authority, not store composition' >&2
    status=1
fi

if rg -n '\b(DEFINITION_REGISTRY|definition_descriptor)\b|use[[:space:]]+crate::jobs::store::\{' \
    crates/newvolim-server/src/jobs/cleanup/service.rs >/dev/null; then
    echo 'job cleanup must use injected definition authority, not store composition' >&2
    status=1
fi

if rg -n '\bDEFINITION_REGISTRY\b|^use[[:space:]]+super::(\{|\*)' \
    crates/newvolim-server/src/jobs/repository/monitor.rs >/dev/null; then
    echo 'job monitor must receive a typed registration projection, not import store composition' >&2
    status=1
fi

# The server crate root is a module/composition surface, not a private dependency prelude. Stable
# entrypoints may be explicitly re-exported, while bootstrap and child owners name dependencies at
# their canonical modules. The size cap prevents a second handler/type proxy bag growing silently.
server_root='crates/newvolim-server/src/lib.rs'
if [ "$(wc -l < "$server_root")" -gt 90 ]; then
    echo 'server lib.rs must remain a small module/composition surface (at most 90 lines)' >&2
    status=1
fi
if rg -n '^[[:space:]]*(pub\(crate\)[[:space:]]+|pub\(super\)[[:space:]]+)?use[[:space:]]' \
    "$server_root" >/dev/null; then
    echo 'server lib.rs must not restore a private import/re-export dependency prelude' >&2
    status=1
fi
if rg -n '^use[[:space:]]+super::' \
    crates/newvolim-server/src/bootstrap.rs >/dev/null; then
    echo 'server bootstrap must import canonical child owners, not the crate-root facade' >&2
    status=1
fi

# Scientific revision/session authority is composed per server instance. A process-global fallback
# can silently create a second unconfigured cache/version authority when a movie or feature reader
# runs before bootstrap installs the intended store.
if [ -e crates/newvolim-server/src/scientific_session_registry.rs ] ||
    rg -n '\bscientific_session_registry\b|static[[:space:]]+SCIENTIFIC_SESSIONS' \
        crates/newvolim-server/src --glob '*.rs' >/dev/null; then
    echo 'scientific session authority must be injected per server instance, never process-global' >&2
    status=1
fi

# Persisted annotation semantics have one exhaustive projection authority. Render backends consume
# scene/overlay primitives and must not grow type-specific Graph/Landmark branches of their own;
# otherwise a new annotation kind can appear in one view while silently vanishing in another.
if rg -n 'AnnotationSemantic::' \
    crates/newvolim-portable/src \
    crates/newvolim-render/src \
    crates/newvolim-wgpu-frame/src \
    --glob '*.rs' --glob '!**/tests.rs' --glob '!**/tests/**' >/dev/null; then
    echo 'render pipelines must consume the exhaustive annotation content/projection boundary' >&2
    status=1
fi
if rg -n 'AnnotationSemantic::' \
    crates/newvolim-ui/src/app/features/annotations/instance_annotations.rs >/dev/null; then
    echo '2D annotation presentation must consume canonical annotation content and slice projection' >&2
    status=1
fi

# Scene internals are backend-neutral owners rather than a compatibility namespace or a root
# prelude. Format-specific vocabulary belongs in the server interchange adapter. Production child
# modules name their canonical sibling owners explicitly; root reexports are external API only.
if [ -e crates/newvolim-scene/src/qupath.rs ] || \
    rg -n -i '\bqupath\b' crates/newvolim-scene/src --glob '*.rs' >/dev/null; then
    echo 'scene core must remain format-neutral; QuPath vocabulary belongs in interchange adapters' >&2
    status=1
fi
if rg -n '^use[[:space:]]+(super|crate)::\*;' crates/newvolim-scene/src \
    --glob '*.rs' --glob '!tests.rs' --glob '!**/tests.rs' --glob '!**/tests/**' >/dev/null; then
    echo 'scene production modules must name canonical dependencies, not parent wildcard preludes' >&2
    status=1
fi
if rg -n '^use[[:space:]]+crate::(Annotation|AnnotationGeometry|AnnotationId|ChannelState|ChannelVolumeMode|ChannelWindow|LabelPalette|LabelPaletteEntry|Layer|LayerId|LayerKind|LayerTransform|PhysicalVec3|Scene|SceneError)([;,[:space:]{}]|$)' \
    crates/newvolim-scene/src --glob '*.rs' --glob '!lib.rs' --glob '!tests.rs' \
    --glob '!**/tests.rs' --glob '!**/tests/**' >/dev/null; then
    echo 'scene internals must import canonical owner modules rather than crate-root reexports' >&2
    status=1
fi
# A rigid placement is validated physical scene state. Protocol keeps a concrete DTO with the
# same wire shape, but scene code must never regain the old feature/alias-dependent Rust identity.
if rg -n 'pub use newvolim_protocol::RigidPlacement|use newvolim_protocol::RigidPlacement' \
    crates/newvolim-scene/src --glob '*.rs' >/dev/null; then
    echo 'RigidPlacement scientific identity belongs to scene; protocol is a converted wire DTO' >&2
    status=1
fi

# Chunk decode scheduling/memory and durability blocking capacity are server-instance authorities.
# Hidden OnceLock instances make tests and multiple in-process servers share unconfigured state.
if rg -n 'static[[:space:]]+[A-Z0-9_]+.*OnceLock|OnceLock<.*(ChunkScheduler|SourceByteAdmission|ThreadPool|Semaphore)' \
    crates/newvolim-server/src/render/source_chunks.rs \
    crates/newvolim-server/src/server_services.rs >/dev/null; then
    echo 'source chunk and blocking-work authorities must be bootstrap-owned and injected' >&2
    status=1
fi
if rg -n '\bbounded_storage\b' crates/newvolim-server/src --glob '*.rs' >/dev/null; then
    echo 'durability work must use an injected BlockingWorkLimiter capability' >&2
    status=1
fi

exit "$status"
