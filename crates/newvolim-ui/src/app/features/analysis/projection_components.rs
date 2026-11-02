use crate::app::application::session::Session;
use crate::app::core::job_support::format_job_timestamp;
use crate::app::core::request_authority::RequestAuthority;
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
use crate::transport::collections::collection_object_crop_url;
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;
use newvolim_protocol::{
    ChannelSummary, CollectionColorEncoding, CollectionColumnRole, CollectionColumnScope,
    CollectionColumnType, DatasetImageDescriptor, EmbeddingPoint, EmbeddingSample, LabelSummary,
    LayerChannelSummary, ObjectRef,
};
use std::collections::{HashMap, HashSet};
use wasm_bindgen::prelude::*;

#[component]
pub(super) fn AnalysisProjectionControls() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <div class="analysis-projection-stack">
        {move || session.analysis.selected_collection.get().and_then(|collection| collection.embeddings.first().cloned()).map(|embedding| {
            let columns = embedding.coordinate_columns.clone();
            let can_3d = columns.len() >= 3;
            let diagnostics = embedding.diagnostics.clone().or_else(|| {
                let values = embedding.parameters.as_ref()?.get("explainedVarianceRatio")?.as_array()?
                    .iter().filter_map(serde_json::Value::as_f64).collect::<Vec<_>>();
                (!values.is_empty()).then_some(newvolim_protocol::CollectionEmbeddingDiagnostics {
                    explained_variance_ratio: values,
                    preprocessing_only: false,
                })
            });
            let has_diagnostics = diagnostics.is_some();
            view! {
                <div class="analysis-projection-controls">
                    <div class="analysis-view-buttons">
                        <button class:active=move || !session.analysis.embedding_3d.get() && !session.analysis.scree_open.get() on:click=move |_| { session.analysis.apply(crate::app::services::analysis_store::AnalysisCommand::ShowScree(false)); session.analysis_actions.set_analysis_projection(false, None, None); }>"2D"</button>
                        <button disabled=!can_3d class:active=move || session.analysis.embedding_3d.get() && !session.analysis.scree_open.get() on:click=move |_| { session.analysis.apply(crate::app::services::analysis_store::AnalysisCommand::ShowScree(false)); session.analysis_actions.set_analysis_projection(true, None, None); }>"3D"</button>
                        <Show when=move || has_diagnostics>
                            <button class:active=move || session.analysis.scree_open.get() on:click=move |_|session.analysis.apply(crate::app::services::analysis_store::AnalysisCommand::ShowScree(true))>"Scree"</button>
                        </Show>
                    </div>
                    <For each=move || {
                        let count=if session.analysis.scree_open.get(){0}else if session.analysis.embedding_3d.get(){3}else{2};
                        (0..count).collect::<Vec<_>>()
                    } key=|index|*index children={let columns=columns.clone(); move |index| {
                        let axis_name=match index {0=>"X:",1=>"Y:",_=>"Z:"};
                        let options=columns.clone();
                        view! { <label>{axis_name}<select on:change=move |ev|session.analysis_actions.set_analysis_projection(session.analysis.embedding_3d.get_untracked(),Some(index),Some(event_target_value(&ev)))>
                            {options.into_iter().map(|column|{let selected_column=column.clone();let label=column.clone();view!{<option value=column prop:selected=move||session.analysis.embedding_axes.get().get(index)==Some(&selected_column)>{label}</option>}}).collect_view()}
                        </select></label> }
                    }}/>
                    <Show when=move || session.analysis.embedding_3d.get() && !session.analysis.scree_open.get()>
                        <button class="plain-button" on:click=move |_|session.analysis.apply(crate::app::services::analysis_store::AnalysisCommand::MoveCamera([0.65,-0.45,1.0]))>"Reset view"</button>
                    </Show>
                </div>
            }
        })}
        </div>
    }
}

