//! Analysis workspace views.
use crate::app::application::session::Session;
use crate::app::core::job_support::format_job_timestamp;
use crate::app::features::analysis::model::{
    AnalysisHistogramMode, AnalysisLabelPreference, Embedding3dTransform, EmbeddingCanvasTransform,
    EmbeddingProjector, ImageViewState, PlanePaneController,
};
use crate::app::services::analysis_store::AnalysisImageRequestKey;
use crate::app::services::image_view::PendingImageView;
use crate::app::services::plane_viewport::PlaneViewport;
use crate::app::services::raw_plane_pipeline::{RawLabelLayer, RawPlaneState};
use crate::app::view::channel_components::{ChannelColorPicker, ContrastRange};
use crate::app::view::metadata_components::metadata_property_text;
use crate::app::view::raw_plane_surface::RawPlaneSurface;
use crate::app::view::workspace_components::format_gate_axis_value;
use crate::property_ui::PropertyColumnDescriptor;
use crate::transport::collections::collection_object_crop_url;
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;
use newvolim_protocol::{
    ChannelSummary, CollectionColorEncoding, CollectionColumnRole, CollectionColumnScope,
    DatasetImageDescriptor, EmbeddingPoint, EmbeddingSample, LabelSummary, LayerChannelSummary,
    ObjectRef,
};
use std::collections::{HashMap, HashSet};
use wasm_bindgen::prelude::*;

use super::embedding_components::EmbeddingCanvas;
use super::inspector_components::source_object_pane;
use super::projection_components::{
    AnalysisGroupedHistograms, AnalysisProjectionControls, AnalysisScreePlot,
};

