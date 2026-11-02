#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

# rust_refactor remains an adjacent release-built audit tool, not a ROZT build dependency.
rust_refactor_bin="${RUST_REFACTOR_BIN:-../rust_refactor/target/release/rust-refactor}"
if [[ ! -x "$rust_refactor_bin" ]]; then
    printf 'release rust-refactor binary not found at %s; set RUST_REFACTOR_BIN\n' \
        "$rust_refactor_bin" >&2
    exit 2
fi
if ! command -v jq >/dev/null 2>&1; then
    echo 'jq is required to validate the versioned type-scatter reports' >&2
    exit 2
fi

report_dir="$(mktemp -d)"
trap 'rm -rf "$report_dir"' EXIT

run_report() {
    local label="$1"
    local package="$2"
    local path="$3"
    local target="${4:-}"
    local report="$report_dir/$label.json"
    local progress="$report_dir/$label.progress"
    local args=(
        struct-impl-scatter-stats
        --manifest-path Cargo.toml
        --package "$package"
        --path "$path"
        --all-features
        --format json
    )
    if [[ -n "$target" ]]; then
        args+=(--target "$target")
    fi
    if ! "$rust_refactor_bin" "${args[@]}" >"$report" 2>"$progress"; then
        printf 'type ownership: rust_refactor failed for %s\n' "$label" >&2
        sed -n '1,80p' "$progress" >&2
        exit 2
    fi
    printf '%s\n' "$report"
}

validate_scope() {
    local report="$1"
    local package="$2"
    local path="$3"
    local target="${4:-}"
    if ! jq -e \
        --arg package "$package" \
        --arg path "$path" \
        --arg target "$target" '
        .schema == "rust-refactor.struct-impl-scatter-stats/v1" and
        .scope.package == $package and
        .scope.path == $path and
        .scope.allFeatures == true and
        (if $target == "" then .scope.target == null else .scope.target == $target end) and
        (.types | type == "array")
    ' "$report" >/dev/null; then
        printf 'type ownership: invalid or unexpected report scope in %s\n' "$report" >&2
        jq '{schema, scope}' "$report" >&2 || true
        exit 2
    fi
}

check_type() {
    local report="$1"
    local name="$2"
    local definition="$3"
    local allowed="$4"
    local matches
    matches="$(jq --arg name "$name" '[.types[] | select(.name == $name)] | length' "$report")"
    if [[ "$matches" != 1 ]]; then
        printf 'type ownership: expected exactly one %s definition, found %s\n' \
            "$name" "$matches" >&2
        return 1
    fi
    if ! jq -e --arg name "$name" --arg definition "$definition" '
        .types[] | select(.name == $name) |
        .definition.file == $definition and (.implementations | length > 0)
    ' "$report" >/dev/null; then
        printf 'type ownership: %s moved from canonical definition %s or has no visible impl\n' \
            "$name" "$definition" >&2
        return 1
    fi

    local bad
    bad="$(jq -c --arg name "$name" \
        "[.types[] | select(.name == \$name) | .implementations[] | select(($allowed) | not)]" \
        "$report")"
    if [[ "$bad" != '[]' ]]; then
        printf 'type ownership: %s has implementation outside its reviewed owners:\n' "$name" >&2
        jq -r '.[] |
            "  \(.file):\(.line) \(.kind)" +
            (if .traitName == null then "" else "<\(.traitName)>" end)
        ' <<<"$bad" >&2
        return 1
    fi

    jq -r --arg name "$name" '
        .types[] | select(.name == $name) |
        "type ownership: \(.name) — \(.implementations | length) impl blocks in " +
        "\([.implementations[].file] | unique | length) reviewed file(s)"
    ' "$report"
}

ui_report="$(run_report \
    ui-session \
    newvolim-ui \
    crates/newvolim-ui/src/app/application/session \
    wasm32-unknown-unknown)"
portable_report="$(run_report \
    portable-session \
    newvolim-portable \
    crates/newvolim-portable/src/session/model.rs)"
authoring_annotation_report="$(run_report \
    scene-authoring-annotation \
    newvolim-scene \
    crates/newvolim-scene/src/authoring/document.rs)"
render_annotation_report="$(run_report \
    scene-render-annotation \
    newvolim-scene \
    crates/newvolim-scene/src/render_annotation.rs)"