/// Color-grouped histograms on one shared numeric range and count scale. They can be laid out as
/// small multiples or superimposed in one plot.
#[component]
pub(super) fn AnalysisGroupedHistograms(overlap: bool) -> impl IntoView {
    let session = expect_context::<Session>();
    move || {
        session.analysis.grouped_histogram.get().map(|histogram| {
        let maximum_count = histogram.groups.iter().flat_map(|group| group.counts.iter()).copied().max().unwrap_or(1).max(1) as f64;
        if overlap {
            let groups = histogram.groups;
            let legend = groups.iter().map(|group| {
                let color = group.color_srgb;
                view! {
                    <span><i style=format!("background:rgb({},{},{})", color[0], color[1], color[2])></i>{format!("{} ({})", group.display_name, group.matching_count)}</span>
                }
            }).collect_view();
            let plots = groups.into_iter().map(|group| {
                let width = 240.0 / group.counts.len().max(1) as f64;
                let steps = group.counts.iter().enumerate().flat_map(|(index, count)| {
                    let y = 56.0 - *count as f64 / maximum_count * 54.0;
                    [format!("{:.3},{y:.3}", index as f64 * width), format!("{:.3},{y:.3}", (index + 1) as f64 * width)]
                }).collect::<Vec<_>>().join(" ");
                let fill = format!("0,56 {steps} 240,56");
                let color = group.color_srgb;
                let style = format!("color:rgb({},{},{})", color[0], color[1], color[2]);
                view! {
                    <g style=style>
                        <polygon points=fill/>
                        <polyline points=steps/>
                    </g>
                }
            }).collect_view();
            return view! {
                <div class="analysis-overlap-histogram">
                    <div class="analysis-overlap-legend">{legend}</div>
                    <svg viewBox="0 0 240 58" preserveAspectRatio="none">{plots}</svg>
                </div>
            }.into_any();
        }
        view! {
            <div class="analysis-grouped-histograms">
                {histogram.groups.into_iter().map(|group| {
                    let width = 240.0 / group.counts.len().max(1) as f64;
                    let bars = group.counts.iter().enumerate().map(|(index, count)| {
                        let height = *count as f64 / maximum_count * 38.0;
                        view! { <rect x=index as f64 * width y=40.0-height width=width.max(0.5) height=height/> }
                    }).collect_view();
                    let color = group.color_srgb;
                    view! {
                        <div class="analysis-grouped-histogram">
                            <header><i style=format!("background:rgb({},{},{})", color[0], color[1], color[2])></i><strong>{group.display_name}</strong><small>{group.matching_count}</small></header>
                            <svg viewBox="0 0 240 42" preserveAspectRatio="none" style=format!("color:rgb({},{},{})", color[0], color[1], color[2])>{bars}</svg>
                        </div>
                    }
                }).collect_view()}
            </div>
        }.into_any()
    })
    }
}

