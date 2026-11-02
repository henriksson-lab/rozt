//! Plate feature views.
use crate::api::{
    dataset_thumbnail_url, GateDefinition, GatePlotKind, GatePlotRequest, GatePlotResponse,
    PlateDetail, PlateWell,
};
use crate::app::application::session::Session;
use crate::app::core::request_authority::RequestAuthority;
use crate::app::services::http_client::{get_route_abortable, post_route_abortable};
use crate::app::services::plate_store::PlateDisplayMode;
use crate::workspace_route::{update_workspace_url, WorkspacePage};
use leptos::prelude::*;
use leptos::task::spawn_local;
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

#[derive(Clone, Debug, Eq, PartialEq)]
struct PlateStatisticCatalogKey {
    origin: String,
    connection_generation: u64,
    plate_id: String,
    sources: Vec<(String, String, String)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PlateStatisticPlotKey {
    catalog: PlateStatisticCatalogKey,
    column: String,
    x_range: Option<[u64; 2]>,
}

fn plate_well_metric(well: &PlateWell, mode: PlateDisplayMode) -> Option<u64> {
    let values = well
        .fields
        .iter()
        .flat_map(|field| &field.tracking)
        .filter_map(|result| match mode {
            PlateDisplayMode::Detections => result.detections,
            PlateDisplayMode::Tracks => result.tracks,
            _ => None,
        });
    let mut seen = false;
    let total = values.fold(0_u64, |total, value| {
        seen = true;
        total.saturating_add(value)
    });
    seen.then_some(total)
}

fn plate_well_key(row: &str, column: &str) -> String {
    format!("{row}\u{1f}{column}")
}

fn format_plate_statistic(value: f64) -> String {
    if value.abs() >= 10_000.0 || (value != 0.0 && value.abs() < 0.01) {
        format!("{value:.2e}")
    } else {
        format!("{value:.2}")
    }
}

#[component]
fn PlateThumbnail(dataset: String, size: u32) -> impl IntoView {
    let session = expect_context::<Session>();
    let loaded = RwSignal::new(false);
    let failed = RwSignal::new(false);
    let source = dataset_thumbnail_url(&session.origin.get_untracked(), &dataset, size);
    view! {
        <span class="plate-thumbnail">
            <Show when=move || !loaded.get() && !failed.get()>
                <span class="plate-thumbnail-status"><span class="busy">"●"</span>" Loading…"</span>
            </Show>
            <Show when=move || failed.get()>
                <span class="plate-missing">"No preview"</span>
            </Show>
            <img
                loading="lazy"
                alt=""
                src=source
                class:pending=move || !loaded.get()
                on:load=move |_| loaded.set(true)
                on:error=move |_| failed.set(true)
            />
        </span>
    }
}

#[component]
pub(in crate::app) fn PlatesPage() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <div class="plates-page">
            <Show when=move || session.plate.selected.get().is_some() fallback=move || view! {
                <div class="plate-catalog-header">
                    <div><h1>"Plates"</h1><p>"Open a plate to inspect its layout. Image data is loaded only when miniature view is selected."</p></div>
                    <button class="plain-button" on:click=move |_| session.show_plates()>"Refresh list"</button>
                </div>
                <Show when=move || session.catalog.get().plates.is_empty()>
                    <div class="plates-empty">"No OME-Zarr plates were found under the configured roots."</div>
                </Show>
                <div class="plate-catalog">
                    <For each=move || session.catalog.get().plates key=|plate| plate.id.clone() children=move |plate| {
                        let id = plate.id.clone();
                        let fields = plate.maximum_field_count.map(|count| format!(" · up to {count} fields/well")).unwrap_or_default();
                        view! {
                            <button class="plate-card" on:click=move |_| session.open_plate(id.clone())>
                                <strong>{plate.name}</strong>
                                <span>{plate.path.join("/")}</span>
                                <span>{format!("{} × {} · {} populated wells{} · {} acquisition{}",
                                    plate.row_count, plate.column_count, plate.well_count, fields,
                                    plate.acquisition_count, if plate.acquisition_count == 1 { "" } else { "s" })}</span>
                            </button>
                        }
                    }/>
                </div>
            }>
                {move || session.plate.selected.get().map(|plate| view! { <PlateWorkspace plate=plate/> })}
            </Show>
            <Show when=move || session.plate.loading.get()><div class="plate-loading"><span class="busy">"●"</span>" Loading plate metadata…"</div></Show>
            <Show when=move || session.plate.error.get().is_some()><div class="error">{move || session.plate.error.get().unwrap_or_default()}</div></Show>
        </div>
    }
}

