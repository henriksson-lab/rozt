//! Analysis workspace views.
use crate::api::{
    collection_object_crop_url, ChannelSummary, CollectionColorEncoding, CollectionColumnRole,
    CollectionColumnScope, CollectionColumnType, DatasetImageDescriptor, EmbeddingPoint,
    EmbeddingSample, LabelSummary, LayerChannelSummary, ObjectRef, SourceChunkValues,
};
use crate::app::http_client::{get_route_abortable, retire_source_stream};
use crate::app::request_authority::RequestAuthority;
use crate::app::{
    api, build_raw_plane_tiles, format_gate_axis_value, format_job_timestamp,
    metadata_property_text, physical_size, present_raw_plane_tiles, progressive_raw_plane_tiles,
    raw_plane_display_key, reproject_raw_plane_tiles, spawn_local, AnalysisHistogramMode,
    AnalysisImageRequestKey, AnalysisLabelPreference, Arc, ChannelColorPicker, ContrastRange,
    Embedding3dTransform, EmbeddingCanvasTransform, EmbeddingProjector, HashMap, HashSet,
    ImageViewState, PaneRenderSession, PendingImageView, PinGuard, Plane, PlanePaneController,
    PlaneViewport, PresentedRawPlane, RawChunkKey, RawLabelLayer, RawPlaneIdentity, RawPlaneState,
    Session, PLANE_FETCH_SETTLE_MS, RAW_BULK_BATCH_CHUNKS, RAW_FIRST_BATCH_CHUNKS,
};
use leptos::prelude::*;
use wasm_bindgen::prelude::*;

fn analysis_image_request_key(
    origin: String,
    connection_generation: u64,
    object: &ObjectRef,
    catalog: &crate::catalog::CatalogStore,
) -> Result<AnalysisImageRequestKey, String> {
    let record = if let Some(authority) = &object.authority {
        catalog.records.iter().find(|record| {
            record.id == authority.dataset_id
                && record.source_id == authority.source_id
                && record.publication_version == authority.publication
                && record.source_revision() == authority.source_revision
        })
    } else {
        // Explicit decode adapter for collections created before source-qualified authority.
        // A moved or duplicated locator is unsafe: never choose the first catalog match.
        let mut candidates = catalog.records.iter().filter(|record| {
            record.id.as_str() == object.dataset_id.0
                || record
                    .legacy_names
                    .iter()
                    .any(|name| name == &object.dataset_id.0)
        });
        let candidate = candidates.next();
        if candidates.next().is_some() {
            return Err(format!(
                "Legacy collection dataset {:?} is ambiguous; rebuild the collection to pin its source",
                object.dataset_id.0
            ));
        }
        candidate
    }
    .ok_or_else(|| {
        if object.authority.is_some() {
            "The collection's pinned image publication is no longer available".to_owned()
        } else {
            format!(
                "Legacy collection dataset {:?} does not resolve uniquely in this catalog",
                object.dataset_id.0
            )
        }
    })?;
    let source_revision = object
        .authority
        .as_ref()
        .map(|authority| authority.source_revision.clone())
        .unwrap_or_else(|| record.source_revision());
    Ok(AnalysisImageRequestKey {
        origin,
        connection_generation,
        source_id: record.source_id.clone(),
        dataset_id: record.id.as_str().to_owned(),
        publication: record.publication_version.get(),
        source_revision,
    })
}