#[component]
pub(in crate::app) fn AnalysisPage() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <main class="plates-page analysis-page">
            <Show when=move || session.analysis.selected_collection.get().is_some() fallback=move || view! {
                <div class="analysis-catalog">
                    <header class="plates-header">
                        <div><h1>"Analysis"</h1><p>"Explore measurements and embeddings across image datasets."</p></div>
                        <button class="plain-button" on:click=move |_| session.analysis_actions.show_analysis()>"Refresh list"</button>
                    </header>
                    <Show when=move || !session.analysis.collections.get().is_empty()>
                        <div class="analysis-table-wrap">
                            <table class="analysis-catalog-table">
                                <thead><tr>
                                    <th>"Analysis"</th>
                                    <th class="numeric">"Observations"</th>
                                    <th class="numeric">"Datasets"</th>
                                    <th class="numeric">"Embeddings"</th>
                                    <th>"Created"</th>
                                </tr></thead>
                                <tbody>
                                    <For each=move || session.analysis.collections.get() key=|item| item.id.0.clone() children=move |item| {
                                        let id = item.id.0.clone();
                                        let keyboard_id = id.clone();
                                        view! { <tr tabindex="0" role="link" on:click=move |_| session.analysis_actions.open_collection(id.clone())
                                            on:keydown=move |event| if matches!(event.key().as_str(), "Enter" | " ") {
                                                event.prevent_default();
                                                session.analysis_actions.open_collection(keyboard_id.clone());
                                            }>
                                            <td><strong>{item.display_name}</strong><small>{item.id.0}</small></td>
                                            <td class="numeric">{item.observation_count}</td>
                                            <td class="numeric">{item.source_count}</td>
                                            <td class="numeric">{item.embedding_count}</td>
                                            <td>{format_job_timestamp(item.created_at_ms)}</td>
                                        </tr> }
                                    }/>
                                </tbody>
                            </table>
                        </div>
                    </Show>
                    <Show when=move || session.analysis.collections.get().is_empty()>
                        <div class="plates-empty">"No cross-dataset analysis collections were found under the configured analysis roots."</div>
                    </Show>
                </div>
            }>
                {move || session.analysis.selected_collection.get().map(|collection| {
                    let has_embeddings = !collection.embeddings.is_empty();
                    let embedding_names = StoredValue::new(collection.embeddings.iter().map(|embedding| embedding.display_name.clone()).collect::<Vec<_>>().join(", "));
                    view! {
                    <section class="analysis-workspace">
                        <header class="analysis-workspace-header">
                            <button class="plain-button" on:click=move |_| {
                                session.analysis_actions.close_analysis_collection();
                            }>"All analyses"</button>
                            <div class="analysis-heading"><h2>{collection.display_name.clone()}</h2><span>{format!("{} observations · {} datasets", collection.observation_count, collection.sources.len())}</span></div>
                            <button class="plain-button" on:click=move |_| session.analysis_actions.refresh_analysis_metadata()>"Refresh image metadata"</button>
                            <button class="plain-button" on:click=move |_| session.analysis_actions.show_analysis()>"Refresh"</button>
                        </header>
                        <div class="analysis-split">
                            <section class="analysis-pane analysis-embedding-pane">
                                <header class="analysis-pane-heading"><h3>"Embedding"</h3><span>{move || embedding_names.get_value()}</span></header>
                                <Show when=move || has_embeddings fallback=|| view! { <p>"This collection has no embedding."</p> }>
                                    <AnalysisProjectionControls/>
                                    <AnalysisControls/>
                                    <div class="analysis-plot-area">
                                        <Show when=move || session.analysis.scree_open.get() fallback=move || view! {
                                            <Show when=move || !session.analysis.embedding_loading.get() fallback=|| view! { <div class="analysis-loading"><span class="busy">"●"</span>" Loading embedding…"</div> }>
                                                <EmbeddingCanvas/>
                                            </Show>
                                        }>
                                            <AnalysisScreePlot/>
                                        </Show>
                                    </div>
                                </Show>
                            </section>
                            <section class="analysis-pane analysis-source-pane">
                                <header class="analysis-pane-heading"><h3>"Source image"</h3></header>
                                <div class="source-object-content">{source_object_pane()}</div>
                            </section>
                        </div>
                    </section>
                }})}
            </Show>
        </main>
    }
}
#[component]
fn AnalysisControls() -> impl IntoView {
    let session = expect_context::<Session>();
    let minimum = RwSignal::new(String::new());
    let maximum = RwSignal::new(String::new());
    Effect::new(move |_| {
        if let Some(histogram) = session.analysis.histogram.get() {
            let selected = session
                .analysis
                .predicates
                .get()
                .into_iter()
                .find(|predicate| predicate.column == histogram.column);
            let range = selected
                .map(|predicate| [predicate.minimum, predicate.maximum])
                .unwrap_or(histogram.range);
            minimum.set(format!("{:.5}", range[0]));
            maximum.set(format!("{:.5}", range[1]));
        }
    });
    view! {
        <div class="analysis-controls">
            {move || session.analysis.selected_collection.get().map(|collection| {
                let numeric = collection.columns.iter().filter(|column| {
                    PropertyColumnDescriptor::from_collection_column(column).plottable
                }).cloned().collect::<Vec<_>>();
                let range_columns = numeric.clone();
                let metadata = collection.columns.iter().filter(|column| {
                    column.scope == CollectionColumnScope::Dataset
                        && column.role == CollectionColumnRole::ImageMetadata
                        && PropertyColumnDescriptor::from_collection_column(column).colorable
                }).cloned().collect::<Vec<_>>();
                view! {
                    <label>"Measure:"
                        <select on:change=move |event| { session.analysis_actions.load_analysis_histogram(event_target_value(&event)); session.analysis_actions.save_analysis_workspace(); }>
                            {range_columns.into_iter().map(|column| {
                                let descriptor = PropertyColumnDescriptor::from_collection_column(&column);
                                let selected = session.analysis.histogram_column.get_untracked().as_deref() == Some(&column.name);
                                view! { <option value=column.name.clone() prop:selected=selected>{descriptor.label_with_unit()}</option> }
                            }).collect_view()}
                        </select>
                    </label>
                    <label>"Color:"
                        <select on:change=move |event| {
                            let value = event_target_value(&event);
                            session.analysis.apply(crate::app::services::analysis_store::AnalysisCommand::ColorColumnChosen((!value.is_empty()).then_some(value)));
                            session.analysis_actions.refresh_analysis_split_histograms();
                            session.analysis_actions.refresh_analysis_query();
                            session.analysis_actions.save_analysis_workspace();
                        }>
                            <option value="" prop:selected=move || session.analysis.color_column.get().is_none()>"Single color"</option>
                            <optgroup label="Image metadata">
                                {metadata.into_iter().map(|column| {
                                    let descriptor = PropertyColumnDescriptor::from_collection_column(&column);
                                    let value = column.name.clone();
                                    let selected_value = value.clone();
                                    view! { <option value=value prop:selected=move || session.analysis.color_column.get().as_deref() == Some(selected_value.as_str())>{descriptor.label_with_unit()}</option> }
                                }).collect_view()}
                            </optgroup>
                            <optgroup label="Object measurements">
                                {numeric.into_iter().map(|column| {
                                    let descriptor = PropertyColumnDescriptor::from_collection_column(&column);
                                    let value = column.name.clone();
                                    let selected_value = value.clone();
                                    view! { <option value=value prop:selected=move || session.analysis.color_column.get().as_deref() == Some(selected_value.as_str())>{descriptor.label_with_unit()}</option> }
                                }).collect_view()}
                            </optgroup>
                        </select>
                    </label>
                }
            })}
            {move || {
                let column = session.analysis_actions.analysis_split_color_column();
                let available = column.is_some();
                let title = match column {
                    Some(column) => format!("Group histograms by {} category", column.display_name.unwrap_or(column.name)),
                    None => "Choose a color with 2 to 12 categories to use a split mode".to_owned(),
                };
                view! {
                    <label title=title>"Histogram:"
                        <select on:change=move |ev| {
                            session.analysis.apply(crate::app::services::analysis_store::AnalysisCommand::HistogramModeChosen(AnalysisHistogramMode::from_id(&event_target_value(&ev))));
                            session.analysis_actions.refresh_analysis_split_histograms();
                        }>
                            <option value="single" prop:selected=move || session.analysis.histogram_mode.get() == AnalysisHistogramMode::Single>"Single histogram"</option>
                            <option value="split-separate" disabled=!available prop:selected=move || session.analysis.histogram_mode.get() == AnalysisHistogramMode::SplitSeparate>"Split by color, separate"</option>
                            <option value="split-overlap" disabled=!available prop:selected=move || session.analysis.histogram_mode.get() == AnalysisHistogramMode::SplitOverlap>"Split by color, overlap"</option>
                        </select>
                        <Show when=move || session.analysis.grouped_histogram_loading.get()><span>"Loading…"</span></Show>
                    </label>
                }
            }}
            {move || session.analysis.histogram.get().map(|histogram| {
                let maximum_count = histogram.counts.iter().copied().max().unwrap_or(1).max(1) as f64;
                let width = 240.0 / histogram.counts.len().max(1) as f64;
                let bars = histogram.counts.iter().enumerate().map(|(index, count)| {
                    let height = *count as f64 / maximum_count * 54.0;
                    view! { <rect x=index as f64 * width y=56.0-height width=width.max(0.5) height=height/> }
                }).collect_view();
                let column = histogram.column.clone();
                let apply_column = column.clone();
                view! {
                    <div class="analysis-histogram">
                        {move || match (session.analysis.histogram_mode.get(), session.analysis_actions.analysis_split_color_column().is_some()) {
                            (AnalysisHistogramMode::SplitSeparate, true) => view! { <AnalysisGroupedHistograms overlap=false/> }.into_any(),
                            (AnalysisHistogramMode::SplitOverlap, true) => view! { <AnalysisGroupedHistograms overlap=true/> }.into_any(),
                            _ => view! { <svg viewBox="0 0 240 58" preserveAspectRatio="none">{bars.clone()}</svg> }.into_any(),
                        }}
                        <div class="analysis-range">
                            <input type="number" step="any" prop:value=move || minimum.get() on:input=move |event| minimum.set(event_target_value(&event))/>
                            <span>"to"</span>
                            <input type="number" step="any" prop:value=move || maximum.get() on:input=move |event| maximum.set(event_target_value(&event))/>
                            <button on:click=move |_| {
                                if let (Ok(low), Ok(high)) = (minimum.get_untracked().parse(), maximum.get_untracked().parse()) {
                                    session.analysis_actions.set_analysis_range(apply_column.clone(), Some([low, high]));
                                }
                            }>"Apply gate"</button>
                            <button class="plain-button" on:click=move |_| session.analysis_actions.set_analysis_range(column.clone(), None)>"Clear"</button>
                        </div>
                        <small>{format!("{} matching · {} missing · {} total", histogram.matching_count, histogram.missing_count, histogram.total_count)}</small>
                    </div>
                }
            })}
            <Show when=move || !session.analysis.predicates.get().is_empty()>
                <div class="analysis-active-gates">
                    <span>"Active gates"</span>
                    <For each=move || session.analysis.predicates.get() key=|predicate| predicate.column.clone() children=|predicate| view! {
                        <code>{format!("{} [{:.4}, {:.4}]", predicate.column, predicate.minimum, predicate.maximum)}</code>
                    }/>
                    <button class="plain-button" on:click=move |_| {
                        session.analysis.apply(crate::app::services::analysis_store::AnalysisCommand::CommitGates(Vec::new()));
                        session.analysis_actions.refresh_analysis_query();
                        if let Some(column) = session.analysis.histogram_column.get_untracked() { session.analysis_actions.load_analysis_histogram(column); }
                        session.analysis_actions.save_analysis_workspace();
                    }>"Clear all"</button>
                </div>
            </Show>
            {move || session.analysis.embedding.get().and_then(|sample| match &sample.color_encoding {
                Some(CollectionColorEncoding::Categorical { categories }) => Some(view! {
                    <div class="analysis-color-legend">
                        {categories.iter().map(|category| view! {
                            <span><i style=format!("background:rgb({},{},{})", category.color_srgb[0], category.color_srgb[1], category.color_srgb[2])></i>{format!("{} ({})", category.display_name, category.count)}</span>
                        }).collect_view()}
                    </div>
                }),
                _ => None,
            })}
        </div>
    }
}