#[component]
fn PlateWorkspace(plate: PlateDetail) -> impl IntoView {
    let session = expect_context::<Session>();
    let plate_for_grid = plate.clone();
    let plate_for_inspector = plate.clone();
    let statistic_columns = RwSignal::new(Vec::<String>::new());
    let statistic_column = RwSignal::new(String::new());
    let statistic_ranges = RwSignal::new(HashMap::<String, [f64; 2]>::new());
    let statistic_plots = RwSignal::new(HashMap::<String, GatePlotResponse>::new());
    let statistic_selected_wells = RwSignal::new(Vec::<String>::new());
    let statistic_loading = RwSignal::new(false);
    let statistic_catalog_loading = RwSignal::new(false);
    let statistic_error = RwSignal::new(None::<String>);
    let statistic_plate_id = StoredValue::new(plate.id.clone());
    let catalog_authority = RequestAuthority::<PlateStatisticCatalogKey>::new();
    let plot_authority = RequestAuthority::<PlateStatisticPlotKey>::new();
    on_cleanup(move || {
        catalog_authority.retire();
        plot_authority.retire();
    });
    let statistic_sources = Rc::new(
        plate
            .wells
            .iter()
            .flat_map(|well| {
                well.fields.iter().flat_map(|field| {
                    field.tracking.iter().map(|tracking| {
                        (
                            plate_well_key(&well.row, &well.column),
                            tracking.dataset.clone(),
                            tracking.objects.clone(),
                        )
                    })
                })
            })
            .collect::<Vec<_>>(),
    );
    let statistic_well_count = statistic_sources
        .iter()
        .map(|(well, _, _)| well)
        .collect::<HashSet<_>>()
        .len();
    let catalog_sources = Rc::clone(&statistic_sources);
    Effect::new(move |_| {
        if session.plate.display.get() != PlateDisplayMode::Statistics
            || !statistic_columns.get().is_empty()
            || statistic_catalog_loading.get()
        {
            return;
        }
        if catalog_sources.is_empty() {
            statistic_error.set(Some("This plate has no object measurements.".into()));
            return;
        }
        statistic_catalog_loading.set(true);
        statistic_error.set(None);
        let origin = session.origin.get_untracked();
        let sources = Rc::clone(&catalog_sources);
        let key = PlateStatisticCatalogKey {
            origin: origin.clone(),
            connection_generation: session.request_authority().connection_generation(),
            plate_id: statistic_plate_id.get_value(),
            sources: sources.as_ref().clone(),
        };
        let Ok(ticket) = catalog_authority.issue(key) else {
            return;
        };
        let request_authority = catalog_authority;
        spawn_local(async move {
            let mut common: Option<HashMap<String, [f64; 2]>> = None;
            let mut failures = 0usize;
            for (_, dataset, objects) in sources.iter() {
                let target = crate::api::core::route_target::<
                    newvolim_api_contracts::endpoints::DatasetFeatures,
                >(
                    &origin,
                    &newvolim_api_contracts::endpoints::DatasetPath {
                        dataset: dataset.clone(),
                    },
                    &newvolim_protocol::NoParameters {},
                );
                let Ok(manifest) = (match target {
                    Ok(target) => get_route_abortable(&target, ticket.signal()).await,
                    Err(error) => Err(error.into()),
                }) else {
                    failures += 1;
                    continue;
                };
                let current = manifest
                    .objects
                    .into_iter()
                    .find(|summary| summary.name == *objects)
                    .map(|summary| {
                        summary
                            .columns
                            .into_iter()
                            .filter_map(|column| {
                                column.numeric.then_some((column.name, column.range?))
                            })
                            .collect::<HashMap<_, _>>()
                    })
                    .unwrap_or_default();
                if let Some(common) = &mut common {
                    common.retain(|name, range| {
                        let Some(next) = current.get(name) else {
                            return false;
                        };
                        range[0] = range[0].min(next[0]);
                        range[1] = range[1].max(next[1]);
                        true
                    });
                } else {
                    common = Some(current);
                }
            }
            if !request_authority.finish(&ticket) {
                return;
            }
            let ranges = common.unwrap_or_default();
            let mut columns = ranges.keys().cloned().collect::<Vec<_>>();
            columns.sort();
            let preferred = columns
                .iter()
                .find(|name| {
                    let name = name.to_ascii_lowercase();
                    (name.contains("fluor") || name.contains("intensity") || name.contains("mean"))
                        && !matches!(name.as_str(), "x" | "y" | "z")
                })
                .cloned()
                .or_else(|| columns.first().cloned());
            statistic_ranges.set(ranges);
            statistic_columns.set(columns);
            if let Some(column) = preferred {
                statistic_column.set(column);
            } else {
                statistic_error.set(Some("The wells have no numeric property in common.".into()));
            }
            if failures > 0 {
                statistic_error.set(Some(format!(
                    "Could not read measurements from {failures} wells."
                )));
            }
            statistic_catalog_loading.set(false);
        });
    });
    let plot_sources = Rc::clone(&statistic_sources);
    Effect::new(move |_| {
        if session.plate.display.get() != PlateDisplayMode::Statistics {
            return;
        }
        let column = statistic_column.get();
        if column.is_empty() {
            return;
        }
        let x_range = statistic_ranges.get().get(&column).copied();
        statistic_plots.set(HashMap::new());
        statistic_loading.set(true);
        statistic_error.set(None);
        let origin = session.origin.get_untracked();
        let sources = Rc::clone(&plot_sources);
        let catalog = PlateStatisticCatalogKey {
            origin: origin.clone(),
            connection_generation: session.request_authority().connection_generation(),
            plate_id: statistic_plate_id.get_value(),
            sources: sources.as_ref().clone(),
        };
        let key = PlateStatisticPlotKey {
            catalog,
            column: column.clone(),
            x_range: x_range.map(|range| range.map(f64::to_bits)),
        };
        let Ok(ticket) = plot_authority.issue(key) else {
            return;
        };
        let request_authority = plot_authority;
        spawn_local(async move {
            let mut failures = 0usize;
            for (well, dataset, objects) in sources.iter() {
                let request = GatePlotRequest {
                    kind: GatePlotKind::Histogram,
                    x: column.clone(),
                    y: None,
                    color: None,
                    x_range,
                    bins: 48,
                    gate: GateDefinition::default(),
                };
                let target = crate::api::core::route_target::<
                    newvolim_api_contracts::endpoints::ObjectGatePlot,
                >(
                    &origin,
                    &newvolim_api_contracts::endpoints::DatasetObjectsPath {
                        dataset: dataset.clone(),
                        objects: objects.clone(),
                    },
                    &newvolim_protocol::NoParameters {},
                );
                match match target {
                    Ok(target) => post_route_abortable(&target, &request, ticket.signal()).await,
                    Err(error) => Err(error.into()),
                } {
                    Ok(plot) if request_authority.accepts(&ticket) => {
                        statistic_plots.update(|plots| {
                            plots.insert(well.clone(), plot);
                        });
                    }
                    Ok(_) => return,
                    Err(_) => failures += 1,
                }
            }
            if request_authority.finish(&ticket) {
                statistic_loading.set(false);
                if failures > 0 {
                    statistic_error.set(Some(format!(
                        "{failures} well{} did not contain this property.",
                        if failures == 1 { "" } else { "s" }
                    )));
                }
            }
        });
    });
    view! {
        <div class="plate-workspace">
            <header class="plate-workspace-header">
                <button class="plain-button" on:click=move |_| {
                    session.plate.apply(crate::app::services::plate_store::PlateCommand::Closed);
                    update_workspace_url(WorkspacePage::Plates, None, None);
                }>"← All plates"</button>
                <div class="plate-heading"><h1>{plate.name.clone()}</h1><span>{plate.path.join("/")}</span></div>
                <label>"Display"
                    <select on:change=move |ev| session.plate.apply(crate::app::services::plate_store::PlateCommand::DisplayChosen(match event_target_value(&ev).as_str() {
                        "none" => PlateDisplayMode::None,
                        "layout" => PlateDisplayMode::Layout,
                        "miniatures" => PlateDisplayMode::Miniatures,
                        "detections" => PlateDisplayMode::Detections,
                        "tracks" => PlateDisplayMode::Tracks,
                        "statistics" => PlateDisplayMode::Statistics,
                        "qc" => PlateDisplayMode::Qc,
                        _ => PlateDisplayMode::None,
                    }))>
                        <option value="none" selected=move || session.plate.display.get() == PlateDisplayMode::None>"None"</option>
                        <option value="layout" selected=move || session.plate.display.get() == PlateDisplayMode::Layout>"Field count"</option>
                        <option value="miniatures" selected=move || session.plate.display.get() == PlateDisplayMode::Miniatures>"Miniature images"</option>
                        <option value="detections" selected=move || session.plate.display.get() == PlateDisplayMode::Detections>"Detections"</option>
                        <option value="tracks" selected=move || session.plate.display.get() == PlateDisplayMode::Tracks>"Tracks"</option>
                        <option value="statistics" selected=move || session.plate.display.get() == PlateDisplayMode::Statistics>"Measured property"</option>
                        <option value="qc" selected=move || session.plate.display.get() == PlateDisplayMode::Qc>"QC"</option>
                    </select>
                </label>
                <Show when=move || session.plate.display.get() == PlateDisplayMode::Statistics>
                    <label>"Property"
                        <select disabled=move || statistic_columns.get().is_empty() on:change=move |ev| statistic_column.set(event_target_value(&ev))>
                            {move || statistic_columns.get().into_iter().map(|column| {
                                let selected_column = column.clone();
                                let label = column.clone();
                                view! { <option value=column prop:selected=move || statistic_column.get() == selected_column>{label}</option> }
                            }).collect_view()}
                        </select>
                    </label>
                    <span class="plate-statistic-average">{move || {
                        let means = statistic_plots.get().into_values().filter_map(|plot| plot.mean).collect::<Vec<_>>();
                        if means.is_empty() {
                            if statistic_loading.get() || statistic_catalog_loading.get() { "Plate average: loading…".into() } else { "Plate average: —".into() }
                        } else {
                            let average = means.iter().sum::<f64>() / means.len() as f64;
                            format!("Plate average {} · {}/{} wells", format_plate_statistic(average), means.len(), statistic_well_count)
                        }
                    }}</span>
                </Show>
            </header>
            <div class="plate-display-hint">{move || format!("{} Arrow keys move between populated wells.", match session.plate.display.get() {
                PlateDisplayMode::None => "Select a display when you want images or values inside the wells.",
                PlateDisplayMode::Layout => "Each populated well shows its number of image fields (sites).",
                PlateDisplayMode::Miniatures => "Each populated well shows a miniature of its representative field.",
                PlateDisplayMode::Detections => "Colour and number show the total detections across the well's tracking results.",
                PlateDisplayMode::Tracks => "Colour and number show the total tracks across the well's tracking results.",
                PlateDisplayMode::Statistics => "Colour and number show the mean property value; Shift-click wells to compare histograms.",
                PlateDisplayMode::Qc => "A check means every declared field maps to a dataset; warnings show mapped/declared fields.",
            })}</div>
            <div class="plate-workspace-body">
                <div class="plate-grid-scroll">
                    {move || {
                        let plate = plate_for_grid.clone();
                        let mode = session.plate.display.get();
                        let statistics = statistic_plots.get();
                        let statistic_range = statistics.values().filter_map(|plot| plot.mean).fold(None::<[f64; 2]>, |range, value| Some(match range { Some([lo, hi]) => [lo.min(value), hi.max(value)], None => [value, value] }));
                        let maximum = plate.wells.iter().filter_map(|well| plate_well_metric(well, mode)).max().unwrap_or(1).max(1);
                        let header = view! { <tr><th class="plate-corner"></th>{plate.columns.iter().map(|column| view! { <th>{column.clone()}</th> }).collect_view()}</tr> };
                        let rows = plate.rows.iter().map(|row| {
                            let cells = plate.columns.iter().map(|column| {
                                let well = plate.wells.iter().find(|well| &well.row == row && &well.column == column).cloned();
                                let Some(well) = well else { return view! { <td class="plate-empty"></td> }.into_any(); };
                                let select_row = well.row.clone();
                                let select_column = well.column.clone();
                                let selected_row = well.row.clone();
                                let selected_column = well.column.clone();
                                let selection_key = plate_well_key(&well.row, &well.column);
                                let selected_key = selection_key.clone();
                                let click_key = selection_key.clone();
                                let metric = plate_well_metric(&well, mode);
                                let statistic = statistics.get(&plate_well_key(&well.row, &well.column)).and_then(|plot| plot.mean);
                                let metric_style = if mode == PlateDisplayMode::Statistics {
                                    statistic.zip(statistic_range).map(|(value, [lo, hi])| {
                                        let fraction = if hi > lo { (value - lo) / (hi - lo) } else { 1.0 };
                                        format!("background:rgba(233,69,96,{:.3})", 0.12 + 0.76 * fraction)
                                    }).unwrap_or_default()
                                } else {
                                    metric.map(|value| format!("background:rgba(233,69,96,{:.3})", 0.12 + 0.76 * value as f64 / maximum as f64)).unwrap_or_default()
                                };
                                let representative = well.fields.iter().find_map(|field| field.dataset.clone());
                                let title = format!("{}{} · {} field{}", well.row, well.column, well.fields.len(), if well.fields.len() == 1 { "" } else { "s" });
                                view! {
                                    <td class="plate-well" class:selected=move || {
                                        if session.plate.display.get() == PlateDisplayMode::Statistics && !statistic_selected_wells.get().is_empty() {
                                            statistic_selected_wells.get().contains(&selected_key)
                                        } else {
                                            session.plate.selected_well.get().as_ref() == Some(&(selected_row.clone(), selected_column.clone()))
                                        }
                                    } style=metric_style>
                                        <button title=title on:click=move |event: web_sys::MouseEvent| {
                                            session.plate.apply(crate::app::services::plate_store::PlateCommand::WellSelected(Some((select_row.clone(), select_column.clone()))));
                                            if session.plate.display.get_untracked() == PlateDisplayMode::Statistics {
                                                statistic_selected_wells.update(|selected| {
                                                    if event.shift_key() {
                                                        if let Some(index) = selected.iter().position(|well| well == &click_key) { selected.remove(index); }
                                                        else { selected.push(click_key.clone()); }
                                                    } else {
                                                        selected.clear();
                                                        selected.push(click_key.clone());
                                                    }
                                                });
                                            } else {
                                                statistic_selected_wells.set(Vec::new());
                                            }
                                        }>
                                            {match mode {
                                                PlateDisplayMode::None => view! { <span></span> }.into_any(),
                                                PlateDisplayMode::Miniatures => representative.map(|dataset| view! {
                                                    <PlateThumbnail dataset=dataset size=144/>
                                                }.into_any()).unwrap_or_else(|| view! { <span class="plate-missing">"No image"</span> }.into_any()),
                                                PlateDisplayMode::Detections | PlateDisplayMode::Tracks => view! { <span class="plate-metric">{metric.map(|value| value.to_string()).unwrap_or_else(|| "—".into())}</span> }.into_any(),
                                                PlateDisplayMode::Statistics => view! { <span class="plate-metric">{statistic.map(format_plate_statistic).unwrap_or_else(|| if statistic_loading.get() { "Loading…".into() } else { "—".into() })}</span> }.into_any(),
                                                PlateDisplayMode::Qc => {
                                                    let mapped = well.fields.iter().filter(|field| field.dataset.is_some()).count();
                                                    if mapped == well.fields.len() && mapped > 0 { view! { <span class="plate-ok">"✓"</span> }.into_any() }
                                                    else { view! { <span class="plate-warning">{format!("! {mapped}/{}", well.fields.len())}</span> }.into_any() }
                                                },
                                                PlateDisplayMode::Layout => view! { <span class="plate-field-count">{format!("{} field{}", well.fields.len(), if well.fields.len() == 1 { "" } else { "s" })}</span> }.into_any(),
                                            }}
                                        </button>
                                    </td>
                                }.into_any()
                            }).collect_view();
                            view! { <tr><th>{row.clone()}</th>{cells}</tr> }
                        }).collect_view();
                        view! { <table class:miniatures=mode == PlateDisplayMode::Miniatures class:metric=matches!(mode, PlateDisplayMode::Detections | PlateDisplayMode::Tracks) class="plate-grid">{header}{rows}</table> }
                    }}
                </div>
                <PlateWellInspector plate=plate_for_inspector statistics=statistic_plots statistic_column=statistic_column statistic_loading=statistic_loading statistic_catalog_loading=statistic_catalog_loading statistic_error=statistic_error statistic_selected_wells=statistic_selected_wells/>
            </div>
        </div>
    }
}