annotation_scene_report="$(run_report \
    portable-annotation-scene \
    newvolim-portable \
    crates/newvolim-portable/src/session/model/annotation_scene.rs)"
dataset_source_report="$(run_report \
    portable-dataset-source \
    newvolim-portable \
    crates/newvolim-portable/src/session/model/dataset_source.rs)"
feature_report="$(run_report \
    server-feature-store \
    newvolim-server \
    crates/newvolim-server/src/features/store.rs)"
job_report="$(run_report \
    server-job-store \
    newvolim-server \
    crates/newvolim-server/src/jobs/store/owner.rs)"

validate_scope \
    "$ui_report" newvolim-ui crates/newvolim-ui/src/app/application/session wasm32-unknown-unknown
validate_scope \
    "$portable_report" newvolim-portable crates/newvolim-portable/src/session/model.rs
validate_scope \
    "$authoring_annotation_report" newvolim-scene crates/newvolim-scene/src/authoring/document.rs
validate_scope \
    "$render_annotation_report" newvolim-scene crates/newvolim-scene/src/render_annotation.rs
validate_scope \
    "$annotation_scene_report" newvolim-portable crates/newvolim-portable/src/session/model/annotation_scene.rs
validate_scope \
    "$dataset_source_report" newvolim-portable crates/newvolim-portable/src/session/model/dataset_source.rs
validate_scope \
    "$feature_report" newvolim-server crates/newvolim-server/src/features/store.rs
validate_scope \
    "$job_report" newvolim-server crates/newvolim-server/src/jobs/store/owner.rs

status=0
check_type \
    "$ui_report" Session \
    crates/newvolim-ui/src/app/application/session/mod.rs \
    '(.file | startswith("crates/newvolim-ui/src/app/application/session/"))' || status=1
check_type \
    "$ui_report" AnalysisActions \
    crates/newvolim-ui/src/app/application/session/capabilities.rs \
    '(.file == "crates/newvolim-ui/src/app/application/session/capabilities.rs" or
      (.file | startswith("crates/newvolim-ui/src/app/application/session/capabilities/")))' \
    || status=1
check_type \
    "$ui_report" PlateActions \
    crates/newvolim-ui/src/app/application/session/capabilities.rs \
    '(.file == "crates/newvolim-ui/src/app/application/session/capabilities.rs" or
      (.file | startswith("crates/newvolim-ui/src/app/application/session/capabilities/")))' \
    || status=1
check_type \
    "$portable_report" LocalSession \
    crates/newvolim-portable/src/session/model.rs \
    '(.kind == "inherent" and
      .file == "crates/newvolim-portable/src/session/orchestration.rs") or
     (.kind == "trait" and
      .traitName == "newvolim_render::planner::RenderScene" and
      .file == "crates/newvolim-portable/src/render/payload.rs")' || status=1
check_type \
    "$annotation_scene_report" AnnotationSceneState \
    crates/newvolim-portable/src/session/model/annotation_scene.rs \
    '(.file == "crates/newvolim-portable/src/session/model/annotation_scene.rs")' || status=1
check_type \
    "$dataset_source_report" DatasetSourceState \
    crates/newvolim-portable/src/session/model/dataset_source.rs \
    '(.file == "crates/newvolim-portable/src/session/model/dataset_source.rs")' || status=1
check_type \
    "$authoring_annotation_report" Annotation \
    crates/newvolim-scene/src/authoring/document.rs \
    '(.file == "crates/newvolim-scene/src/authoring/document.rs")' || status=1
check_type \
    "$render_annotation_report" Annotation \
    crates/newvolim-scene/src/render_annotation.rs \
    '(.file == "crates/newvolim-scene/src/render_annotation.rs")' || status=1
check_type \
    "$job_report" JobStore \
    crates/newvolim-server/src/jobs/store/owner.rs \
    '(.kind == "inherent" and
      .file == "crates/newvolim-server/src/jobs/store/owner.rs") or
     (.kind == "trait" and
      (.file == "crates/newvolim-server/src/jobs/coordinator_store_port.rs" or
       (.file | test("crates/newvolim-server/src/jobs/(admission|cleanup|execution|publication|recovery)/store_port[.]rs$"))))' \
    || status=1
check_type \
    "$feature_report" FeatureStore \
    crates/newvolim-server/src/features/store.rs \
    '(.file == "crates/newvolim-server/src/features/store.rs")' || status=1

exit "$status"
