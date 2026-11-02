//! Tracking and lineage feature (`LINEAGE_PLAN.md`, items 4 and 6–11): the selected
//! track and how it follows the timepoint, trails, the lineage and time-series panes, the
//! gate's time and track scopes, whole-track review, and the plate grid.
//!
//! A child of `app`, so it shares the session's private plumbing; everything it loads goes
//! through the server's `tracking/` routes, and nothing here holds a whole table.

use std::collections::{BTreeMap, HashSet};

use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;

use crate::api::{
    core::route_target,
    tracking::{self, link_kind_name, track_reason_name},
};
use crate::app::application::session::Session;
use crate::app::services::feature_store::{FeatureCommand, FeatureDomainCommand, LayerId};
use crate::app::services::http_client::{download_bytes, get_route, patch_route, post_route};
use crate::label_presentation::Label3dMode;
use crate::measurement_gate::ObjectDisplayMode;
use crate::overlay_colors::hashed_color;
use crate::tracking_lineage::{
    accepts_completion as accepts_lineage_completion, LineageMutationSnapshot,
};
use crate::ui_capabilities::PaneCapability as PanePreset;
use newvolim_protocol::{
    BandBin, DaughterOutcome, DivisionOutcome, FeatureSeries, GateClause,
    LineageAnnotationOperation, LineageAnnotationSnapshot, LineagePropertyTarget,
    LineagePropertyValue, LineageResponse, LineageTrack, NoParameters, OrthogonalPlane as Plane,
    SeriesPoint, TrackEdge, TrackingOverviewQuery, TrackingSeriesBatchRequest, TrailOverlay,
};

/// Which part of the lineage around the selected track the trails and series cover.
use crate::tracking_state::{
    is_identity_column, SeriesMode, SeriesState, TrackScope, TrackSelection, TrackingLabelStyles,
    TrailSettings, TrailSpan,
};

fn scope_name(scope: TrackScope) -> &'static str {
    match scope {
        TrackScope::Track => "track",
        TrackScope::Ancestors => "track + ancestors",
        TrackScope::Descendants => "track + descendants",
        TrackScope::Lineage => "whole lineage",
    }
}

fn color_css(id: u64) -> String {
    let [r, g, b] = hashed_color(id);
    format!("rgb({r},{g},{b})")
}

/// The sidebar card of every tracking result: detections, trails, the selected track.
#[cfg(feature = "ui-overlay-tracking")]
#[component]
pub fn TrackingControls() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <Show when=move || !session.resources.features().tracking().get().is_empty()>
            <div class="layer-block"><h3>"Tracking"</h3>
            {move || session.resources.features().tracking().get().into_iter().map(|set| {
                let detections = set.detections.clone();
                let show_name = detections.clone();
                let visible = move || session.resources.measurements().object_layers().get().iter().any(|l| l.summary.name == show_name && l.visible);
                let toggle_name = detections.clone();
                view! {
                    <div class="feature-card">
                        <div class="card-header">
                            <span class="card-title">{detections.clone()}</span>
                            <span class="layer-meta">{format!("{} tracks{}{}", set.tracks, if set.branching_tracks > 0 { format!(" · {} branching", set.branching_tracks) } else { String::new() }, set.linker.as_ref().map(|l| format!(" · {l}")).unwrap_or_default())}</span>
                        </div>
                        <div class="card-content">
                            <label><input type="checkbox" prop:checked=visible on:change=move |ev| {
                                session.dispatch_feature(FeatureCommand::SetObjectVisible {
                                    layer: LayerId::new(toggle_name.clone()),
                                    value: event_target_checked(&ev),
                                });
                            }/>" Show detections (coloured by track)"</label>
                            {set.track_label.clone().map(|label| view! { <div class="hint">{format!("Track-coloured labels: {label}")}</div> })}
                        </div>
                    </div>
                }
            }).collect_view()}
            <div class="hint">"Trails (2D and 3D), track stepping and the lineage and time-series panels are in the ribbon's Tracking tab."</div>
            <div class="feature-card">
                <div class="card-header"><span class="card-title">"Selected track"</span>
                    <Show when=move || session.resources.features().selected_track().get().is_some()><button class="plain-button" title="Clear selection" on:click=move |_| session.clear_track()>"×"</button></Show>
                </div>
                <div class="card-content">
                    {move || match session.resources.features().selected_track().get() {
                        None => view! { <div class="hint">"Click a detection or a label to select its track. [ and ] step through its frames; { and } go to its parent and child."</div> }.into_any(),
                        Some(selection) => {
                            let objects = selection.objects.clone();
                            let detail = selection.detail.clone();
                            let header = match detail.as_ref().and_then(|d| d.name.as_ref()) {
                                Some(name) => format!("Track {} · {name}", selection.track_id),
                                None => format!("Track {}", selection.track_id),
                            };
                            let info = detail.as_ref().map(|d| format!("frames {}–{} · {} detections · starts: {} · ends: {}",
                                d.t_start, d.t_end, d.detections.len(),
                                d.start_reason.map(|r| track_reason_name(r, true)).unwrap_or("?"),
                                d.end_reason.map(|r| track_reason_name(r, false)).unwrap_or("?")));
                            let here = move || {
                                let t = session.resources.workspace().timepoint.get();
                                session.resources.features().selected_track().get().and_then(|s| s.detail).map(|d| if d.detections.iter().any(|p| p.t == t) { format!("present at frame {t}") } else { format!("not present at frame {t}") }).unwrap_or_default()
                            };
                            let parents = detail.as_ref().map(|d| d.parents.clone()).unwrap_or_default();
                            let children = detail.as_ref().map(|d| d.children.clone()).unwrap_or_default();
                            let neighbour = move |edge: TrackEdge, objects: String| view! {
                                <button class="plain-button" style=format!("border-color:{}", color_css(edge.track)) on:click=move |_| session.select_track(objects.clone(), edge.track)>{format!("{} ({})", edge.track, link_kind_name(edge.kind))}</button>
                            };
                            let parent_objects = objects.clone();
                            let child_objects = objects.clone();
                            view! {
                                <div class="feature-inspection" style=format!("border-left:4px solid {}", color_css(selection.track_id))>{header}</div>
                                {info.map(|info| view! { <div class="hint">{info}</div> })}
                                <div class="hint">{here}</div>
                                <div class="row">
                                    <button class="plain-button" on:click=move |_| session.step_track(-1)>"◀ frame"</button>
                                    <button class="plain-button" on:click=move |_| session.step_track(1)>"frame ▶"</button>
                                </div>
                                {(!parents.is_empty()).then(|| view! { <div class="row wrap"><span>"Parents"</span>{parents.into_iter().map(|e| neighbour(e, parent_objects.clone())).collect_view()}</div> })}
                                {(!children.is_empty()).then(|| view! { <div class="row wrap"><span>"Children"</span>{children.into_iter().map(|e| neighbour(e, child_objects.clone())).collect_view()}</div> })}
                                <label class="compact-control">"Scope"<select on:change=move |ev| {
                                    let scope = match event_target_value(&ev).as_str() { "ancestors" => TrackScope::Ancestors, "descendants" => TrackScope::Descendants, "lineage" => TrackScope::Lineage, _ => TrackScope::Track };
                                    session.set_tracking_scope(scope);
                                }>
                                    {[(TrackScope::Track, "track"), (TrackScope::Ancestors, "ancestors"), (TrackScope::Descendants, "descendants"), (TrackScope::Lineage, "lineage")].into_iter().map(|(scope, value)| view! { <option value=value prop:selected=selection.scope == scope>{scope_name(scope)}</option> }).collect_view()}
                                </select></label>
                                <div class="row wrap">
                                    <button class="plain-button" on:click=move |_| session.set_pane_preset(PanePreset::TwoDLineage)>"Lineage pane"</button>
                                    <button class="plain-button" on:click=move |_| { session.change_series_mode(SeriesMode::Track); session.set_pane_preset(PanePreset::TwoDSeries) }>"Time series"</button>
                                </div>
                            }.into_any()
                        }
                    }}
                </div>
            </div>
            </div>
        </Show>
    }
}