#[component]
fn PlateStatisticHistogram(
    column: String,
    series: Vec<(String, GatePlotResponse)>,
    loading: bool,
    error: Option<String>,
) -> impl IntoView {
    let missing = series.is_empty();
    let chart = (!series.is_empty()).then(|| {
        let maximum = series
            .iter()
            .flat_map(|(_, response)| response.histogram.iter().map(|bin| bin.count))
            .max()
            .unwrap_or(1)
            .max(1) as f64;
        let range = series[0].1.x_range;
        let colors = ["#e94560", "#38bdf8", "#f6c85f", "#65d58a", "#c084fc", "#fb923c"];
        let lines = series
            .iter()
            .enumerate()
            .map(|(series_index, (_, response))| {
                let count = response.histogram.len().max(1) as f64;
                let points = response.histogram.iter().enumerate().map(|(index, bin)| {
                    let x = (index as f64 + 0.5) * 300.0 / count;
                    let y = 96.0 - 92.0 * bin.count as f64 / maximum;
                    format!("{x:.2},{y:.2}")
                }).collect::<Vec<_>>().join(" ");
                let style = format!("stroke:{}", colors[series_index % colors.len()]);
                view! { <polyline points=points style=style/> }
            })
            .collect_view();
        let legend = series.iter().enumerate().map(|(index, (well, response))| {
            let color = colors[index % colors.len()];
            let mean = response.mean.map(format_plate_statistic).unwrap_or_else(|| "—".into());
            view! { <span><i style=format!("background:{color}")></i>{format!("{well}: mean {mean}")}</span> }
        }).collect_view();
        view! {
            <div class="plate-statistic-chart">
                <div><strong>{column}</strong><span>{format!("{} well{} · shared range", series.len(), if series.len() == 1 { "" } else { "s" })}</span></div>
                <svg viewBox="0 0 300 100" preserveAspectRatio="none">{lines}</svg>
                <div class="plate-statistic-range"><span>{format_plate_statistic(range[0])}</span><span>{format_plate_statistic(range[1])}</span></div>
                <div class="plate-statistic-legend">{legend}</div>
            </div>
        }
    });
    view! {
        <div class="plate-statistic">
            {chart}
            <Show when=move || loading && missing><div class="plate-statistic-loading"><span class="busy">"●"</span>" Loading measurements…"</div></Show>
            {error.map(|message| view! { <div class="hint">{message}</div> })}
        </div>
    }
}