#[component]
pub(in crate::app) fn AnalysisPage() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <main class="plates-page analysis-page">
            <Show when=move || session.analysis.selected_collection.get().is_some() fallback=move || view! {
                <div class="analysis-catalog">
                    <header class="plates-header">
                        <div><h1>"Analysis"</h1><p>"Explore measurements and embeddings across image datasets."</p></div>
                        <button class="plain-button" on:click=move |_| session.show_analysis()>"Refresh list"</button>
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
                                        view! { <tr tabindex="0" role="link" on:click=move |_| session.open_collection(id.clone())
                                            on:keydown=move |event| if matches!(event.key().as_str(), "Enter" | " ") {
                                                event.prevent_default();
                                                session.open_collection(keyboard_id.clone());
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
                                session.close_analysis_collection();
                            }>"All analyses"</button>
                            <div class="analysis-heading"><h2>{collection.display_name.clone()}</h2><span>{format!("{} observations · {} datasets", collection.observation_count, collection.sources.len())}</span></div>
                            <button class="plain-button" on:click=move |_| session.refresh_analysis_metadata()>"Refresh image metadata"</button>
                            <button class="plain-button" on:click=move |_| session.show_analysis()>"Refresh"</button>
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
fn AnalysisProjectionControls() -> impl IntoView {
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
                        <button class:active=move || !session.analysis.embedding_3d.get() && !session.analysis.scree_open.get() on:click=move |_| { session.analysis.apply(crate::app::AnalysisCommand::ShowScree(false)); session.set_analysis_projection(false, None, None); }>"2D"</button>
                        <button disabled=!can_3d class:active=move || session.analysis.embedding_3d.get() && !session.analysis.scree_open.get() on:click=move |_| { session.analysis.apply(crate::app::AnalysisCommand::ShowScree(false)); session.set_analysis_projection(true, None, None); }>"3D"</button>
                        <Show when=move || has_diagnostics>
                            <button class:active=move || session.analysis.scree_open.get() on:click=move |_|session.analysis.apply(crate::app::AnalysisCommand::ShowScree(true))>"Scree"</button>
                        </Show>
                    </div>
                    <For each=move || {
                        let count=if session.analysis.scree_open.get(){0}else if session.analysis.embedding_3d.get(){3}else{2};
                        (0..count).collect::<Vec<_>>()
                    } key=|index|*index children={let columns=columns.clone(); move |index| {
                        let axis_name=match index {0=>"X:",1=>"Y:",_=>"Z:"};
                        let options=columns.clone();
                        view! { <label>{axis_name}<select on:change=move |ev|session.set_analysis_projection(session.analysis.embedding_3d.get_untracked(),Some(index),Some(event_target_value(&ev)))>
                            {options.into_iter().map(|column|{let selected_column=column.clone();let label=column.clone();view!{<option value=column prop:selected=move||session.analysis.embedding_axes.get().get(index)==Some(&selected_column)>{label}</option>}}).collect_view()}
                        </select></label> }
                    }}/>
                    <Show when=move || session.analysis.embedding_3d.get() && !session.analysis.scree_open.get()>
                        <button class="plain-button" on:click=move |_|session.analysis.apply(crate::app::AnalysisCommand::MoveCamera([0.65,-0.45,1.0]))>"Reset view"</button>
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
fn AnalysisGroupedHistograms(overlap: bool) -> impl IntoView {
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
fn AnalysisScreePlot() -> impl IntoView {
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
                    matches!(column.role, CollectionColumnRole::Measurement | CollectionColumnRole::Classification | CollectionColumnRole::Population | CollectionColumnRole::Feature)
                        && !matches!(column.data_type, CollectionColumnType::String | CollectionColumnType::Categorical)
                }).cloned().collect::<Vec<_>>();
                let range_columns = numeric.clone();
                let metadata = collection.columns.iter().filter(|column| {
                    column.scope == CollectionColumnScope::Dataset
                        && matches!(column.data_type, CollectionColumnType::Categorical | CollectionColumnType::Boolean | CollectionColumnType::Float | CollectionColumnType::SignedInteger | CollectionColumnType::UnsignedInteger)
                }).cloned().collect::<Vec<_>>();
                view! {
                    <label>"Measure:"
                        <select on:change=move |event| { session.load_analysis_histogram(event_target_value(&event)); session.save_analysis_workspace(); }>
                            {range_columns.into_iter().map(|column| {
                                let selected = session.analysis.histogram_column.get_untracked().as_deref() == Some(&column.name);
                                view! { <option value=column.name.clone() prop:selected=selected>{column.name.clone()}</option> }
                            }).collect_view()}
                        </select>
                    </label>
                    <label>"Color:"
                        <select on:change=move |event| {
                            let value = event_target_value(&event);
                            session.analysis.apply(crate::app::AnalysisCommand::ColorColumnChosen((!value.is_empty()).then_some(value)));
                            session.refresh_analysis_split_histograms();
                            session.refresh_analysis_query();
                            session.save_analysis_workspace();
                        }>
                            <option value="" prop:selected=move || session.analysis.color_column.get().is_none()>"Single color"</option>
                            <optgroup label="Image metadata">
                                {metadata.into_iter().map(|column| {
                                    let value = column.name.clone();
                                    let selected_value = value.clone();
                                    view! { <option value=value prop:selected=move || session.analysis.color_column.get().as_deref() == Some(selected_value.as_str())>{column.display_name.unwrap_or(column.name)}</option> }
                                }).collect_view()}
                            </optgroup>
                            <optgroup label="Object measurements">
                                {numeric.into_iter().map(|column| {
                                    let value = column.name.clone();
                                    let selected_value = value.clone();
                                    view! { <option value=value prop:selected=move || session.analysis.color_column.get().as_deref() == Some(selected_value.as_str())>{column.display_name.unwrap_or(column.name)}</option> }
                                }).collect_view()}
                            </optgroup>
                        </select>
                    </label>
                }
            })}
            {move || {
                let column = session.analysis_split_color_column();
                let available = column.is_some();
                let title = match column {
                    Some(column) => format!("Group histograms by {} category", column.display_name.unwrap_or(column.name)),
                    None => "Choose a color with 2 to 12 categories to use a split mode".to_owned(),
                };
                view! {
                    <label title=title>"Histogram:"
                        <select on:change=move |ev| {
                            session.analysis.apply(crate::app::AnalysisCommand::HistogramModeChosen(AnalysisHistogramMode::from_id(&event_target_value(&ev))));
                            session.refresh_analysis_split_histograms();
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
                        {move || match (session.analysis.histogram_mode.get(), session.analysis_split_color_column().is_some()) {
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
                                    session.set_analysis_range(apply_column.clone(), Some([low, high]));
                                }
                            }>"Apply gate"</button>
                            <button class="plain-button" on:click=move |_| session.set_analysis_range(column.clone(), None)>"Clear"</button>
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
                        session.analysis.apply(crate::app::AnalysisCommand::CommitGates(Vec::new()));
                        session.refresh_analysis_query();
                        if let Some(column) = session.analysis.histogram_column.get_untracked() { session.load_analysis_histogram(column); }
                        session.save_analysis_workspace();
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

fn embedding_transform(
    sample: &EmbeddingSample,
    size: [f64; 2],
) -> Option<EmbeddingCanvasTransform> {
    let mut min = [f32::INFINITY; 2];
    let mut max = [f32::NEG_INFINITY; 2];
    for point in &sample.points {
        let [x, y] = *point.coordinates.first_chunk::<2>()?;
        if !x.is_finite() || !y.is_finite() {
            continue;
        }
        min[0] = min[0].min(x);
        min[1] = min[1].min(y);
        max[0] = max[0].max(x);
        max[1] = max[1].max(y);
    }
    min[0].is_finite().then_some(EmbeddingCanvasTransform {
        min,
        scale: [
            1.0 / (max[0] - min[0]).max(f32::EPSILON),
            1.0 / (max[1] - min[1]).max(f32::EPSILON),
        ],
        size,
    })
}

fn embedding_3d_transform(
    sample: &EmbeddingSample,
    size: [f64; 2],
    camera: [f64; 3],
) -> Option<Embedding3dTransform> {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for point in &sample.points {
        let [x, y, z] = *point.coordinates.first_chunk::<3>()?;
        for (axis, value) in [x, y, z].into_iter().enumerate() {
            if value.is_finite() {
                min[axis] = min[axis].min(value);
                max[axis] = max[axis].max(value);
            }
        }
    }
    if min.iter().any(|value| !value.is_finite()) {
        return None;
    }
    let extent = (0..3)
        .map(|axis| f64::from(max[axis] - min[axis]))
        .fold(f64::EPSILON, f64::max);
    Some(Embedding3dTransform {
        center: std::array::from_fn(|axis| (min[axis] + max[axis]) * 0.5),
        scale: size[0].min(size[1]) * 0.78 / extent,
        size,
        camera,
    })
}

fn embedding_projector(
    sample: &EmbeddingSample,
    size: [f64; 2],
    view_3d: bool,
    camera: [f64; 3],
) -> Option<EmbeddingProjector> {
    if view_3d {
        embedding_3d_transform(sample, size, camera).map(EmbeddingProjector::ThreeD)
    } else {
        embedding_transform(sample, size).map(EmbeddingProjector::TwoD)
    }
}

fn draw_embedding_3d_axes(
    context: &web_sys::CanvasRenderingContext2d,
    sample: &EmbeddingSample,
    transform: Embedding3dTransform,
) {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for point in &sample.points {
        let Some(values) = point.coordinates.first_chunk::<3>() else {
            continue;
        };
        for axis in 0..3 {
            if values[axis].is_finite() {
                min[axis] = min[axis].min(values[axis]);
                max[axis] = max[axis].max(values[axis]);
            }
        }
    }
    if min.iter().any(|value| !value.is_finite()) {
        return;
    }
    let Some(origin) = transform.point(&min) else {
        return;
    };
    let colors = ["#ef6a6a", "#72d38b", "#62a9ff"];
    context.set_font("11px system-ui, sans-serif");
    context.set_text_baseline("middle");
    for axis in 0..3 {
        let mut endpoint_values = min;
        endpoint_values[axis] = max[axis];
        let Some(endpoint) = transform.point(&endpoint_values) else {
            continue;
        };
        context.begin_path();
        context.move_to(origin[0], origin[1]);
        context.line_to(endpoint[0], endpoint[1]);
        context.set_stroke_style_str(colors[axis]);
        context.set_line_width(1.4);
        context.stroke();
        let dx = endpoint[0] - origin[0];
        let dy = endpoint[1] - origin[1];
        let length = dx.hypot(dy).max(1.0);
        let normal = [-dy / length, dx / length];
        for tick in 0..=4 {
            let fraction = tick as f64 / 4.0;
            let at = [origin[0] + dx * fraction, origin[1] + dy * fraction];
            context.begin_path();
            context.move_to(at[0] - normal[0] * 3.0, at[1] - normal[1] * 3.0);
            context.line_to(at[0] + normal[0] * 3.0, at[1] + normal[1] * 3.0);
            context.stroke();
            if tick == 0 || tick == 2 || tick == 4 {
                let value = f64::from(min[axis]) + fraction * f64::from(max[axis] - min[axis]);
                context.set_fill_style_str("#c4cad8");
                let _ = context.fill_text(
                    &format_gate_axis_value(value, f64::from(max[axis] - min[axis])),
                    at[0] + normal[0] * 10.0,
                    at[1] + normal[1] * 10.0,
                );
            }
        }
        context.set_fill_style_str(colors[axis]);
        context.set_font("bold 12px system-ui, sans-serif");
        let label = sample
            .coordinate_columns
            .get(axis)
            .map(String::as_str)
            .unwrap_or(["X", "Y", "Z"][axis]);
        let _ = context.fill_text(
            label,
            endpoint[0] + normal[0] * 14.0,
            endpoint[1] + normal[1] * 14.0,
        );
        context.set_font("11px system-ui, sans-serif");
    }
}

fn nearest_embedding_point(
    sample: &EmbeddingSample,
    transform: EmbeddingProjector,
    target: [f64; 2],
) -> Option<(f64, EmbeddingPoint)> {
    sample
        .points
        .iter()
        .filter_map(|point| {
            let at = transform.point(&point.coordinates)?;
            let distance = (at[0] - target[0]).powi(2) + (at[1] - target[1]).powi(2);
            Some((distance, point.clone()))
        })
        .min_by(|left, right| {
            left.0
                .partial_cmp(&right.0)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .filter(|(distance, _)| *distance <= 144.0)
}

#[component]
fn EmbeddingCanvas() -> impl IntoView {
    let session = expect_context::<Session>();
    let canvas_ref = NodeRef::<leptos::html::Canvas>::new();
    let hovered = RwSignal::new(None::<EmbeddingPoint>);
    let drag_start = StoredValue::new(None::<[f64; 2]>);
    let drag_additive = StoredValue::new(false);
    let drag_current = RwSignal::new(None::<[f64; 2]>);
    let camera_drag = StoredValue::new(None::<([f64; 2], [f64; 3])>);
    Effect::new(move |_| {
        let sample = session.analysis.embedding.get();
        let selected_points = session.analysis.selected_objects.get();
        let hovered_point = hovered.get();
        let current_drag = drag_current.get();
        let view_3d = session.analysis.embedding_3d.get();
        let camera = session.analysis.embedding_camera.get();
        let _ = session.layout_tick.get();
        let (Some(sample), Some(canvas)) = (sample, canvas_ref.get()) else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let rect = canvas.get_bounding_client_rect();
        let size = [rect.width().max(1.0), rect.height().max(1.0)];
        let dpr = window().device_pixel_ratio().max(0.5);
        canvas.set_width((size[0] * dpr).round() as u32);
        canvas.set_height((size[1] * dpr).round() as u32);
        let Some(context) = canvas
            .get_context("2d")
            .ok()
            .flatten()
            .and_then(|value| value.dyn_into::<web_sys::CanvasRenderingContext2d>().ok())
        else {
            return;
        };
        let _ = context.scale(dpr, dpr);
        context.set_fill_style_str("#10131a");
        context.fill_rect(0.0, 0.0, size[0], size[1]);
        let Some(transform) = embedding_projector(&sample, size, view_3d, camera) else {
            return;
        };
        let color_range = sample
            .points
            .iter()
            .filter_map(|point| point.color_value)
            .fold([f64::INFINITY, f64::NEG_INFINITY], |[low, high], value| {
                [low.min(value), high.max(value)]
            });
        let category_colors = match &sample.color_encoding {
            Some(CollectionColorEncoding::Categorical { categories }) => Some(
                categories
                    .iter()
                    .map(|category| category.color_srgb)
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        };
        // A stable permutation prevents a source that happens to occur later in storage order
        // from systematically painting over every other source. A power-of-two affine
        // permutation is O(n), allocation-free, and remains unchanged while the camera moves.
        let permutation_size = sample.points.len().max(1).next_power_of_two();
        let permutation_mask = permutation_size - 1;
        for slot in 0..permutation_size {
            let index = slot.wrapping_mul(1_664_525).wrapping_add(1_013_904_223) & permutation_mask;
            let Some(point) = sample.points.get(index) else {
                continue;
            };
            let Some(at) = transform.point(&point.coordinates) else {
                continue;
            };
            if let Some(color) = point
                .color_category
                .and_then(|index| category_colors.as_ref()?.get(index as usize))
                .copied()
            {
                context
                    .set_fill_style_str(&format!("rgb({}, {}, {})", color[0], color[1], color[2]));
            } else if let Some(value) = point.color_value.filter(|_| color_range[0].is_finite()) {
                let fraction = ((value - color_range[0])
                    / (color_range[1] - color_range[0]).max(f64::EPSILON))
                .clamp(0.0, 1.0);
                context.set_fill_style_str(&format!(
                    "rgb({:.0}, {:.0}, {:.0})",
                    255.0 * fraction,
                    110.0,
                    255.0 * (1.0 - fraction)
                ));
            } else {
                context.set_fill_style_str("rgba(95, 190, 255, 0.68)");
            }
            context.fill_rect(at[0] - 1.5, at[1] - 1.5, 3.0, 3.0);
        }
        if let EmbeddingProjector::ThreeD(transform_3d) = transform {
            draw_embedding_3d_axes(&context, &sample, transform_3d);
        }
        for (index, selected) in selected_points.iter().enumerate() {
            if let Some(at) = transform.point(&selected.coordinates) {
                context.begin_path();
                let _ = context.arc(at[0], at[1], 7.0, 0.0, std::f64::consts::TAU);
                context.set_stroke_style_str(if index + 1 == selected_points.len() {
                    "#ffffff"
                } else {
                    "#ffd166"
                });
                context.set_line_width(2.5);
                context.stroke();
            }
        }
        if let Some(hovered_point) = hovered_point {
            if let Some(at) = transform.point(&hovered_point.coordinates) {
                context.begin_path();
                let _ = context.arc(at[0], at[1], 5.0, 0.0, std::f64::consts::TAU);
                context.set_stroke_style_str("#ffdc73");
                context.set_line_width(1.5);
                context.stroke();
            }
        }
        if let (Some(start), Some(current)) = (drag_start.get_value(), current_drag) {
            context.set_stroke_style_str("#ffdc73");
            context.set_line_width(1.5);
            context.stroke_rect(
                start[0].min(current[0]),
                start[1].min(current[1]),
                (current[0] - start[0]).abs(),
                (current[1] - start[1]).abs(),
            );
        }
    });
    let select = move |event: web_sys::PointerEvent| {
        let (Some(sample), Some(canvas)) = (
            session.analysis.embedding.get_untracked(),
            canvas_ref.get_untracked(),
        ) else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let rect = canvas.get_bounding_client_rect();
        let Some(transform) = embedding_projector(
            &sample,
            [rect.width(), rect.height()],
            session.analysis.embedding_3d.get_untracked(),
            session.analysis.embedding_camera.get_untracked(),
        ) else {
            return;
        };
        let target = [
            event.client_x() as f64 - rect.left(),
            event.client_y() as f64 - rect.top(),
        ];
        if let Some((distance, point)) = nearest_embedding_point(&sample, transform, target) {
            let _ = distance;
            session.select_analysis_point(point, event.shift_key());
        }
    };
    let pointer_position = move |event: &web_sys::PointerEvent| {
        let canvas: web_sys::HtmlCanvasElement = canvas_ref.get_untracked()?.clone();
        let rect = canvas.get_bounding_client_rect();
        Some([
            event.client_x() as f64 - rect.left(),
            event.client_y() as f64 - rect.top(),
        ])
    };
    let hover = move |event: web_sys::PointerEvent| {
        if let Some((start, initial)) = camera_drag.get_value() {
            let Some(current) = pointer_position(&event) else {
                return;
            };
            session
                .analysis
                .apply(crate::app::AnalysisCommand::MoveCamera([
                    initial[0] + (current[0] - start[0]) * 0.008,
                    (initial[1] + (current[1] - start[1]) * 0.008).clamp(-1.5, 1.5),
                    initial[2],
                ]));
            drag_current.set(Some(current));
            return;
        }
        if drag_start.get_value().is_some() {
            drag_current.set(pointer_position(&event));
            return;
        }
        let (Some(sample), Some(canvas)) = (
            session.analysis.embedding.get_untracked(),
            canvas_ref.get_untracked(),
        ) else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let rect = canvas.get_bounding_client_rect();
        let Some(transform) = embedding_projector(
            &sample,
            [rect.width(), rect.height()],
            session.analysis.embedding_3d.get_untracked(),
            session.analysis.embedding_camera.get_untracked(),
        ) else {
            return;
        };
        hovered.set(
            nearest_embedding_point(
                &sample,
                transform,
                [
                    event.client_x() as f64 - rect.left(),
                    event.client_y() as f64 - rect.top(),
                ],
            )
            .map(|(_, point)| point),
        );
    };
    let pointer_down = move |event: web_sys::PointerEvent| {
        let position = pointer_position(&event);
        drag_current.set(position);
        if session.analysis.embedding_3d.get_untracked() {
            if let Some(position) = position {
                camera_drag.set_value(Some((
                    position,
                    session.analysis.embedding_camera.get_untracked(),
                )));
            }
        } else {
            drag_start.set_value(position);
        }
        drag_additive.set_value(event.shift_key());
        if let Some(target) = event
            .current_target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
        {
            let _ = target.set_pointer_capture(event.pointer_id());
        }
    };
    let pointer_up = move |event: web_sys::PointerEvent| {
        if let Some((start, _)) = camera_drag.get_value() {
            let end = pointer_position(&event).unwrap_or(start);
            camera_drag.set_value(None);
            drag_current.set(None);
            if (end[0] - start[0]).hypot(end[1] - start[1]) < 5.0 {
                select(event);
            }
            return;
        }
        let Some(start) = drag_start.get_value() else {
            return;
        };
        let end = pointer_position(&event).unwrap_or(start);
        drag_start.set_value(None);
        drag_current.set(None);
        if (end[0] - start[0]).hypot(end[1] - start[1]) < 5.0 {
            select(event);
            return;
        }
        let (Some(sample), Some(canvas)) = (
            session.analysis.embedding.get_untracked(),
            canvas_ref.get_untracked(),
        ) else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let rect = canvas.get_bounding_client_rect();
        let Some(transform) = embedding_transform(&sample, [rect.width(), rect.height()]) else {
            return;
        };
        let Some([x_column, y_column]) = sample.coordinate_columns.first_chunk::<2>() else {
            return;
        };
        let first = transform.coordinate(start);
        let second = transform.coordinate(end);
        session.set_analysis_embedding_rectangle(
            x_column.clone(),
            y_column.clone(),
            [first[0], second[0]],
            [first[1], second[1]],
            drag_additive.get_value(),
        );
    };
    let wheel = move |event: web_sys::WheelEvent| {
        if !session.analysis.embedding_3d.get_untracked() {
            return;
        }
        event.prevent_default();
        let factor = (-event.delta_y() * 0.001).exp();
        let mut camera = session.analysis.embedding_camera.get_untracked();
        camera[2] = (camera[2] * factor).clamp(0.15, 12.0);
        session
            .analysis
            .apply(crate::app::AnalysisCommand::MoveCamera(camera));
    };
    view! {
        <div class="embedding-canvas-wrap">
            <canvas class="embedding-canvas" class:three-d=move||session.analysis.embedding_3d.get() node_ref=canvas_ref on:pointerdown=pointer_down on:pointermove=hover on:pointerup=pointer_up on:wheel=wheel on:pointercancel=move |_| { drag_start.set_value(None); camera_drag.set_value(None); drag_current.set(None); } on:pointerleave=move |_| hovered.set(None)></canvas>
            <span class="embedding-count">{move || session.analysis.embedding.get().map(|sample| {
                format!("{} shown of {}", sample.points.len(), sample.total_count)
            }).unwrap_or_default()}</span>
            {move || hovered.get().map(|point| view! { <span class="embedding-hover">{format!("{} · {}", point.object.dataset_id.0, point.object.object_id)}</span> })}
            <span class="embedding-gate-hint">{move||if session.analysis.embedding_3d.get(){"Drag to orbit · wheel zoom"}else{"Drag to gate · Shift keeps other gates"}}</span>
        </div>
    }
}

fn analysis_channel_key(channel: &ChannelSummary) -> Option<String> {
    channel
        .label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(str::to_lowercase)
}

fn analysis_default_windows(layers: &[LayerChannelSummary]) -> HashMap<(u64, usize), [f64; 2]> {
    layers
        .iter()
        .flat_map(|layer| {
            layer.channels.iter().map(move |channel| {
                (
                    (layer.layer_id, channel.source_index),
                    [channel.window_start, channel.window_end],
                )
            })
        })
        .collect()
}

/// Carry an Analysis pane's display recipe to a different dataset without assuming that channel
/// indices have the same meaning. Named channels are matched by name. Index fallback is limited
/// to corresponding layers where at least one side is unnamed.
pub(in crate::app) fn preserve_analysis_display(
    previous: &[LayerChannelSummary],
    previous_windows: &HashMap<(u64, usize), [f64; 2]>,
    mut next: Vec<LayerChannelSummary>,
) -> (Vec<LayerChannelSummary>, HashMap<(u64, usize), [f64; 2]>) {
    let mut next_windows = analysis_default_windows(&next);
    let next_layer_count = next.len();
    for (next_layer_index, next_layer) in next.iter_mut().enumerate() {
        let previous_layer = previous
            .iter()
            .find(|layer| layer.name == next_layer.name)
            .or_else(|| {
                (previous.len() == 1 && next_layer_count == 1)
                    .then(|| previous.first())
                    .flatten()
            })
            .or_else(|| {
                previous
                    .get(next_layer_index)
                    .filter(|_| next_layer.name.is_empty())
            });
        if let Some(previous_layer) = previous_layer {
            next_layer.visible = previous_layer.visible;
        }
        for next_channel in &mut next_layer.channels {
            let named_match = analysis_channel_key(next_channel).and_then(|key| {
                let mut matches = previous.iter().flat_map(|layer| {
                    layer
                        .channels
                        .iter()
                        .filter(|channel| analysis_channel_key(channel).as_deref() == Some(&key))
                        .map(move |channel| (layer, channel))
                });
                let found = matches.next()?;
                matches.next().is_none().then_some(found)
            });
            let index_match = previous_layer.and_then(|layer| {
                layer
                    .channels
                    .iter()
                    .find(|channel| channel.source_index == next_channel.source_index)
                    .filter(|channel| {
                        analysis_channel_key(next_channel).is_none()
                            || analysis_channel_key(channel).is_none()
                    })
                    .map(|channel| (layer, channel))
            });
            let Some((old_layer, old_channel)) = named_match.or(index_match) else {
                continue;
            };
            next_channel.enabled = old_channel.enabled;
            next_channel.color_srgb = old_channel.color_srgb;
            next_channel.opacity = old_channel.opacity;
            next_channel.inverted = old_channel.inverted;
            let window = previous_windows
                .get(&(old_layer.layer_id, old_channel.source_index))
                .copied()
                .unwrap_or([old_channel.window_start, old_channel.window_end]);
            next_channel.window_start = window[0];
            next_channel.window_end = window[1];
            next_windows.insert((next_layer.layer_id, next_channel.source_index), window);
        }
    }
    (next, next_windows)
}

fn set_analysis_descriptor_display(
    image: &DatasetImageDescriptor,
    automatic: bool,
    layers: RwSignal<Vec<LayerChannelSummary>>,
    windows: RwSignal<HashMap<(u64, usize), [f64; 2]>>,
    display_epoch: RwSignal<u64>,
) {
    let defaults = image.layers.clone();
    let (next_layers, next_windows) = if automatic || layers.get_untracked().is_empty() {
        let windows = analysis_default_windows(&defaults);
        (defaults, windows)
    } else {
        preserve_analysis_display(&layers.get_untracked(), &windows.get_untracked(), defaults)
    };
    layers.set(next_layers);
    windows.set(next_windows);
    display_epoch.update(|epoch| *epoch = epoch.wrapping_add(1));
}

#[component]
fn AnalysisChannelRow(
    layer_id: u64,
    channel: ChannelSummary,
    layers: RwSignal<Vec<LayerChannelSummary>>,
    windows: RwSignal<HashMap<(u64, usize), [f64; 2]>>,
) -> impl IntoView {
    let index = channel.source_index;
    let name = channel
        .label
        .clone()
        .filter(|label| !label.trim().is_empty())
        .unwrap_or_else(|| format!("Channel {}", index + 1));
    let state = RwSignal::new(channel.to_input());
    let initial_window = windows
        .get_untracked()
        .get(&(layer_id, index))
        .copied()
        .unwrap_or([channel.window_start, channel.window_end]);
    let window = RwSignal::new(initial_window);
    let bound = if channel.window_end <= 255.0 {
        255.0
    } else if channel.window_end <= 4_095.0 {
        4_095.0
    } else if channel.window_end <= 65_535.0 {
        65_535.0
    } else {
        channel.window_end.max(1.0)
    };
    let commit_state = move || {
        let next = state.get_untracked();
        layers.update(|all| {
            if let Some(channel) = all
                .iter_mut()
                .find(|layer| layer.layer_id == layer_id)
                .and_then(|layer| {
                    layer
                        .channels
                        .iter_mut()
                        .find(|channel| channel.source_index == index)
                })
            {
                channel.enabled = next.enabled;
                channel.color_srgb = next.color_srgb;
                channel.opacity = next.opacity;
                channel.inverted = next.inverted;
            }
        });
    };
    view! {
        <div class="analysis-channel-row">
            <div class="channel-header">
                <input type="checkbox" prop:checked=move || state.get().enabled
                    on:change=move |ev| { state.update(|value| value.enabled = event_target_checked(&ev)); commit_state(); }/>
                <span class="channel-name">{name.clone()}</span>
                <ChannelColorPicker label=name state=state commit=Callback::new(move |_| commit_state())/>
            </div>
            <Show when=move || state.get().enabled>
                <ContrastRange label="Contrast" window=window bound=bound commit=Callback::new(move |value| {
                    windows.update(|all| { all.insert((layer_id, index), value); });
                })/>
                <label class="slider-row"><span>"Opacity"</span><input type="range" min="0" max="100"
                    prop:value=move || (state.get().opacity * 100.0).round().to_string()
                    on:input=move |ev| {
                        if let Ok(value) = event_target_value(&ev).parse::<f32>() {
                            state.update(|current| current.opacity = value / 100.0);
                            commit_state();
                        }
                    }/><span class="slider-value">{move || format!("{:.0}%", state.get().opacity * 100.0)}</span></label>
            </Show>
        </div>
    }
}

#[component]
pub(in crate::app) fn RawPlaneSurface(
    plane: Plane,
    source: Signal<Option<(RawPlaneState, u32)>, LocalStorage>,
) -> impl IntoView {
    let canvas = NodeRef::<leptos::html::Canvas>::new();
    let pane_session = PaneRenderSession::<RawPlaneIdentity>::new();
    let pinned =
        StoredValue::new_local(Vec::<PinGuard<RawChunkKey, Arc<SourceChunkValues>>>::new());
    let last_presented = StoredValue::new_local(None::<PresentedRawPlane>);
    let active_stream = StoredValue::new_local(
        None::<(
            String,
            String,
            newvolim_protocol::RenderClientId,
            newvolim_protocol::RenderStreamId,
        )>,
    );
    let error = RwSignal::new(None::<String>);
    on_cleanup(move || {
        if let Some((origin, dataset, render_client, stream)) = active_stream.get_value() {
            spawn_local(async move {
                let _ = retire_source_stream(&origin, &dataset, render_client, stream, None).await;
            });
        }
        pane_session.cancel();
        pinned.update_value(Vec::clear);
    });
    Effect::new(move |_| {
        let Some((state, wanted_cut)) = source.get() else {
            if let Some((origin, dataset, render_client, stream)) = active_stream.get_value() {
                active_stream.set_value(None);
                spawn_local(async move {
                    let _ =
                        retire_source_stream(&origin, &dataset, render_client, stream, None).await;
                });
            }
            return;
        };
        let stream = (
            state.origin.clone(),
            state.dataset.clone(),
            state.render_client,
            state.render_stream,
        );
        if active_stream.get_value().as_ref() != Some(&stream) {
            if let Some((origin, dataset, render_client, old)) = active_stream.get_value() {
                spawn_local(async move {
                    let _ = retire_source_stream(&origin, &dataset, render_client, old, None).await;
                });
            }
            active_stream.set_value(Some(stream));
        }
        let Some(canvas_element) = canvas.get() else {
            return;
        };
        let identity = RawPlaneIdentity {
            tab_id: state.tab_id.clone(),
            origin: state.origin.clone(),
            dataset: state.dataset.clone(),
            publication: state.publication,
            source_revision: state.source_revision.clone(),
            plane,
            timepoint: state.timepoint,
            cut: wanted_cut,
            display_key: raw_plane_display_key(&state),
        };
        let (fallback_width, fallback_height) = physical_size(&canvas_element.clone().into());
        let mut progressive_fallback = None;
        if let Some(mut fallback) = last_presented
            .get_value()
            .filter(|presented| presented.identity == identity)
        {
            reproject_raw_plane_tiles(
                &state,
                plane,
                wanted_cut,
                [fallback_width, fallback_height],
                &mut fallback.tiles,
            );
            let _ = present_raw_plane_tiles(
                &canvas_element,
                fallback_width,
                fallback_height,
                &fallback.tiles,
                false,
            );
            progressive_fallback = Some(fallback.tiles);
        }
        let token = pane_session.request(identity.clone(), "webgl-plane");
        let cancellation = pane_session.begin();
        spawn_local(async move {
            let canvas_element: web_sys::HtmlCanvasElement = canvas_element.clone();
            let draw_cache = state.cache.clone();
            if let Ok((width, height, tiles, desired, complete)) = build_raw_plane_tiles(
                state.clone(),
                plane,
                wanted_cut,
                &canvas_element,
                false,
                None,
                &cancellation,
            )
            .await
            {
                if pane_session.accepts(token, &identity) && complete {
                    match present_raw_plane_tiles(&canvas_element, width, height, &tiles, true) {
                        Ok(_) => {
                            last_presented.set_value(Some(PresentedRawPlane {
                                identity: identity.clone(),
                                tiles,
                            }));
                            let next_pins = desired
                                .iter()
                                .map(|request| draw_cache.pin(request))
                                .collect();
                            let _ = pinned.try_update_value(|current| *current = next_pins);
                            error.set(None);
                            pane_session.presenting(token, &identity);
                        }
                        Err(message) => {
                            pane_session.fail(token, &identity, message.clone());
                            error.set(Some(message.to_string()));
                        }
                    }
                    return;
                }
            }
            if !pane_session.accepts(token, &identity) {
                return;
            }
            gloo_timers::future::TimeoutFuture::new(PLANE_FETCH_SETTLE_MS).await;
            if !pane_session.accepts(token, &identity) {
                return;
            }
            let mut batch_chunks = RAW_FIRST_BATCH_CHUNKS;
            loop {
                let result = build_raw_plane_tiles(
                    state.clone(),
                    plane,
                    wanted_cut,
                    &canvas_element,
                    true,
                    Some(batch_chunks),
                    &cancellation,
                )
                .await;
                if !pane_session.accepts(token, &identity) {
                    return;
                }
                let (width, height, tiles, desired, complete) = match result {
                    Ok(value) => value,
                    Err(message) => {
                        pane_session.fail(token, &identity, message.clone());
                        error.set(Some(message.to_string()));
                        return;
                    }
                };
                let draw_tiles =
                    progressive_raw_plane_tiles(progressive_fallback.as_deref(), &tiles, complete);
                if let Err(message) =
                    present_raw_plane_tiles(&canvas_element, width, height, &draw_tiles, true)
                {
                    pane_session.fail(token, &identity, message.clone());
                    error.set(Some(message.to_string()));
                    return;
                }
                error.set(None);
                if complete {
                    last_presented.set_value(Some(PresentedRawPlane {
                        identity: identity.clone(),
                        tiles,
                    }));
                    let next_pins = desired
                        .iter()
                        .map(|request| draw_cache.pin(request))
                        .collect();
                    let _ = pinned.try_update_value(|current| *current = next_pins);
                    pane_session.presenting(token, &identity);
                    return;
                }
                pane_session.refining(token, &identity);
                batch_chunks = RAW_BULK_BATCH_CHUNKS;
                gloo_timers::future::TimeoutFuture::new(0).await;
            }
        });
    });
    view! {
        <canvas class="raw-plane-canvas" node_ref=canvas></canvas>
        {move || error.get().map(|message| view! {
            <div class="pane-empty raw-plane-error">{message}</div>
        })}
    }
}

#[component]
fn AnalysisRawPlaneCanvas(controller: PlanePaneController) -> impl IntoView {
    let session = expect_context::<Session>();
    let plane = controller.plane;
    let ImageViewState {
        descriptor,
        dataset_route,
        layers,
        windows,
        focus,
        zoom,
        cut,
        timepoint,
        label_summaries,
        label_preferences,
    } = controller.image;
    let authority = crate::dataset_workspace::DatasetAuthority {
        origin: session.origin.get_untracked(),
        source_id: descriptor.source_id.clone(),
        dataset_id: newvolim_protocol::CanonicalDatasetId::new(descriptor.dataset_id.clone())
            .expect("descriptor dataset id is canonical"),
        publication: descriptor.publication,
        source_revision: descriptor.source_revision.clone(),
    };
    session.bind_dataset_resource(authority.clone(), descriptor.clone());
    let (cache, label_cache, source_plan_cache) =
        session.dataset_caches(&authority).expect("bound resource");
    let pane_owner = StoredValue::new_local(crate::lifecycle::CancellationSource::new());
    on_cleanup(move || pane_owner.with_value(|owner| owner.cancel()));
    let pane_generation = js_sys::Date::now() as u64;
    let descriptor = StoredValue::new(descriptor);
    let source = Signal::derive_local(move || {
        let descriptor = descriptor.get_value();
        let preferences = label_preferences.get();
        let labels = label_summaries
            .get()
            .into_iter()
            .filter_map(|summary| {
                let preference = preferences.get(&summary.name).copied().unwrap_or_default();
                preference.visible.then_some(RawLabelLayer {
                    summary,
                    opacity: preference.opacity as f32,
                    outline: preference.outline,
                    isolate: false,
                    selected: HashSet::new(),
                    hovered: HashSet::new(),
                    color_domain: None,
                    identity_generation: None,
                })
            })
            .collect();
        let _ = session.layout_tick.get();
        Some((
            RawPlaneState {
                tab_id: crate::app::DatasetTabId {
                    authority: authority.clone(),
                    tab_generation: std::num::NonZeroU64::new(pane_generation.max(1))
                        .expect("analysis pane generation is nonzero"),
                },
                origin: session.origin.get_untracked(),
                dataset: dataset_route.clone(),
                canonical_dataset_id: newvolim_protocol::CanonicalDatasetId::new(
                    descriptor.dataset_id.clone(),
                )
                .ok()?,
                publication: descriptor.publication,
                source_revision: descriptor.source_revision,
                render_client: api::render_client()?,
                label_content_revision: 0,
                label_presentation_revision: 0,
                shape_xyz: descriptor.voxel_shape_xyz,
                pyramid_shapes_xyz: descriptor.pyramid_shapes_xyz,
                spacing_xyz: descriptor.voxel_spacing_xyz,
                layers: layers.get(),
                windows: windows.get(),
                focus: focus.get(),
                zoom: zoom.get(),
                timepoint: timepoint.get(),
                batch_generation: pane_generation,
                render_stream: newvolim_protocol::RenderStreamId::analysis_pane(
                    controller.pane_id.0,
                ),
                owner_token: Some(pane_owner.with_value(|owner| owner.token())),
                cache: cache.clone(),
                labels,
                label_cache: label_cache.clone(),
                source_plan_cache: source_plan_cache.clone(),
            },
            cut.get(),
        ))
    });
    view! { <RawPlaneSurface plane=plane source=source/> }
}

#[component]
fn ImagePaneCore(controller: PlanePaneController) -> impl IntoView {
    let session = expect_context::<Session>();
    let pane_id = controller.pane_id;
    let image_controller = controller.clone();
    let ImageViewState {
        descriptor,
        focus,
        zoom,
        cut,
        ..
    } = controller.image;
    let descriptor = StoredValue::new(descriptor);
    let node_ref = NodeRef::<leptos::html::Div>::new();
    let layout_tick = RwSignal::new(0_u32);
    spawn_local(async move {
        gloo_timers::future::TimeoutFuture::new(0).await;
        layout_tick.update(|tick| *tick = tick.wrapping_add(1));
    });
    let viewport = move || -> Option<PlaneViewport> {
        let _ = layout_tick.get();
        let _ = session.layout_tick.get();
        let _ = session.presentation_store().analysis_split_ratio().get();
        let pane = node_ref.get()?;
        let rect = pane.get_bounding_client_rect();
        let descriptor = descriptor.get_value();
        PlaneViewport::new(
            Plane::Xy,
            cut.get(),
            [rect.width(), rect.height()],
            descriptor.voxel_shape_xyz,
            descriptor.voxel_spacing_xyz,
            focus.get(),
            zoom.get(),
        )
    };
    let drag = StoredValue::new(None::<(i32, i32, [f64; 3])>);
    let on_down = move |ev: web_sys::PointerEvent| {
        if ev.button() != 0 {
            return;
        }
        drag.set_value(Some((ev.client_x(), ev.client_y(), focus.get_untracked())));
        if let Some(target) = ev
            .current_target()
            .and_then(|value| value.dyn_into::<web_sys::Element>().ok())
        {
            let _ = target.set_pointer_capture(ev.pointer_id());
        }
        ev.prevent_default();
    };
    let on_move = move |ev: web_sys::PointerEvent| {
        let Some((x, y, start)) = drag.get_value() else {
            return;
        };
        if ev.buttons() & 1 == 0 {
            drag.set_value(None);
            return;
        }
        if let Some(current) = viewport() {
            let start_viewport = PlaneViewport::new(
                current.plane,
                current.cut,
                current.pane_size,
                current.shape_xyz,
                current.spacing_xyz,
                start,
                current.zoom,
            )
            .expect("the current viewport geometry is valid");
            focus.set(
                start_viewport
                    .focus_after_pan([f64::from(ev.client_x() - x), f64::from(ev.client_y() - y)]),
            );
        }
        ev.prevent_default();
    };
    let on_wheel = move |ev: web_sys::WheelEvent| {
        zoom.update(|value| *value = (*value * (-ev.delta_y() * 0.0015).exp()).max(0.05));
        ev.prevent_default();
    };
    let scale_bar = move || {
        let descriptor = descriptor.get_value();
        viewport()?.scale_bar(&descriptor.spatial_units_xyz)
    };
    view! {
        <div class="image-pane-core" data-pane-id=pane_id.0 node_ref=node_ref
            on:pointerdown=on_down on:pointermove=on_move
            on:pointerup=move |_| drag.set_value(None) on:pointercancel=move |_| drag.set_value(None)
            on:dragstart=move |ev: web_sys::DragEvent| ev.prevent_default() on:wheel=on_wheel>
            <AnalysisRawPlaneCanvas controller=image_controller/>
            <div class="image-pane-status">{move || {
                if descriptor.get_value().voxel_shape_xyz[2] > 1 {
                    format!("XY · Z {}", cut.get())
                } else {
                    "XY".to_owned()
                }
            }}</div>
            <div class="scale-bar-row">
                {move || scale_bar().map(|(width, label)| view! {
                    <div class="scale-bar" style:width=format!("{width}px")><span>{label}</span></div>
                })}
            </div>
        </div>
    }
}

fn source_object_pane() -> impl IntoView {
    let session = expect_context::<Session>();
    let descriptor = RwSignal::new(None::<DatasetImageDescriptor>);
    let layers = RwSignal::new(Vec::<LayerChannelSummary>::new());
    let windows = RwSignal::new(HashMap::<(u64, usize), [f64; 2]>::new());
    let label_summaries = RwSignal::new(Vec::<LabelSummary>::new());
    let label_preferences = RwSignal::new(HashMap::<String, AnalysisLabelPreference>::new());
    let labels_loading = RwSignal::new(false);
    let labels_error = RwSignal::new(None::<String>);
    let automatic_display = RwSignal::new(true);
    let display_epoch = RwSignal::new(0_u64);
    let focus = RwSignal::new([0.0; 3]);
    let zoom = RwSignal::new(1.0_f64);
    let cut = RwSignal::new(0_u32);
    let timepoint = RwSignal::new(0_u32);
    let pane_id = session.allocate_pane_id();
    let requested_dataset = StoredValue::new(None::<AnalysisImageRequestKey>);
    let feature_request = RequestAuthority::<AnalysisImageRequestKey>::new();
    let descriptor_request = RequestAuthority::<AnalysisImageRequestKey>::new();
    on_cleanup({
        let feature_request = feature_request.clone();
        let descriptor_request = descriptor_request.clone();
        move || {
            feature_request.retire();
            descriptor_request.retire();
        }
    });
    let descriptor_error = RwSignal::new(None::<String>);
    let descriptor_retry = RwSignal::new(0_u32);
    let fitted_object = StoredValue::new(None::<ObjectRef>);

    let fit_selected = move || {
        let (Some(point), Some(image)) = (
            session.analysis.selected_object.get_untracked(),
            descriptor.get_untracked(),
        ) else {
            return;
        };
        let locator = point.locator;
        focus.set(locator.centroid_xyz);
        cut.set(
            locator.centroid_xyz[2]
                .round()
                .clamp(0.0, f64::from(image.voxel_shape_xyz[2].saturating_sub(1)))
                as u32,
        );
        timepoint.set(
            point
                .object
                .timepoint
                .unwrap_or(0)
                .min(image.timepoint_count.saturating_sub(1)),
        );
        let object_width = (locator.bounds_max_xyz[0] - locator.bounds_min_xyz[0]).max(1.0) * 1.5;
        let object_height = (locator.bounds_max_xyz[1] - locator.bounds_min_xyz[1]).max(1.0) * 1.5;
        zoom.set(
            (f64::from(image.voxel_shape_xyz[0]) / object_width)
                .min(f64::from(image.voxel_shape_xyz[1]) / object_height)
                .max(0.05),
        );
        fitted_object.set_value(Some(point.object));
    };

    Effect::new(move |_| {
        let _ = descriptor_retry.get();
        let Some(point) = session.analysis.selected_object.get() else {
            descriptor.set(None);
            descriptor_error.set(None);
            label_summaries.set(Vec::new());
            labels_loading.set(false);
            labels_error.set(None);
            requested_dataset.set_value(None);
            return;
        };
        let origin = session.origin.get();
        let request_key = match analysis_image_request_key(
            origin,
            session.connection_generation.get_value(),
            &point.object,
            &session.catalog.get(),
        ) {
            Ok(key) => key,
            Err(message) => {
                feature_request.retire();
                descriptor_request.retire();
                requested_dataset.set_value(None);
                descriptor.set(None);
                labels_loading.set(false);
                descriptor_error.set(Some(message));
                return;
            }
        };
        let dataset_route = request_key.route_token();
        if requested_dataset.get_value().as_ref() != Some(&request_key) {
            feature_request.retire();
            descriptor_request.retire();
            requested_dataset.set_value(Some(request_key.clone()));
            descriptor.set(None);
            descriptor_error.set(None);
            label_summaries.set(Vec::new());
            labels_loading.set(true);
            labels_error.set(None);
            let feature_target =
                api::route_target::<newvolim_api_contracts::endpoints::LegacyDatasetFeatures>(
                    &request_key.origin,
                    &newvolim_api_contracts::endpoints::DatasetPath {
                        dataset: dataset_route.clone(),
                    },
                    &newvolim_protocol::NoParameters {},
                );
            let Ok(feature_ticket) = feature_request.issue(request_key.clone()) else {
                return;
            };
            let feature_authority = feature_request.clone();
            spawn_local(async move {
                match match feature_target {
                    Ok(target) => get_route_abortable(&target, feature_ticket.signal()).await,
                    Err(error) => Err(error.into()),
                } {
                    Ok(manifest) if feature_authority.finish(&feature_ticket) => {
                        // Preferences deliberately live outside this dataset's summaries. A
                        // same-named label therefore inherits its previous display choices.
                        label_preferences.update(|preferences| {
                            for summary in &manifest.labels {
                                preferences.entry(summary.name.clone()).or_default();
                            }
                        });
                        label_summaries.set(manifest.labels);
                        labels_loading.set(false);
                    }
                    Ok(_) => {}
                    Err(message) if feature_authority.finish(&feature_ticket) => {
                        labels_loading.set(false);
                        labels_error.set(Some(message.to_string()));
                    }
                    Err(_) => {}
                }
            });
            let analysis_origin = request_key.origin.clone();
            let descriptor_key = request_key.clone();
            let cached = session.analysis.cached_image_descriptor(&descriptor_key);
            if let Some(cached) = cached {
                set_analysis_descriptor_display(
                    &cached,
                    automatic_display.get_untracked(),
                    layers,
                    windows,
                    display_epoch,
                );
                descriptor.set(Some(cached));
            } else {
                let target = api::route_target::<
                    newvolim_api_contracts::endpoints::LegacyDatasetImageDescriptor,
                >(
                    &analysis_origin,
                    &newvolim_api_contracts::endpoints::DatasetPath {
                        dataset: dataset_route.clone(),
                    },
                    &newvolim_protocol::NoParameters {},
                );
                let Ok(descriptor_ticket) = descriptor_request.issue(request_key) else {
                    return;
                };
                let descriptor_authority = descriptor_request.clone();
                spawn_local(async move {
                    match match target {
                        Ok(target) => {
                            get_route_abortable(&target, descriptor_ticket.signal()).await
                        }
                        Err(error) => Err(error.into()),
                    } {
                        Ok(image) if descriptor_authority.finish(&descriptor_ticket) => {
                            let matches = descriptor_key
                                .dataset_authority()
                                .is_ok_and(|authority| authority.matches_descriptor(&image));
                            if !matches {
                                session
                                    .fail("Image descriptor authority did not match its request");
                                return;
                            }
                            session.analysis.apply(
                                crate::app::AnalysisCommand::ImageDescriptorCached {
                                    key: descriptor_key,
                                    descriptor: image.clone(),
                                },
                            );
                            set_analysis_descriptor_display(
                                &image,
                                automatic_display.get_untracked(),
                                layers,
                                windows,
                                display_epoch,
                            );
                            descriptor.set(Some(image));
                        }
                        Ok(_) => {}
                        Err(message) if descriptor_authority.finish(&descriptor_ticket) => {
                            descriptor_error.set(Some(message.to_string()));
                            session.fail(message.to_string());
                        }
                        Err(_) => {}
                    }
                });
            }
        }
        if descriptor.get().is_some() && fitted_object.get_value().as_ref() != Some(&point.object) {
            fit_selected();
        }
    });

    view! {
        <Show when=move || session.analysis.selected_object.get().is_some() fallback=|| view! {
            <p>"Select a point in the embedding to inspect its source object."</p>
        }>
            {move || {
                let point = session.analysis.selected_object.get()?;
                let collection = session.analysis.selected_collection.get()?;
                let collection_id = collection.id.0.clone();
                let collection_created_at_ms = collection.provenance.created_at_ms;
                let dataset = point.object.dataset_id.0.clone();
                let open_dataset = point.object.authority.as_ref()
                    .map(|authority| crate::catalog::CatalogDatasetKey {
                        source_id: authority.source_id.clone(),
                        dataset_id: authority.dataset_id.clone(),
                    }).or_else(|| requested_dataset.get_value().and_then(|key| Some(crate::catalog::CatalogDatasetKey {
                        source_id: key.source_id,
                        dataset_id: newvolim_protocol::CanonicalDatasetId::new(key.dataset_id).ok()?,
                    })));
                let open_dataset_disabled = open_dataset.clone();
                let open_dataset_click = open_dataset;
                let open_authority = requested_dataset
                    .get_value()
                    .and_then(|key| key.dataset_authority().ok());
                let open_authority_disabled = open_authority.clone();
                let gallery_collection_id = StoredValue::new(collection_id);
                let image_metadata = collection.sources.iter()
                    .find(|source| source.dataset_id == point.object.dataset_id)
                    .map(|source| source.image_metadata.iter().map(|(key, value)| {
                        let label = value.display_name().unwrap_or(key).to_owned();
                        let mut text = metadata_property_text(value);
                        if let Some(unit) = value.unit() { text.push(' '); text.push_str(unit); }
                        (label, text)
                    }).collect::<Vec<_>>())
                    .unwrap_or_default();
                let has_image_metadata = !image_metadata.is_empty();
                let image_metadata = StoredValue::new(image_metadata);
                Some(view! {
                    <div class="source-object-heading">
                        <span><strong>{dataset}</strong>{format!(" · object {}", point.object.object_id)}</span>
                        <button class="plain-button" disabled=move || descriptor.get().is_none() || open_dataset_disabled.is_none() || open_authority_disabled.is_none() on:click=move |_| {
                            if let (Some(_image), Some(dataset), Some(authority)) = (descriptor.get_untracked(), open_dataset_click.clone(), open_authority.clone()) {
                                session.open_from_image_view(PendingImageView {
                                    dataset, authority, focus: focus.get_untracked(), zoom: zoom.get_untracked(),
                                    cut: cut.get_untracked(), timepoint: timepoint.get_untracked(),
                                    layers: layers.get_untracked(), windows: windows.get_untracked(),
                                });
                            }
                        }>"Open dataset"</button>
                    </div>
                    <div class="source-image-toolbar">
                        <button class="plain-button" on:click=move |_| fit_selected()>"Fit object"</button>
                        <button class="plain-button" class:active=move || automatic_display.get()
                            aria-pressed=move || automatic_display.get().to_string()
                            title="Use each source image's own channel colors and contrast"
                            on:click=move |_| {
                                let enabled = !automatic_display.get_untracked();
                                automatic_display.set(enabled);
                                if enabled {
                                    if let Some(image) = descriptor.get_untracked() {
                                        set_analysis_descriptor_display(
                                            &image, true, layers, windows, display_epoch,
                                        );
                                    }
                                }
                            }>"Auto color"</button>
                        <Show when=move || descriptor.get().is_some_and(|image| image.voxel_shape_xyz[2] > 1)>
                            <button class="plain-button" on:click=move |_| cut.update(|value| *value = value.saturating_sub(1))>"− Z"</button>
                            <input type="range" aria-label="Z plane" min="0" max=move || descriptor.get().map(|image| image.voxel_shape_xyz[2].saturating_sub(1)).unwrap_or(0).to_string()
                                prop:value=move || cut.get().to_string() on:input=move |ev| if let Ok(value) = event_target_value(&ev).parse() { cut.set(value); }/>
                            <button class="plain-button" on:click=move |_| if let Some(image) = descriptor.get_untracked() {
                                cut.update(|value| *value = value.saturating_add(1).min(image.voxel_shape_xyz[2].saturating_sub(1)));
                            }>"Z +"</button>
                            <span>{move || format!("Z {}", cut.get())}</span>
                        </Show>
                        <Show when=move || descriptor.get().is_some_and(|image| image.timepoint_count > 1)>
                            <span>"T"</span>
                            <input type="range" aria-label="Timepoint" min="0"
                                max=move || descriptor.get().map(|image| image.timepoint_count.saturating_sub(1)).unwrap_or(0).to_string()
                                prop:value=move || timepoint.get().to_string()
                                on:input=move |ev| {
                                    let parsed: Result<u32, _> = event_target_value(&ev).parse();
                                    if let (Ok(value), Some(image)) = (parsed, descriptor.get_untracked()) {
                                        timepoint.set(value.min(image.timepoint_count.saturating_sub(1)));
                                    }
                                }/>
                            <span>{move || format!("{} / {}", timepoint.get(), descriptor.get().map(|image| image.timepoint_count.saturating_sub(1)).unwrap_or(0))}</span>
                        </Show>
                        <span>{move || format!("{:.2}×", zoom.get())}</span>
                    </div>
                    <Show when=move || descriptor.get().is_some() fallback=move || view! {
                        <div class="analysis-loading">
                            {move || if let Some(message) = descriptor_error.get() {
                                view! {
                                    <div class="source-image-error" role="alert">
                                        <span>{message}</span>
                                        <button class="plain-button" on:click=move |_| {
                                            requested_dataset.set_value(None);
                                            descriptor_error.set(None);
                                            descriptor_retry.update(|value| *value = value.wrapping_add(1));
                                        }>"Retry"</button>
                                    </div>
                                }.into_any()
                            } else {
                                view! { <><span class="busy">"●"</span>" Loading source image…"</> }.into_any()
                            }}
                        </div>
                    }>
                        {move || descriptor.get().map(|descriptor| view! {
                            <ImagePaneCore controller={PlanePaneController {
                                pane_id,
                                plane: Plane::Xy,
                                image: ImageViewState {
                                    descriptor,
                                    dataset_route: requested_dataset
                                        .get_value()
                                        .map(|key| key.route_token())
                                        .unwrap_or_default(),
                                    layers,
                                    windows,
                                    label_summaries,
                                    label_preferences,
                                    focus,
                                    zoom,
                                    cut,
                                    timepoint,
                                },
                            }}/>
                        })}
                    </Show>
                    <details class="analysis-channels">
                        <summary>{move || format!("Channels ({})", layers.get().iter().map(|layer| layer.channels.len()).sum::<usize>())}</summary>
                        <For each=move || { layers.get().into_iter().flat_map(|layer| {
                            let epoch = display_epoch.get();
                            let id = layer.layer_id;
                            layer.channels.into_iter().map(move |channel| (epoch, id, channel))
                        }).collect::<Vec<_>>() } key=|(epoch, layer, channel)| (*epoch, *layer, channel.source_index)
                            children=move |(_, layer, channel)| view! { <AnalysisChannelRow layer_id=layer channel=channel layers=layers windows=windows/> }/>
                    </details>
                    <details class="analysis-labels">
                        <summary>{move || if labels_loading.get() {
                            "Labels (loading…)".to_owned()
                        } else {
                            format!("Labels ({})", label_summaries.get().len())
                        }}</summary>
                        {move || labels_error.get().map(|message| view! { <div class="warning">{message}</div> })}
                        <For each=move || label_summaries.get() key=|summary| summary.name.clone()
                            children=move |summary| {
                                let name = summary.name.clone();
                                let visible_read = name.clone();
                                let visible_write = name.clone();
                                let opacity_read = name.clone();
                                let opacity_write = name.clone();
                                let outline_read = name.clone();
                                let outline_write = name.clone();
                                view! {
                                    <div class="analysis-label-row">
                                        <label class="analysis-label-title">
                                            <input type="checkbox"
                                                prop:checked=move || label_preferences.get().get(&visible_read).copied().unwrap_or_default().visible
                                                on:change=move |ev| label_preferences.update(|preferences| {
                                                    preferences.entry(visible_write.clone()).or_default().visible = event_target_checked(&ev);
                                                })/>
                                            <span>{name}</span>
                                        </label>
                                        <label class="slider-row"><span>"Opacity"</span>
                                            <input type="range" min="0" max="100"
                                                prop:value=move || (label_preferences.get().get(&opacity_read).copied().unwrap_or_default().opacity * 100.0).round().to_string()
                                                on:input=move |ev| {
                                                    if let Ok(value) = event_target_value(&ev).parse::<f64>() {
                                                        label_preferences.update(|preferences| {
                                                            preferences.entry(opacity_write.clone()).or_default().opacity = (value / 100.0).clamp(0.0, 1.0);
                                                        });
                                                    }
                                                }/>
                                        </label>
                                        <label><input type="checkbox"
                                            prop:checked=move || label_preferences.get().get(&outline_read).copied().unwrap_or_default().outline
                                            on:change=move |ev| label_preferences.update(|preferences| {
                                                preferences.entry(outline_write.clone()).or_default().outline = event_target_checked(&ev);
                                            })/>" Outlines"</label>
                                    </div>
                                }
                            }/>
                    </details>
                    <dl class="source-object-details">
                        <dt>"Table"</dt><dd>{point.object.table_id.0}</dd>
                        <dt>"Identity"</dt><dd>{point.object.identity_domain.0}</dd>
                        <dt>"Centre"</dt><dd>{format!("{:.1}, {:.1}, {:.1}", point.locator.centroid_xyz[0], point.locator.centroid_xyz[1], point.locator.centroid_xyz[2])}</dd>
                    </dl>
                    <Show when=move || has_image_metadata>
                        <dl class="source-object-details source-image-metadata">
                            <For each=move || image_metadata.get_value() key=|(label, _)| label.clone()
                                children=|(label, value)| view! { <dt>{label}</dt><dd>{value}</dd> }/>
                        </dl>
                    </Show>
                    {move || session.analysis.located_object.get().and_then(|located| located.stale.then(|| view! {
                        <div class="warning">"Source measurements changed after this collection was built. Rebuild this source partition before bulk operations."</div>
                    }))}
                    <Show when=move || { session.analysis.selected_objects.get().len() > 1 }>
                        <div class="analysis-crop-gallery">
                            <strong>{move || format!("{} selected", session.analysis.selected_objects.get().len())}</strong>
                            <div><For each=move || { session.analysis.selected_objects.get().into_iter().take(24).collect::<Vec<_>>() } key=|point| point.object.clone() children=move |point| {
                                let object = point.object.clone();
                                let label = format!("{} · {}", object.dataset_id.0, object.object_id);
                                let url = collection_object_crop_url(&session.origin.get_untracked(), &gallery_collection_id.get_value(), collection_created_at_ms, &object, &point.source_revision, 256, [0.0, 1.0], false);
                                view! { <button title=label on:click=move |_| session.select_analysis_point(point.clone(), false)><img src=url alt="Selected object crop"/></button> }
                            }/></div>
                        </div>
                    </Show>
                })
            }}
        </Show>
    }
}