fn lineage_rows(lineage: &LineageResponse) -> Vec<LineageTrack> {
    let by_id: BTreeMap<u64, &LineageTrack> =
        lineage.tracks.iter().map(|t| (t.track_id, t)).collect();
    let mut roots: Vec<&LineageTrack> = lineage
        .tracks
        .iter()
        .filter(|t| t.parents.iter().all(|p| !by_id.contains_key(&p.track)))
        .collect();
    roots.sort_by_key(|t| (t.t_start, t.track_id));
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    fn visit(
        id: u64,
        by_id: &BTreeMap<u64, &LineageTrack>,
        seen: &mut HashSet<u64>,
        out: &mut Vec<LineageTrack>,
    ) {
        if !seen.insert(id) {
            return;
        }
        let Some(track) = by_id.get(&id) else {
            return;
        };
        out.push((*track).clone());
        let mut children: Vec<&TrackEdge> = track.children.iter().collect();
        children.sort_by_key(|e| (by_id.get(&e.track).map(|t| t.t_start), e.track));
        for edge in children {
            visit(edge.track, by_id, seen, out);
        }
    }
    for root in roots {
        visit(root.track_id, &by_id, &mut seen, &mut out);
    }
    // Anything unreachable (cycles cannot occur; this is defensive) goes last.
    for track in &lineage.tracks {
        if !seen.contains(&track.track_id) {
            out.push(track.clone());
        }
    }
    out
}

fn save_lineage_annotation(
    session: Session,
    source: Memo<Option<(String, String)>>,
    generation: StoredValue<u64>,
    dataset: String,
    objects: String,
    annotations: RwSignal<LineageAnnotationSnapshot>,
    saving: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    change: LineageAnnotationOperation,
) {
    let Some(identity) = session.workspace_requests.identity() else {
        error.set(Some(
            "The dataset tab closed before the lineage edit started".into(),
        ));
        return;
    };
    let expected_source = (dataset.clone(), objects.clone());
    let request_generation = generation.get_value().wrapping_add(1).max(1);
    generation.set_value(request_generation);
    let origin = identity.origin.clone();
    let target = match tracking::tracking_annotations_target(&origin, &dataset, &objects) {
        Ok(target) => target,
        Err(message) => {
            error.set(Some(message.to_string()));
            return;
        }
    };
    let request = LineageMutationSnapshot {
        value: annotations.get_untracked(),
        request_generation,
        saving: true,
        error: None,
    }
    .mutation(change);
    saving.set(true);
    error.set(None);
    spawn_local(async move {
        let result = patch_route::<newvolim_api_contracts::endpoints::TrackingAnnotationsMutate>(
            &route_target::<newvolim_api_contracts::endpoints::TrackingAnnotationsMutate>(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetTrackingPath {
                    dataset: dataset.clone(),
                    objects: objects.clone(),
                },
                &newvolim_protocol::NoParameters {},
            )
            .expect("tracking mutation path"),
            &request,
        )
        .await;
        // Terminal bookkeeping belongs to this component even when its tab was superseded.
        if accepts_lineage_completion(generation.get_value(), request_generation) {
            saving.set(false);
        }
        if !session.workspace_requests.accepts(&identity)
            || source.get_untracked().as_ref() != Some(&expected_source)
            || !accepts_lineage_completion(generation.get_value(), request_generation)
        {
            return;
        }
        match result {
            Ok(snapshot) => annotations.set(snapshot),
            Err(message) => {
                // A second browser may have advanced the revision. Refresh immediately so the
                // next edit is based on visible current state rather than repeatedly conflicting.
                if let Ok(snapshot) = get_route(&target).await {
                    if session.workspace_requests.accepts(&identity)
                        && source.get_untracked().as_ref() == Some(&expected_source)
                        && accepts_lineage_completion(generation.get_value(), request_generation)
                    {
                        annotations.set(snapshot);
                    }
                }
                if session.workspace_requests.accepts(&identity)
                    && source.get_untracked().as_ref() == Some(&expected_source)
                    && accepts_lineage_completion(generation.get_value(), request_generation)
                {
                    error.set(Some(message.to_string()));
                }
            }
        }
    });
}

fn property_value_text(value: &LineagePropertyValue) -> String {
    match value {
        LineagePropertyValue::Boolean(value) => value.to_string(),
        LineagePropertyValue::Category(value) | LineagePropertyValue::Text(value) => value.clone(),
        LineagePropertyValue::Number(value) => value.to_string(),
    }
}