#[component]
fn PlateWellInspector(
    plate: PlateDetail,
    statistics: RwSignal<HashMap<String, GatePlotResponse>>,
    statistic_column: RwSignal<String>,
    statistic_loading: RwSignal<bool>,
    statistic_catalog_loading: RwSignal<bool>,
    statistic_error: RwSignal<Option<String>>,
    statistic_selected_wells: RwSignal<Vec<String>>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <aside class="plate-inspector">
            {move || {
                let selected = session.plate.selected_well.get();
                let well = selected.and_then(|(row, column)| plate.wells.iter().find(|well| well.row == row && well.column == column).cloned());
                match well {
                    None => view! { <div class="hint">"Select a populated well."</div> }.into_any(),
                    Some(well) => {
                        let heading = format!("Well {}{}", well.row, well.column);
                        let plots = statistics.get();
                        let primary_key = plate_well_key(&well.row, &well.column);
                        let mut selected_keys = statistic_selected_wells.get();
                        if selected_keys.is_empty() { selected_keys.push(primary_key); }
                        let statistic_series = selected_keys.into_iter().filter_map(|key| {
                            let label = key.split('\u{1f}').collect::<String>();
                            plots.get(&key).cloned().map(|plot| (label, plot))
                        }).collect::<Vec<_>>();
                        let statistic_pending = statistic_loading.get() || statistic_catalog_loading.get();
                        let statistic_message = statistic_error.get();
                        let statistic_view = (session.plate.display.get() == PlateDisplayMode::Statistics).then(|| view! {
                            <PlateStatisticHistogram column=statistic_column.get() series=statistic_series loading=statistic_pending error=statistic_message/>
                        });
                        view! {
                            <div><h2>{heading}</h2><div class="hint">{format!("{} field{}", well.fields.len(), if well.fields.len() == 1 { "" } else { "s" })}</div></div>
                            {statistic_view}
                            <div class="plate-field-list">
                                {well.fields.into_iter().map(|field| {
                                    let image = field.dataset.clone();
                                    let open_image = image.clone();
                                    let tracking = field.tracking.clone();
                                    let has_tracking = !tracking.is_empty();
                                    view! {
                                        <section class="plate-field-card">
                                            <div class="plate-field-preview">{image.clone().map(|dataset| view! { <PlateThumbnail dataset=dataset size=192/> })}</div>
                                            <button class="accent-button" disabled=open_image.is_none() on:click=move |_| if let Some(dataset) = open_image.clone() { session.open(dataset) }>"Open image"</button>
                                            <Show when=move || has_tracking>
                                                <div class="plate-overlay-list">
                                                    {tracking.clone().into_iter().map(|result| {
                                                        let detections = result.detections.map(|v| v.to_string()).unwrap_or_else(|| "?".into());
                                                        let tracks = result.tracks.map(|v| v.to_string()).unwrap_or_else(|| "?".into());
                                                        view! { <div class="plate-tracking-summary"><span>"Tracking"</span><span>{format!("{detections} detections")}</span><span>{format!("{tracks} tracks")}</span></div> }
                                                    }).collect_view()}
                                                </div>
                                            </Show>
                                        </section>
                                    }
                                }).collect_view()}
                            </div>
                        }.into_any()
                    }
                }
            }}
        </aside>
    }
}