#[component]
pub(super) fn AnalysisScreePlot() -> impl IntoView {
    let session = expect_context::<Session>();
    let show_cumulative = RwSignal::new(false);
    move || {
        let diagnostics = session
            .analysis
            .selected_collection
            .get()
            .and_then(|collection| collection.embeddings.first().cloned())
            .and_then(|embedding| {
                embedding.diagnostics.or_else(|| {
                    let values = embedding
                        .parameters?
                        .get("explainedVarianceRatio")?
                        .as_array()?
                        .iter()
                        .filter_map(serde_json::Value::as_f64)
                        .collect::<Vec<_>>();
                    (!values.is_empty()).then_some(
                        newvolim_protocol::CollectionEmbeddingDiagnostics {
                            explained_variance_ratio: values,
                            preprocessing_only: false,
                        },
                    )
                })
            });
        let Some(diagnostics) = diagnostics else {
            return view! { <div class="analysis-loading">"No explained-variance data are available for this embedding."</div> }.into_any();
        };
        let values = diagnostics.explained_variance_ratio;
        let count = values.len().max(1);
        let chart_left = 58.0;
        let chart_right = 682.0;
        let chart_top = 24.0;
        let chart_bottom = 356.0;
        let chart_width = chart_right - chart_left;
        let chart_height = chart_bottom - chart_top;
        let bar_width = chart_width / count as f64;
        let cumulative_shown = show_cumulative.get();
        // Without the cumulative line the axis only needs to reach the largest component, rounded
        // up to a 5% step so the ticks stay readable.
        let y_max = if cumulative_shown {
            1.0
        } else {
            let largest = values
                .iter()
                .copied()
                .fold(0.0_f64, f64::max)
                .clamp(0.0, 1.0);
            ((largest * 20.0).ceil() / 20.0).max(0.05)
        };
        let bars = values.iter().enumerate().map(|(index, value)| {
            let height = value.clamp(0.0, 1.0) / y_max * chart_height;
            view! {
                <rect class="scree-bar" x=chart_left + index as f64 * bar_width + 0.5 y=chart_bottom-height width=(bar_width-1.0).max(1.0) height=height>
                    <title>{format!("Component {} · {:.3}%", index + 1, value * 100.0)}</title>
                </rect>
            }
        }).collect_view();
        let mut cumulative = 0.0;
        let cumulative_points = values
            .iter()
            .enumerate()
            .map(|(index, value)| {
                cumulative = (cumulative + value).clamp(0.0, 1.0);
                format!(
                    "{:.2},{:.2}",
                    chart_left + (index as f64 + 0.5) * bar_width,
                    chart_bottom - cumulative * chart_height
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        let y_ticks = (0..=4).map(|index| {
            let fraction = index as f64 / 4.0;
            let y = chart_bottom - fraction * chart_height;
            let percent = fraction * y_max * 100.0;
            let label = if percent.fract().abs() < 1e-6 { format!("{percent:.0}%") } else { format!("{percent:.2}%") };
            view! {
                <g class="scree-axis-tick"><line x1=chart_left x2=chart_right y1=y y2=y/><text x=chart_left-8.0 y=y+4.0 text-anchor="end">{label}</text></g>
            }
        }).collect_view();
        let label_step = ((count as f64) / 10.0).ceil().max(1.0) as usize;
        let x_ticks = (0..count).filter(|index| index % label_step == 0 || index + 1 == count).map(|index| {
            let x = chart_left + (index as f64 + 0.5) * bar_width;
            view! { <g class="scree-axis-tick"><line x1=x x2=x y1=chart_bottom y2=chart_bottom+5.0/><text x=x y=chart_bottom+20.0 text-anchor="middle">{index+1}</text></g> }
        }).collect_view();
        view! {
            <div class="analysis-scree analysis-scree-main">
                <header><strong>{if diagnostics.preprocessing_only { "PCA preprocessing variance" } else { "Explained variance" }}</strong><span><i class="scree-bar-key"></i>"Per component"
                    <label class="scree-cumulative-toggle"><input type="checkbox" prop:checked=cumulative_shown on:change=move |ev| show_cumulative.set(event_target_checked(&ev))/><i class="scree-line-key"></i>"Cumulative"</label></span></header>
                <svg viewBox="0 0 720 400" preserveAspectRatio="xMidYMid meet" role="img" aria-label="Scree plot of explained variance by component">
                    {y_ticks}
                    <line class="scree-axis" x1=chart_left x2=chart_left y1=chart_top y2=chart_bottom/>
                    <line class="scree-axis" x1=chart_left x2=chart_right y1=chart_bottom y2=chart_bottom/>
                    {bars}
                    {cumulative_shown.then(|| view! { <polyline class="scree-cumulative" points=cumulative_points/> })}
                    {x_ticks}
                    <text class="scree-axis-title" x=(chart_left+chart_right)/2.0 y="394" text-anchor="middle">"Principal component"</text>
                    <text class="scree-axis-title" transform="translate(15 190) rotate(-90)" text-anchor="middle">"Explained variance"</text>
                </svg>
            </div>
        }.into_any()
    }
}