/// The lineage pane: the selected track's lineage as bars over time, or an overview of the
/// field's branching lineages to pick from.
#[cfg(feature = "ui-pane-tracking")]
#[component]
pub fn LineagePanel() -> impl IntoView {
    let session = expect_context::<Session>();
    let min_branches = RwSignal::new(1usize);
    let bubbles_only = RwSignal::new(false);
    let bubble_frames = RwSignal::new(3u32);
    let loading = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let annotations = RwSignal::new(LineageAnnotationSnapshot::default());
    let annotation_loading = RwSignal::new(false);
    let annotation_saving = RwSignal::new(false);
    let annotation_mutation_generation = StoredValue::new(0_u64);
    let annotation_error = RwSignal::new(None::<String>);
    let annotation_filter = RwSignal::new("all".to_owned());
    let annotation_search = RwSignal::new(String::new());
    let track_property_key = RwSignal::new(String::new());
    let track_property_value = RwSignal::new(String::new());
    let lineage_property_key = RwSignal::new(String::new());
    let lineage_property_value = RwSignal::new(String::new());
    let source = Memo::new(move |_| {
        session.dataset.get().zip(
            session
                .resources
                .features()
                .selected_track()
                .get()
                .map(|s| s.objects)
                .or_else(|| {
                    session
                        .resources
                        .features()
                        .tracking()
                        .get()
                        .first()
                        .map(|s| s.detections.clone())
                }),
        )
    });
    let feature_columns = Memo::new(move |_| {
        let objects = source.get().map(|(_, objects)| objects);
        let tracking = session.resources.features().tracking().get();
        session
            .resources
            .measurements()
            .object_layers()
            .get()
            .into_iter()
            .find(|layer| Some(&layer.summary.name) == objects.as_ref())
            .map(|layer| {
                let summary = layer.summary;
                summary
                    .columns
                    .iter()
                    .filter(|column| {
                        column.numeric
                            && !is_identity_column(&column.name, &summary, &tracking)
                            && !matches!(
                                column.name.as_str(),
                                "t" | "t_index"
                                    | "elapsed_seconds"
                                    | "x"
                                    | "y"
                                    | "z"
                                    | "lineage_id"
                            )
                    })
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    });
    Effect::new(move |_| {
        let current = source.get();
        annotation_mutation_generation.set_value(
            annotation_mutation_generation
                .get_value()
                .wrapping_add(1)
                .max(1),
        );
        annotation_saving.set(false);
        let origin = session.origin.get();
        annotations.set(LineageAnnotationSnapshot::default());
        annotation_error.set(None);
        let Some((dataset, objects)) = current else {
            annotation_loading.set(false);
            return;
        };
        let Some(identity) = session.workspace_requests.identity() else {
            annotation_loading.set(false);
            return;
        };
        annotation_loading.set(true);
        let target = match tracking::tracking_annotations_target(&origin, &dataset, &objects) {
            Ok(target) => target,
            Err(message) => {
                annotation_error.set(Some(message.to_string()));
                annotation_loading.set(false);
                return;
            }
        };
        spawn_local(async move {
            let result = get_route(&target).await;
            if !session.workspace_requests.accepts(&identity) {
                return;
            }
            match result {
                Ok(snapshot) => annotations.set(snapshot),
                Err(message) => annotation_error.set(Some(message.to_string())),
            }
            annotation_loading.set(false);
        });
    });
    let chosen_features = RwSignal::new(Vec::<String>::new());
    let feature_traces = RwSignal::new(false);
    let feature_data = RwSignal::new(Vec::<FeatureSeries>::new());
    let feature_error = RwSignal::new(None::<String>);
    let feature_loading = RwSignal::new(false);
    let initialized = StoredValue::new(None::<(String, String)>);
    Effect::new(move |_| {
        let current_source = source.get();
        let columns = feature_columns.get();
        if columns.is_empty() {
            return;
        }
        if initialized.get_value() != current_source {
            chosen_features.set(
                columns
                    .iter()
                    .filter(|c| c.feature.as_ref().is_some_and(|f| f.statistic == "sum"))
                    .take(2)
                    .map(|c| c.name.clone())
                    .collect(),
            );
            initialized.set_value(current_source);
        } else {
            let previous = chosen_features.get_untracked();
            let valid: Vec<_> = previous
                .iter()
                .filter(|name| columns.iter().any(|c| &c.name == *name))
                .cloned()
                .collect();
            if previous != valid {
                chosen_features.set(valid);
            }
        }
    });
    let feature_generation = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let feature_cleanup = feature_generation.clone();
    on_cleanup(move || {
        feature_cleanup.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    });
    Effect::new(move |_| {
        let source = source.get();
        let lineage = session.resources.features().track_lineage().get();
        let columns = chosen_features.get();
        let origin = session.origin.get();
        let request = feature_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .wrapping_add(1);
        let generation = feature_generation.clone();
        feature_data.set(Vec::new());
        feature_error.set(None);
        feature_loading.set(false);
        let (Some((dataset, objects)), Some(lineage)) = (source, lineage) else {
            return;
        };
        let Some(identity) = session.workspace_requests.identity() else {
            return;
        };
        if columns.is_empty() {
            return;
        }
        let tracks: Vec<_> = lineage.tracks.iter().map(|track| track.track_id).collect();
        feature_loading.set(true);
        let empty = newvolim_protocol::NoParameters {};
        let target = route_target::<newvolim_api_contracts::endpoints::TrackingSeriesBatch>(
            &origin,
            &newvolim_api_contracts::endpoints::DatasetTrackingPath { dataset, objects },
            &empty,
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => {
                    post_route(
                        &target,
                        &newvolim_protocol::TrackingSeriesBatchRequest { tracks, columns },
                    )
                    .await
                }
                Err(error) => Err(error.into()),
            };
            if !session.workspace_requests.accepts(&identity)
                || generation.load(std::sync::atomic::Ordering::Relaxed) != request
            {
                return;
            }
            match result {
                Ok(data) => feature_data.set(data),
                Err(error) => feature_error.set(Some(error.to_string())),
            }
            feature_loading.set(false);
        });
    });
    let generation = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let cleanup = generation.clone();
    on_cleanup(move || {
        cleanup.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    });
    Effect::new(move |_| {
        let source = source.get();
        // Classification mutations update this revision; reload the derived per-lineage counts
        // so filtering and badges never lag behind the saved daughter calls.
        let _annotation_revision = annotations.get().revision;
        let branches = min_branches.get();
        let bubbles = bubbles_only.get();
        let frames = bubble_frames.get();
        let origin = session.origin.get();
        let request = generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .wrapping_add(1);
        let generation = generation.clone();
        session
            .resources
            .features()
            .dispatch_domain(FeatureDomainCommand::LoadLineageOverview(Vec::new()));
        error.set(None);
        let Some((dataset, objects)) = source else {
            loading.set(false);
            return;
        };
        let Some(identity) = session.workspace_requests.identity() else {
            loading.set(false);
            return;
        };
        loading.set(true);
        let target = route_target::<newvolim_api_contracts::endpoints::TrackingOverview>(
            &origin,
            &newvolim_api_contracts::endpoints::DatasetTrackingPath { dataset, objects },
            &newvolim_protocol::TrackingOverviewQuery {
                min_branches: branches,
                bubbles,
                bubble_frames: frames,
                limit: 2_000,
            },
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            if !session.workspace_requests.accepts(&identity)
                || generation.load(std::sync::atomic::Ordering::Relaxed) != request
            {
                return;
            }
            match result {
                Ok(list) => {
                    session
                        .resources
                        .features()
                        .dispatch_domain(FeatureDomainCommand::LoadLineageOverview(list));
                }
                Err(message) => error.set(Some(message.to_string())),
            }
            loading.set(false);
        });
    });
    view! {
        <section class="pane lineage-pane">
            <header class="pane-header lineage-header">
                <h3>"Lineages"</h3>
                <label class="compact-control">"Min branches"<input type="number" min="1" max="99" prop:value=move || min_branches.get().to_string() on:change=move |ev| { if let Ok(v) = event_target_value(&ev).parse::<usize>() { min_branches.set(v.clamp(1,99)) } }/></label>
                <label title="Lineages with a split that rejoins within a few frames"><input type="checkbox" prop:checked=move || bubbles_only.get() on:change=move |ev| bubbles_only.set(event_target_checked(&ev))/>" Split–merge only"</label>
                <Show when=move || bubbles_only.get()>
                    <label class="compact-control">"within"<input type="number" min="1" max="50" prop:value=move || bubble_frames.get().to_string() on:change=move |ev| { if let Ok(v) = event_target_value(&ev).parse::<u32>() { bubble_frames.set(v.clamp(1,50)) } }/>" frames"</label>
                </Show>
                <label class="compact-control">"Classification"<select on:change=move |ev| annotation_filter.set(event_target_value(&ev))>
                    <option value="all">"All"</option>
                    <option value="annotated">"Reviewed divisions"</option>
                    <option value="one">"One daughter"</option>
                    <option value="both">"Both daughters"</option>
                    <option value="neither">"Neither daughter"</option>
                    <option value="uncertain">"Uncertain"</option>
                    <option value="unreviewed">"Unreviewed"</option>
                </select></label>
                <input class="lineage-search" type="search" placeholder="Find lineage property" aria-label="Find lineage property"
                    prop:value=move || annotation_search.get()
                    on:input=move |ev| annotation_search.set(event_target_value(&ev))/>
            </header>
            <div class="lineage-feature-controls">
                <details class="lineage-feature-picker"><summary>{move || format!("Features ({})", chosen_features.get().len())}</summary>
                    <div class="lineage-feature-options">{move || {
                        feature_columns.get().into_iter().map(|column| {
                            let name = column.name;
                            let checked_name = name.clone();
                            let disabled_name = name.clone();
                            let label = column.feature.as_ref().map(|f|f.label.clone()).unwrap_or_else(||name.clone());
                            let title = column.feature.as_ref().map(|f|format!("{} · {} · {}",f.source,f.unit,f.producer)).unwrap_or_else(||name.clone());
                            view! { <label title=title><input type="checkbox" prop:checked=move ||chosen_features.get().contains(&checked_name)
                                prop:disabled=move || {let chosen=chosen_features.get(); chosen.len()>=8 && !chosen.contains(&disabled_name)}
                                on:change=move |ev| {
                                    let checked=event_target_checked(&ev);
                                    chosen_features.update(|chosen| {if checked { if chosen.len()<8 && !chosen.contains(&name) {chosen.push(name.clone());} } else {chosen.retain(|n|n!=&name);} });
                                }/>{label}</label> }
                        }).collect_view()
                    }}</div>
                </details>
                <label class="compact-control">"Display"<select aria-label="Lineage feature display" on:change=move |ev| feature_traces.set(event_target_value(&ev)=="traces")>
                    <option value="bands" prop:selected=move ||!feature_traces.get()>"Color bands"</option>
                    <option value="traces" prop:selected=move ||feature_traces.get()>"Traces"</option>
                </select></label>
                <span class="hint">{move || if feature_loading.get() {"Loading measurements…"} else {"Shared scales across all tracks · gaps = missing"}}</span>
                {move || feature_error.get().map(|e|view!{<span class="error">{e}</span>})}
                <div class="lineage-feature-legends">{move || {
                    let columns=feature_columns.get();
                    chosen_features.get().iter().enumerate().filter_map(|(slot,name)|columns.iter().find(|c|&c.name==name).map(|column| {
                        let label=column.feature.as_ref().map(|f|f.label.as_str()).unwrap_or(&column.name);
                        let unit=column.feature.as_ref().map(|f|f.unit.as_str()).unwrap_or("");
                        let range=column.range.map(|[lo,hi]|format!("{lo:.3}–{hi:.3} {unit}")).unwrap_or_else(||"No finite observations".into());
                        view!{ <span class="lineage-feature-legend"><span class="lineage-feature-swatch" style=if feature_traces.get() {format!("background:{};height:2px",feature_band_color(slot,1.0,[0.0,1.0]))} else {format!("background:linear-gradient(to right, {}, {})", feature_band_color(slot,0.0,[0.0,1.0]),feature_band_color(slot,1.0,[0.0,1.0]))}></span>{format!("{}: {label} · {range}",slot+1)}</span> }
                    })).collect_view()
                }}</div>
            </div>
            <div class="lineage-body" class:has-selection=move || session.resources.features().selected_track().get().is_some()>
                <div class="lineage-overview">
                    <div class="lineage-list-status" role="status" aria-live="polite">{move || {
                        if loading.get() { "Loading lineages…".to_owned() }
                        else if let Some(message) = error.get() { format!("Could not load lineages: {message}") }
                        else { let n=session.resources.features().lineage_overview().get().len();
                            if n==0 { "No lineages match these filters.".to_owned() }
                            else if n==2000 { "Showing the first 2,000 matching lineages".to_owned() }
                            else { format!("{n} lineages · select a row to view its tree") }
                        }
                    }}</div>
                    <div class="lineage-table-scroll">
                        <table class="lineage-table" aria-label="Lineages">
                            <thead><tr><th scope="col">"Root"</th><th scope="col">"Tracks"</th><th scope="col">"Branches"</th><th scope="col">"Classification"</th><th scope="col">"Frames"</th><th scope="col">"Bubbles"</th></tr></thead>
                            <tbody>{move || {
                                let objects = source.get().map(|(_,objects)| objects).unwrap_or_default();
                                let filter=annotation_filter.get();
                                let search=annotation_search.get().to_ascii_lowercase();
                                session.resources.features().lineage_overview().get().into_iter().filter(|component| {
                                    let classification=match filter.as_str() {
                                        "annotated"=>component.annotated_divisions>0,
                                        "one"=>component.one>0,
                                        "both"=>component.both>0,
                                        "neither"=>component.neither>0,
                                        "uncertain"=>component.uncertain>0,
                                        "unreviewed"=>component.annotated_divisions<component.division_events,
                                        _=>true,
                                    };
                                    let property=search.is_empty() || component.properties.iter().any(|(key,value)|format!("{} {}",key,property_value_text(value)).to_ascii_lowercase().contains(&search));
                                    classification && property
                                }).map(|component| {
                                    let root=component.root;
                                    let click_objects=objects.clone();
                                    let key_objects=objects.clone();
                                    view! {
                                        <tr tabindex="0" class:selected=move || session.resources.features().track_lineage().get().is_some_and(|l|l.tracks.iter().any(|t|t.track_id==root))
                                            title="Select the whole lineage"
                                            on:click=move |_| session.select_lineage(click_objects.clone(),root)
                                            on:keydown=move |ev: web_sys::KeyboardEvent| {if ev.key()=="Enter" || ev.key()==" " {ev.prevent_default();session.select_lineage(key_objects.clone(),root);}}>
                                            <td>{component.root_name.clone().map_or_else(|| root.to_string(), |name| format!("{name} ({root})"))}</td><td>{component.tracks}</td><td>{component.branch_events}</td>
                                            <td>{format!("{} one · {} both · {} neither{}",component.one,component.both,component.neither,if component.uncertain>0 {format!(" · {} uncertain",component.uncertain)} else {String::new()})}</td>
                                            <td>{format!("{}–{}",component.t_start,component.t_end)}</td><td>{component.bubbles}</td>
                                        </tr>
                                    }
                                }).collect_view()
                            }}</tbody>
                        </table>
                    </div>
                </div>
                {move || {
                    let Some(lineage) = session.resources.features().track_lineage().get() else {
                        return view! { <div class="hint">"Select a lineage row or click a cell to view its tree."</div> }.into_any();
                    };
                    let selected = session.resources.features().selected_track().get().map(|s| s.track_id);
                    let objects = session.resources.features().selected_track().get().map(|s| s.objects).unwrap_or_default();
                    let rows = lineage_rows(&lineage);
                    let t0 = rows.iter().map(|t| t.t_start).min().unwrap_or(0);
                    let t1 = rows.iter().map(|t| t.t_end).max().unwrap_or(0).max(t0);
                    let span = f64::from(t1 - t0 + 1);
                    let width = 600.0;
                    let left = 70.0;
                    let x = move |t: f64| left + (t - f64::from(t0)) / span * (width - left - 10.0);
                    let chosen = chosen_features.get();
                    let columns = feature_columns.get();
                    let measurements = feature_data.get();
                    let annotation_snapshot = annotations.get();
                    let traces = feature_traces.get();
                    let bar_height = if chosen.is_empty() {10.0} else if traces {32.0} else {4.0 + chosen.len() as f64 * 7.0};
                    let row_height = (bar_height + 6.0).max(16.0);
                    let height = 30.0 + rows.len() as f64 * row_height;
                    let row_of: BTreeMap<u64, usize> = rows.iter().enumerate().map(|(i, t)| (t.track_id, i)).collect();
                    let y = move |row: usize| 20.0 + row as f64 * row_height + row_height * 0.5;
                    let connectors = rows.iter().flat_map(|track| {
                        let row_of = row_of.clone();
                        track.parents.iter().filter_map(move |edge| {
                            let parent_row = *row_of.get(&edge.track)?;
                            let child_row = *row_of.get(&track.track_id)?;
                            Some((parent_row, child_row, edge.kind, track.t_start))
                        }).collect::<Vec<_>>()
                    }).map(|(parent_row, child_row, kind, t_child)| {
                        let parent_end = x(f64::from(t_child));
                        let class = match kind { 1 => "lineage-link divide", 2 => "lineage-link merge", 3 => "lineage-link gap", _ => "lineage-link" };
                        view! { <path class=class d=format!("M {} {} C {} {}, {} {}, {} {}", parent_end - 6.0, y(parent_row), parent_end, y(parent_row), parent_end - 6.0, y(child_row), parent_end, y(child_row))/> }
                    }).collect_view();
                    let bars = rows.iter().enumerate().map(|(row, track)| {
                        let id = track.track_id;
                        let objects = objects.clone();
                        let (start, end) = (x(f64::from(track.t_start)), x(f64::from(track.t_end) + 1.0));
                        let label = track.name.clone().unwrap_or_else(|| id.to_string());
                        let division_outcome=annotation_snapshot.divisions.get(&id).map(|division|division.outcome);
                        let division_class=match division_outcome {Some(DivisionOutcome::Both)=>" division-both",Some(DivisionOutcome::One)=>" division-one",Some(DivisionOutcome::Neither)=>" division-neither",Some(DivisionOutcome::Uncertain)=>" division-uncertain",_ if track.children.len()>1=>" division-unreviewed",_=>""};
                        let reasons = format!("{}track {id}: frames {}–{}, {} detections · starts: {} · ends: {}{}", track.name.as_ref().map(|n| format!("{n} · ")).unwrap_or_default(), track.t_start, track.t_end, track.detections,
                            track.start_reason.map(|r| track_reason_name(r, true)).unwrap_or("?"),
                            track.end_reason.map(|r| track_reason_name(r, false)).unwrap_or("?"),division_outcome.map(|outcome|format!(" · classified: {}",match outcome {DivisionOutcome::Both=>"both daughters",DivisionOutcome::One=>"one daughter",DivisionOutcome::Neither=>"neither daughter",DivisionOutcome::Uncertain=>"uncertain",DivisionOutcome::Unreviewed=>"unreviewed"})).unwrap_or_default());
                        let (t_start, t_end) = (track.t_start, track.t_end);
                        let bands = chosen.iter().enumerate().map(|(slot,name)| {
                            let column = columns.iter().find(|c| &c.name==name);
                            let range = column.and_then(|c|c.range).unwrap_or([0.0,1.0]);
                            let label = column.and_then(|c|c.feature.as_ref()).map(|f|f.label.clone()).unwrap_or_else(||name.clone());
                            let unit = column.and_then(|c|c.feature.as_ref()).map(|f|f.unit.clone()).unwrap_or_default();
                            let top = y(row) - bar_height * 0.5 + 2.0 + slot as f64 * 7.0;
                            let points = measurements.iter().find(|feature|&feature.column==name)
                                .and_then(|feature|feature.lines.iter().find(|line|line.track_id==id));
                            if traces {
                                let top = y(row) - bar_height * 0.5 + 3.0;
                                let bottom = y(row) + bar_height * 0.5 - 3.0;
                                let py = |value:f64| {
                                    let [lo,hi]=range;
                                    let fraction=if hi>lo {((value-lo)/(hi-lo)).clamp(0.0,1.0)} else if value==0.0 {0.0} else {0.5};
                                    bottom-fraction*(bottom-top)
                                };
                                let color=feature_band_color(slot,1.0,[0.0,1.0]);
                                let mut segments=Vec::<Vec<String>>::new();
                                let mut previous=None;
                                for point in points.into_iter().flat_map(|line|&line.points) {
                                    if let Some(value)=point.value.filter(|v|v.is_finite()) {
                                        if previous.is_none_or(|t:u32|t.checked_add(1)!=Some(point.t)) {segments.push(Vec::new());}
                                        segments.last_mut().expect("trace segment").push(format!("{},{}",x(f64::from(point.t)+0.5),py(value)));
                                        previous=Some(point.t);
                                    } else {previous=None;}
                                }
                                let paths=segments.into_iter().map(|segment|view! {
                                    <polyline class="lineage-feature-trace-line" points=segment.join(" ") stroke=color.clone()/>
                                }).collect_view();
                                let dots=points.into_iter().flat_map(|line|&line.points).filter_map(|point|point.value.filter(|v|v.is_finite()).map(|v|(point,v))).map(|(point,value)| {
                                    let title=format!("{label} · track {id} · frame {} · {value} {unit} · detection {}",point.t,point.id.map(|id|id.to_string()).unwrap_or_default());
                                    view! { <circle class="lineage-feature-trace-point" cx=x(f64::from(point.t)+0.5) cy=py(value) r="1.7" fill=color.clone()><title>{title}</title></circle> }
                                }).collect_view();
                                return view! {<g class="lineage-feature-trace" data-feature=name.clone()>{paths}{dots}</g>}.into_any();
                            }
                            let bins = points.into_iter().flat_map(|line|line.points.iter()).map(|point| {
                                let fill = point.value.map(|v|feature_band_color(slot,v,range)).unwrap_or_else(||"url(#lineage-missing)".into());
                                let title = match point.value {Some(value)=>format!("{label} · track {id} · frame {} · {value} {unit} · detection {}",point.t,point.id.map(|id|id.to_string()).unwrap_or_default()),None=>format!("{label} · track {id} · frame {} · missing",point.t)};
                                view! { <rect class="lineage-feature-bin" x=x(f64::from(point.t)) y=top width=(x(f64::from(point.t)+1.0)-x(f64::from(point.t))).max(0.1) height="6" fill=fill><title>{title}</title></rect> }
                            }).collect_view();
                            view! { <rect x=start y=top width=(end-start).max(2.0) height="6" fill="url(#lineage-missing)"><title>{format!("{label} · missing observation")}</title></rect>{bins} }.into_any()
                        }).collect_view();
                        view! {
                            <g class=format!("lineage-bar{division_class}") class:selected=selected == Some(id) on:click=move |ev: web_sys::MouseEvent| {
                                let t = ev.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()).and_then(|el| el.closest("svg").ok().flatten()).map(|svg| {
                                    let rect = svg.get_bounding_client_rect();
                                    let fraction = (f64::from(ev.client_x()) - rect.left()) / rect.width() * width;
                                    (f64::from(t0) + (fraction - left) / (width - left - 10.0) * span).floor()
                                }).unwrap_or(f64::from(t_start));
                                session.select_track(objects.clone(), id);
                                session.set_timepoint((t.max(f64::from(t_start)) as u32).min(t_end));
                            }>
                                <title>{reasons}</title>
                                <text x="4" y=y(row) + 4.0 class="lineage-label">{label}</text>
                                <rect class="lineage-track-outline" x=start y=y(row) - bar_height * 0.5 width=(end - start).max(2.0) height=bar_height rx="2" style=format!("fill:{};stroke:{}",if chosen.is_empty(){color_css(id)}else{"#111820".into()},color_css(id))/>
                                {bands}
                            </g>
                        }
                    }).collect_view();
                    let now = move || x(f64::from(session.resources.workspace().timepoint.get()) + 0.5);
                    view! {
                        <div class="lineage-detail"><div class="lineage-detail-title">{format!("Selected lineage · {} tracks",rows.len())}</div><div class="lineage-tree">
                            {lineage.truncated.then(|| view! { <div class="hint">"Large lineage: showing the first 2,000 tracks."</div> })}
                            <svg viewBox=format!("0 0 {width} {height}") preserveAspectRatio="xMinYMin meet">
                                <defs><pattern id="lineage-missing" width="4" height="4" patternUnits="userSpaceOnUse"><rect width="4" height="4" fill="#18212b"/><path d="M0 4 L4 0" stroke="#77808a" stroke-width="0.7"/></pattern></defs>
                                <text x=left y="12" class="lineage-axis">{format!("frame {t0}")}</text>
                                <text x=width - 10.0 y="12" text-anchor="end" class="lineage-axis">{format!("frame {t1}")}</text>
                                {connectors}
                                {bars}
                                <line class="lineage-now" x1=now y1="16" x2=now y2=height/>
                            </svg>
                        </div>
                        <div class="lineage-classifier">
                            <div class="lineage-classifier-status" role="status">{move || {
                                if annotation_loading.get() {"Loading classifications…".to_owned()}
                                else if annotation_saving.get() {"Saving…".to_owned()}
                                else {format!("Classification revision {}",annotations.get().revision)}
                            }}</div>
                            {move || annotation_error.get().map(|message|view!{<div class="error">{message}</div>})}
                            {move || {
                                let Some(track_id)=session.resources.features().selected_track().get().map(|selection|selection.track_id) else {
                                    return view!{<div class="hint">"Select a branch to classify it or its division event."</div>}.into_any();
                                };
                                let Some(track)=rows.iter().find(|track|track.track_id==track_id).cloned() else {
                                    return view!{<div class="hint">"The selected branch is outside this lineage."</div>}.into_any();
                                };
                                let snapshot=annotations.get();
                                let track_properties=snapshot.tracks.get(&track_id).cloned().unwrap_or_default();
                                let property_chips=track_properties.into_iter().map(|(key,value)|{
                                    let remove_key=key.clone();
                                    view!{<span class="lineage-property-chip">{format!("{key} = {}",property_value_text(&value))}<button title="Remove branch property" disabled=move||annotation_saving.get() on:click=move |_|{
                                        if let Some((dataset,objects))=source.get_untracked(){save_lineage_annotation(session,source,annotation_mutation_generation,dataset,objects,annotations,annotation_saving,annotation_error,LineageAnnotationOperation::RemoveProperty{target:LineagePropertyTarget::Track{track_id},key:remove_key.clone()});}
                                    }>"×"</button></span>}
                                }).collect_view();
                                let division=if track.children.len()>1 {
                                    let calls=snapshot.divisions.get(&track_id).cloned();
                                    view!{<fieldset class="lineage-division"><legend>{format!("Division at branch {track_id}")}</legend>
                                        <div class="hint">"Classify the observed feature in each daughter. The event summary is derived automatically."</div>
                                        {track.children.iter().map(|edge|{
                                            let daughter=edge.track;
                                            let current=calls.as_ref().and_then(|division|division.daughters.get(&daughter)).copied();
                                            let suggestion=calls.as_ref().and_then(|division|division.suggestions.get(&daughter)).cloned();
                                            let accept_suggestion=suggestion.clone();
                                            view!{<label>{format!("Daughter {daughter}")}<select disabled=move||annotation_saving.get() on:change=move |ev|{
                                                let value=event_target_value(&ev);
                                                let change=match value.as_str(){
                                                    "present"=>LineageAnnotationOperation::SetDaughterOutcome{parent_track_id:track_id,daughter_track_id:daughter,outcome:DaughterOutcome::Present},
                                                    "absent"=>LineageAnnotationOperation::SetDaughterOutcome{parent_track_id:track_id,daughter_track_id:daughter,outcome:DaughterOutcome::Absent},
                                                    "uncertain"=>LineageAnnotationOperation::SetDaughterOutcome{parent_track_id:track_id,daughter_track_id:daughter,outcome:DaughterOutcome::Uncertain},
                                                    "notAssessable"=>LineageAnnotationOperation::SetDaughterOutcome{parent_track_id:track_id,daughter_track_id:daughter,outcome:DaughterOutcome::NotAssessable},
                                                    _=>LineageAnnotationOperation::ClearDaughterOutcome{parent_track_id:track_id,daughter_track_id:daughter},
                                                };
                                                if let Some((dataset,objects))=source.get_untracked(){save_lineage_annotation(session,source,annotation_mutation_generation,dataset,objects,annotations,annotation_saving,annotation_error,change);}
                                            }>
                                                <option value="" prop:selected=current.is_none()>"Unreviewed"</option>
                                                <option value="present" prop:selected=current==Some(DaughterOutcome::Present)>"Present"</option>
                                                <option value="absent" prop:selected=current==Some(DaughterOutcome::Absent)>"Absent"</option>
                                                <option value="uncertain" prop:selected=current==Some(DaughterOutcome::Uncertain)>"Uncertain"</option>
                                                <option value="notAssessable" prop:selected=current==Some(DaughterOutcome::NotAssessable)>"Not assessable"</option>
                                            </select>
                                            {suggestion.map(|suggestion|{
                                                let outcome=match suggestion.outcome {DaughterOutcome::Present=>"present",DaughterOutcome::Absent=>"absent",DaughterOutcome::Uncertain=>"uncertain",DaughterOutcome::NotAssessable=>"not assessable"};
                                                let confidence=suggestion.confidence.map(|value|format!(" · {:.0}%",value*100.0)).unwrap_or_default();
                                                view!{<span class="lineage-suggestion">{format!("Suggested: {outcome} · {}{}{confidence}",suggestion.model,suggestion.model_revision.as_ref().map(|revision|format!(" @ {revision}")).unwrap_or_default())}
                                                    <button disabled=move||annotation_saving.get() on:click=move |_|{
                                                        if let (Some(suggestion),Some((dataset,objects)))=(accept_suggestion.clone(),source.get_untracked()){save_lineage_annotation(session,source,annotation_mutation_generation,dataset,objects,annotations,annotation_saving,annotation_error,LineageAnnotationOperation::SetDaughterOutcome{parent_track_id:track_id,daughter_track_id:daughter,outcome:suggestion.outcome});}
                                                    }>"Accept"</button>
                                                </span>}
                                            })}
                                            </label>}
                                        }).collect_view()}
                                        <strong>{format!("Event: {}",match calls.as_ref().map(|division|division.outcome).unwrap_or(DivisionOutcome::Unreviewed){DivisionOutcome::Both=>"both daughters",DivisionOutcome::One=>"one daughter",DivisionOutcome::Neither=>"neither daughter",DivisionOutcome::Uncertain=>"uncertain",DivisionOutcome::Unreviewed=>"unreviewed"})}</strong>
                                    </fieldset>}.into_any()
                                } else {view!{<div class="hint">"This branch does not end in a division."</div>}.into_any()};
                                view!{<div class="lineage-classifier-section"><h4>{format!("Branch {track_id}")}</h4><div class="lineage-property-list">{property_chips}</div>
                                    <div class="row"><input placeholder="property" prop:value=move||track_property_key.get() on:input=move|ev|track_property_key.set(event_target_value(&ev))/><input placeholder="value" prop:value=move||track_property_value.get() on:input=move|ev|track_property_value.set(event_target_value(&ev))/><button disabled=move||annotation_saving.get()||track_property_key.get().trim().is_empty() on:click=move |_|{
                                        if let Some((dataset,objects))=source.get_untracked(){let key=track_property_key.get_untracked();let value=track_property_value.get_untracked();save_lineage_annotation(session,source,annotation_mutation_generation,dataset,objects,annotations,annotation_saving,annotation_error,LineageAnnotationOperation::SetProperty{target:LineagePropertyTarget::Track{track_id},key,value:LineagePropertyValue::Category(value)});track_property_key.set(String::new());track_property_value.set(String::new());}
                                    }>"Add branch property"</button></div>{division}</div>}.into_any()
                            }}
                            {move || {
                                let lineage_id=lineage.lineage_id;
                                let properties=annotations.get().lineages.get(&lineage_id).cloned().unwrap_or_default();
                                let chips=properties.into_iter().map(|(key,value)|{let remove_key=key.clone();view!{<span class="lineage-property-chip">{format!("{key} = {}",property_value_text(&value))}<button title="Remove lineage property" disabled=move||annotation_saving.get() on:click=move |_|{
                                    if let Some((dataset,objects))=source.get_untracked(){save_lineage_annotation(session,source,annotation_mutation_generation,dataset,objects,annotations,annotation_saving,annotation_error,LineageAnnotationOperation::RemoveProperty{target:LineagePropertyTarget::Lineage{lineage_id},key:remove_key.clone()});}
                                }>"×"</button></span>}}).collect_view();
                                view!{<div class="lineage-classifier-section"><h4>"Whole lineage"</h4><div class="lineage-property-list">{chips}</div><div class="row"><input placeholder="property" prop:value=move||lineage_property_key.get() on:input=move|ev|lineage_property_key.set(event_target_value(&ev))/><input placeholder="value" prop:value=move||lineage_property_value.get() on:input=move|ev|lineage_property_value.set(event_target_value(&ev))/><button disabled=move||annotation_saving.get()||lineage_property_key.get().trim().is_empty() on:click=move |_|{
                                    if let Some((dataset,objects))=source.get_untracked(){let key=lineage_property_key.get_untracked();let value=lineage_property_value.get_untracked();save_lineage_annotation(session,source,annotation_mutation_generation,dataset,objects,annotations,annotation_saving,annotation_error,LineageAnnotationOperation::SetProperty{target:LineagePropertyTarget::Lineage{lineage_id},key,value:LineagePropertyValue::Category(value)});lineage_property_key.set(String::new());lineage_property_value.set(String::new());}
                                }>"Add lineage property"</button></div></div>}
                            }}
                        </div></div>
                    }.into_any()
                }}
            </div>
        </section>
    }
}

/// The time-series pane: a measurement over time for the selected track, its lineage, or the
/// population in view.
#[cfg(feature = "ui-pane-tracking")]
#[component]
pub fn TimeSeriesPanel() -> impl IntoView {
    let session = expect_context::<Session>();
    let columns = move || {
        let objects = session
            .resources
            .features()
            .selected_track()
            .get()
            .map(|s| s.objects)
            .or_else(|| {
                session
                    .resources
                    .features()
                    .tracking()
                    .get()
                    .first()
                    .map(|s| s.detections.clone())
            });
        session
            .resources
            .measurements()
            .object_layers()
            .get()
            .into_iter()
            .find(|l| Some(&l.summary.name) == objects.as_ref())
            .map(|l| {
                l.summary
                    .columns
                    .into_iter()
                    .filter(|c| c.numeric)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let export = move |_| {
        let series = session.resources.features().series().get_untracked();
        let mut csv = String::from("track_id,t,elapsed_seconds,value\n");
        for line in &series.lines {
            for p in &line.points {
                csv.push_str(&format!(
                    "{},{},{},{}\n",
                    line.track_id,
                    p.t,
                    p.elapsed.map(|v| v.to_string()).unwrap_or_default(),
                    p.value.map(|v| v.to_string()).unwrap_or_default()
                ));
            }
        }
        if let Err(message) = download_bytes(
            csv.as_bytes(),
            &format!(
                "{}-time-series.csv",
                series.column.unwrap_or_else(|| "value".into())
            ),
        ) {
            session.fail(message.to_string());
        }
    };
    view! {
           <section class="pane series-pane">
               <header class="pane-header">
                   <h3>"Over time"</h3>
                   <div class="row wrap">
                       <label class="compact-control">"Show"<select on:change=move |ev| {
                           let mode = match event_target_value(&ev).as_str() { "lineage" => SeriesMode::Lineage, "population" => SeriesMode::Population, _ => SeriesMode::Track };
                           session.change_series_mode(mode);
                       }>
                           <option value="track" prop:selected=move || session.resources.features().series().get().mode == SeriesMode::Track>"selected track"</option>
                           <option value="lineage" prop:selected=move || session.resources.features().series().get().mode == SeriesMode::Lineage>"selected lineage"</option>
                           <option value="population" prop:selected=move || session.resources.features().series().get().mode == SeriesMode::Population>"tracks in view (gate if shown)"</option>
                       </select></label>
                       <label class="compact-control">"Column"<select on:change=move |ev| session.change_series_column(event_target_value(&ev))>
                           {move || { let current = session.resources.features().series().get().column; columns().into_iter().map(|c| { let label=c.feature.as_ref().map(|f|f.label.clone()).unwrap_or_else(||c.name.clone()); view! { <option value=c.name.clone() prop:selected=current.as_ref() == Some(&c.name)>{label}</option> } }).collect_view() }}
                       </select></label>
                       <button class="plain-button" on:click=move |_| session.load_series()>"Refresh"</button>
                       <button class="plain-button" on:click=export>"Export CSV"</button>
                   </div>
               </header>
               {move || {
                   let state = session.resources.features().series().get();
                   if let Some(error) = state.error.clone() {
                       return view! { <div class="error">{error}</div> }.into_any();
                   }
                   if state.lines.is_empty() && state.band.is_none() {
                       return view! { <div class="hint">{if state.loading { "Loading…" } else { "Select a track, or show the tracks in view." }}</div> }.into_any();
                   }
                   let elapsed = state.lines.iter().flat_map(|l| &l.points).all(|p| p.elapsed.is_some());
                   let time_of = move |p: &SeriesPoint| if elapsed { p.elapsed.unwrap_or(0.0) } else { f64::from(p.t) };
                   let mut xs: Vec<f64> = state.lines.iter().flat_map(|l| l.points.iter().map(time_of)).collect();
                   let mut ys: Vec<f64> = state.lines.iter().flat_map(|l| l.points.iter().filter_map(|p| p.value)).collect();
                   // Band bins are by timepoint; plot them on the lines' time axis.
                   let time_of_t: BTreeMap<u32, f64> = state.lines.iter().flat_map(|l| &l.points).map(|p| (p.t, time_of(p))).collect();
                   let band_time = move |t: u32| if elapsed { time_of_t.get(&t).copied() } else { Some(f64::from(t)) };
                   if let Some(band) = &state.band {
                       xs.extend(band.bins.iter().filter_map(|b| band_time(b.t)));
                       ys.extend(band.bins.iter().flat_map(|b| [b.p10, b.p90]));
                   }
                   let (x0, x1) = xs.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| (a.min(*v), b.max(*v)));
                   let (y0, y1) = ys.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| (a.min(*v), b.max(*v)));
                   let (x0, x1) = if x1 > x0 { (x0, x1) } else { (x0 - 1.0, x0 + 1.0) };
                   let (y0, y1) = if y1 > y0 { (y0, y1) } else { (y0 - 1.0, y0 + 1.0) };
                   let px = move |v: f64| 50.0 + (v - x0) / (x1 - x0) * 540.0;
                   let py = move |v: f64| 270.0 - (v - y0) / (y1 - y0) * 250.0;
                   let selected = session.resources.features().selected_track().get();
                   let objects = selected.as_ref().map(|s| s.objects.clone()).or_else(|| session.resources.features().tracking().get().first().map(|s| s.detections.clone())).unwrap_or_default();
                   let thin = state.mode == SeriesMode::Population;
                   let band = state.band.as_ref().map(|band| {
                       let bins: Vec<(f64, &BandBin)> = band.bins.iter().filter_map(|b| band_time(b.t).map(|x| (x, b))).collect();
                       let upper: Vec<String> = bins.iter().map(|(x, b)| format!("{},{}", px(*x), py(b.p90))).collect();
                       let lower: Vec<String> = bins.iter().rev().map(|(x, b)| format!("{},{}", px(*x), py(b.p10))).collect();
                       let median: Vec<String> = bins.iter().map(|(x, b)| format!("{},{}", px(*x), py(b.p50))).collect();
                       view! { <polygon class="series-band" points=format!("{} {}", upper.join(" "), lower.join(" "))/><polyline class="series-median" points=median.join(" ")/> }
                   });
                   let lines = state.lines.iter().map(|line| {
                       let mut pieces = Vec::<Vec<String>>::new();
                       let mut previous = None;
                       for point in &line.points {
                           if let Some(value) = point.value {
                               if previous.is_none_or(|t:u32| t.checked_add(1) != Some(point.t)) {
                                   pieces.push(Vec::new());
                               }
                               pieces.last_mut().expect("series piece").push(format!("{},{}",px(time_of(point)),py(value)));
                               previous=Some(point.t);
                           } else { previous=None; }
                       }
                       let id = line.track_id;
                       let paths = pieces.into_iter().map(|points| view! {
                           <polyline class="series-line" class:thin=thin points=points.join(" ") style=format!("stroke:{}",color_css(id))/>
                       }).collect_view();
                       let dots = line.points.iter().filter_map(|p| p.value.map(|v| (p.t, time_of(p), v))).map(|(t, time, v)| {
                           let objects = objects.clone();
                           view! { <circle cx=px(time) cy=py(v) r=if thin { "1.5" } else { "3" } style=format!("fill:{}", color_css(id)) on:click=move |_| { session.select_track(objects.clone(), id); session.set_timepoint(t) }><title>{format!("track {id} · frame {t} · {v}")}</title></circle> }
                       }).collect_view();
                       view! { {paths}{dots} }
                   }).collect_view();
                   let now = {
                       let t = session.resources.workspace().timepoint.get();
                       let at = state.lines.iter().flat_map(|l| &l.points).find(|p| p.t == t).map(time_of).unwrap_or(f64::from(t));
                       px(at)
                   };
                   let unit = if elapsed { "s" } else { "frame" };
                   view! {
                       <div class="series-plot">
    <svg viewBox="0 0 600 300" preserveAspectRatio="xMidYMid meet">
                               <line class="series-axis" x1="50" y1="270" x2="590" y2="270"/>
                               <line class="series-axis" x1="50" y1="20" x2="50" y2="270"/>
                               <text x="52" y="290" class="series-tick">{format!("{x0:.0} {unit}")}</text>
                               <text x="590" y="290" text-anchor="end" class="series-tick">{format!("{x1:.0} {unit}")}</text>
                               <text x="46" y="24" text-anchor="end" class="series-tick">{format!("{y1:.3}")}</text>
                               <text x="46" y="270" text-anchor="end" class="series-tick">{format!("{y0:.3}")}</text>
                               {band}
                               {lines}
                               <line class="series-now" x1=now y1="20" x2=now y2="270"/>
                           </svg>
                           {state.band.as_ref().map(|b| view! { <div class="hint">{format!("{} tracks in view · band: 10th–90th percentile, line: median", b.tracks)}</div> })}
                       </div>
                   }.into_any()
               }}
           </section>
       }
}

/// The gate's time and track scope, for a timed or tracked table.
#[cfg(feature = "ui-pane-gating")]
#[component]
pub fn GateScopeControls(object_name: String) -> impl IntoView {
    let session = expect_context::<Session>();
    let timed = {
        let name = object_name.clone();
        move || {
            session
                .resources
                .measurements()
                .object_layers()
                .get()
                .iter()
                .any(|l| l.summary.name == name && l.summary.timepoints.is_some())
        }
    };
    let tracked = {
        let name = object_name.clone();
        move || {
            session
                .resources
                .features()
                .tracking()
                .get()
                .iter()
                .any(|s| s.detections == name)
        }
    };
    let frame_scoped = move || {
        session
            .resources
            .measurements()
            .gate_editor()
            .get()
            .is_some_and(|e| {
                e.gate
                    .all
                    .iter()
                    .any(|c| matches!(c, GateClause::Frame { .. }))
            })
    };
    let columns = {
        let name = object_name.clone();
        move || {
            session
                .resources
                .measurements()
                .object_layers()
                .get()
                .into_iter()
                .find(|l| l.summary.name == name)
                .map(|l| {
                    l.summary
                        .columns
                        .into_iter()
                        .filter(|c| c.numeric)
                        .map(|c| c.name)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        }
    };
    let column = RwSignal::new(String::new());
    let stat = RwSignal::new("delta".to_string());
    let min = RwSignal::new(0.0f64);
    let max = RwSignal::new(1.0f64);
    view! {
        <Show when=timed>
            <div class="gate-controls">
                <label>"Scope"<select on:change=move |ev| session.set_gate_frame_scope(event_target_value(&ev) == "frame")>
                    <option value="all" prop:selected=move || !frame_scoped()>"all frames"</option>
                    <option value="frame" prop:selected=frame_scoped>"current frame"</option>
                </select></label>
            </div>
        </Show>
        <Show when=tracked>
            <details class="gate-track"><summary>"Add a track-level gate"</summary>
                <div class="gate-controls">
                    <label>"Column"<select on:change=move |ev| column.set(event_target_value(&ev))>
                        <option value="">"—"</option>
                        {let columns = columns.clone(); move || columns().into_iter().map(|c| view! { <option value=c.clone()>{c.clone()}</option> }).collect_view()}
                    </select></label>
                    <label>"Statistic"<select on:change=move |ev| stat.set(event_target_value(&ev))>
                        {["delta", "mean", "min", "max", "first", "last", "length"].into_iter().map(|s| view! { <option value=s prop:selected=s == "delta">{s}</option> }).collect_view()}
                    </select></label>
                    <label>"From"<input type="number" step="any" prop:value=move || min.get().to_string() on:change=move |ev| if let Ok(v) = event_target_value(&ev).parse() { min.set(v) }/></label>
                    <label>"to"<input type="number" step="any" prop:value=move || max.get().to_string() on:change=move |ev| if let Ok(v) = event_target_value(&ev).parse() { max.set(v) }/></label>
                    <button class="plain-button" disabled=move || column.get().is_empty() && stat.get() != "length" on:click=move |_| session.add_track_gate(column.get_untracked(), stat.get_untracked(), min.get_untracked(), max.get_untracked())>"Add"</button>
                </div>
                <div class="hint">"Keeps every detection of the tracks whose statistic falls in the range — e.g. delta = response over the track's lifetime."</div>
            </details>
        </Show>
    }
}

/// Display-only scaling: raw values stay unchanged in responses, exports and tooltips.
fn feature_band_color(slot: usize, value: f64, [lo, hi]: [f64; 2]) -> String {
    let fraction = if hi > lo {
        ((value - lo) / (hi - lo)).clamp(0.0, 1.0)
    } else if value == 0.0 {
        0.0
    } else {
        0.5
    };
    let colors = [
        [90.0, 230.0, 110.0],
        [255.0, 85.0, 95.0],
        [65.0, 200.0, 255.0],
        [255.0, 195.0, 55.0],
        [200.0, 120.0, 255.0],
        [50.0, 230.0, 200.0],
        [255.0, 140.0, 60.0],
        [220.0, 220.0, 220.0],
    ];
    let base = colors[slot % colors.len()];
    format!(
        "rgb({},{},{})",
        (12.0 + fraction * (base[0] - 12.0)) as u8,
        (12.0 + fraction * (base[1] - 12.0)) as u8,
        (12.0 + fraction * (base[2] - 12.0)) as u8
    )
}
