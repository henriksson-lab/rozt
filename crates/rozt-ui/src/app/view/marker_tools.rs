//! Shared marker-layer styling, categorical search, and record inspection.
use crate::app::application::session::Session;
use crate::app::services::feature_store::{LayerId, ObjectCommand};
use crate::app::services::http_client::get_route;
use crate::transport::core::route_target;
use leptos::prelude::*;
use leptos::task::spawn_local;
use rozt_api_contracts::endpoints;
use rozt_protocol::{CategorySearch, CategoryValue};

#[derive(Clone, Copy)]
pub(super) struct MarkerSelection(RwSignal<Option<LayerId>>);

impl MarkerSelection {
    pub(super) fn new() -> Self {
        Self(RwSignal::new(None))
    }

    pub(super) fn is_selected(self) -> bool {
        self.0.with(Option::is_some)
    }
}

fn display_field(name: &str) -> String {
    let mut title = String::new();
    for word in name.split('_') {
        if !title.is_empty() {
            title.push(' ');
        }
        if word == "id" {
            title.push_str("ID");
        } else {
            let mut chars = word.chars();
            if let Some(c) = chars.next() {
                title.extend(c.to_uppercase());
            }
            title.push_str(chars.as_str());
        }
    }
    title
}

#[component]
pub(super) fn MarkersTab() -> impl IntoView {
    let session = expect_context::<Session>();
    let selection = expect_context::<MarkerSelection>().0;
    let layers = Memo::new(move |_| {
        session.resources.measurements().object_layers().with(|layers| {
            layers.iter().map(|layer| layer.id().clone()).collect::<Vec<_>>()
        })
    });
    let active = Memo::new(move |_| {
        let selected = selection.get();
        layers.with(|layers| {
            selected.filter(|id| layers.contains(id)).or_else(|| layers.first().cloned())
        })
    });
    view! {
        <div class="marker-tools">
            <div class="marker-tool-row">
                <label>"Layer " <select aria-label="Marker layer"
                    on:change=move |ev| selection.set(Some(LayerId::new(event_target_value(&ev))))>
                    <For each=move || layers.get() key=|layer| layer.clone()
                        children=move |layer| {
                            let name = layer.as_str().to_owned();
                            let value = name.clone();
                            view! { <option value=value
                                prop:selected=move || active.with(|id| id.as_ref() == Some(&layer))
                            >{name}</option> }
                        }/>
                </select></label>
                <label><input type="checkbox" aria-label="Show markers"
                    prop:checked=move || active.with(|id| {
                        session.resources.measurements().object_layers().with(|layers| {
                            layers.iter().any(|layer| Some(layer.id()) == id.as_ref() && layer.visible)
                        })
                    })
                    on:change=move |ev| {
                        if let Some(layer) = active.get_untracked() {
                            session.dispatch_object(ObjectCommand::SetVisible {
                                layer, value: event_target_checked(&ev),
                            });
                        }
                    }/>"Show markers"</label>
            </div>
            <For each=move || active.get().into_iter()
                key=|layer| layer.clone()
                children=move |layer| view! { <MarkerLayerTools layer=layer/> }/>
        </div>
    }
}

fn change_filter(session: Session, layer: LayerId, field: String, values: Vec<String>) {
    session.dispatch_object(ObjectCommand::SetMarkerFilter {
        layer,
        value: (!field.is_empty()).then_some((field, values)),
    });
}

#[component]
fn MarkerLayerTools(layer: LayerId) -> impl IntoView {
    let session = expect_context::<Session>();
    let lookup = layer.clone();
    let current = Memo::new(move |_| {
        session
            .resources
            .measurements()
            .object_layers()
            .get()
            .into_iter()
            .find(|item| item.id() == &lookup)
    });
    let fields = Memo::new(move |_| {
        current.with(|item| {
            item.as_ref().map_or_else(Vec::new, |item| {
                item.summary
                    .columns
                    .iter()
                    .enumerate()
                    .filter(|(_, column)| column.supports_categories())
                    .map(|(i, column)| (i, column.name.clone()))
                    .collect()
            })
        })
    });
    let field = Memo::new(move |_| {
        current.with(|item| {
            item.as_ref()
                .and_then(|item| item.marker_filter.as_ref().map(|(field, _)| field.clone()))
                .unwrap_or_default()
        })
    });
    let chosen = Memo::new(move |_| {
        current.with(|item| {
            item.as_ref()
                .and_then(|item| item.marker_filter.as_ref().map(|(_, list)| list.clone()))
                .unwrap_or_default()
        })
    });
    let search = RwSignal::new(String::new());
    let results = RwSignal::new(Vec::<CategoryValue>::new());
    let search_error = RwSignal::new(false);
    let request = RwSignal::new(0_u64);
    let search_layer = layer.clone();
    Effect::new(move |_| {
        let field = field.get();
        let query = search.get();
        let generation = request.get_untracked().wrapping_add(1);
        request.set(generation);
        results.set(Vec::new());
        search_error.set(false);
        if field.is_empty() {
            return;
        }
        let Some(identity) = session.workspace_requests.identity() else {
            return;
        };
        let Ok(target) = route_target::<endpoints::ObjectCategories>(
            &identity.origin,
            &endpoints::DatasetObjectsPath {
                dataset: identity.route_name.clone(),
                objects: search_layer.as_str().to_owned(),
            },
            &CategorySearch {
                field,
                search: query,
            },
        ) else {
            return;
        };
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(150).await;
            if request.try_get_untracked() != Some(generation) {
                return;
            }
            let response = get_route(&target).await;
            if request.try_get_untracked() == Some(generation)
                && session.workspace_requests.accepts(&identity)
            {
                match response {
                    Ok(values) => results.set(values),
                    Err(_) => search_error.set(true),
                }
            }
        });
    });
    let (layer_color, layer_shape, layer_size, layer_field, layer_pick, layer_clear) = (
        layer.clone(),
        layer.clone(),
        layer.clone(),
        layer.clone(),
        layer.clone(),
        layer.clone(),
    );
    let layer_chip = layer.clone();
    let index = |value: Option<usize>| value.map(|i| i.to_string()).unwrap_or_default();
    view! {
        <div>
            <div class="marker-tool-row">
                <label>"Color by " <select aria-label="Marker color by" prop:value=move || current.with(|item| index(item.as_ref().and_then(|i| i.color_by)))
                    on:change=move |ev| {
                        let value = event_target_value(&ev).parse::<usize>().ok();
                        session.dispatch_object(ObjectCommand::SetColorBy { layer: layer_color.clone(), value, categorical: value.is_some() });
                    }>
                    <option value="">"Fixed color"</option>
                    {move || fields.get().into_iter().map(|(i, name)| view! { <option value=i.to_string()>{display_field(&name)}</option> }).collect_view()}
                </select></label>
                <label>"Shape by " <select aria-label="Marker shape by" title="Shape in slice views" prop:value=move || current.with(|item| index(item.as_ref().and_then(|i| i.shape_by)))
                    on:change=move |ev| session.dispatch_object(ObjectCommand::SetShapeBy { layer: layer_shape.clone(), value: event_target_value(&ev).parse().ok() })>
                    <option value="">"Fixed circle"</option>
                    {move || fields.get().into_iter().map(|(i, name)| view! { <option value=i.to_string()>{display_field(&name)}</option> }).collect_view()}
                </select></label>
                <label>"Size " <input type="range" aria-label="Marker size" min="2" max="40" step="1"
                    prop:value=move || current.with(|item| item.as_ref().map_or(6., |i| i.size).to_string())
                    on:input=move |ev| if let Ok(value) = event_target_value(&ev).parse() {
                        session.dispatch_object(ObjectCommand::SetSize { layer: layer_size.clone(), value });
                    }/></label>
                <Show when=move || current.with(|item| item.as_ref().is_some_and(|i| i.categorical || i.shape_by.is_some()))>
                    <span class="hint">"Colors and shapes can repeat"</span>
                </Show>
            </div>
            <div class="marker-tool-row">
                <label>"Show " <select aria-label="Marker filter field" prop:value=move || field.get()
                    on:change=move |ev| {
                        search.set(String::new());
                        change_filter(session, layer_field.clone(), event_target_value(&ev), Vec::new());
                    }>
                    <option value="">"All markers"</option>
                    {move || fields.get().into_iter().map(|(_, name)| view! { <option value=name.clone()>{display_field(&name)}</option> }).collect_view()}
                </select></label>
                <input type="search" aria-label="Search marker values" placeholder="Search values"
                    disabled=move || field.get().is_empty() prop:value=move || search.get()
                    on:input=move |ev| search.set(event_target_value(&ev))/>
                <select aria-label="Matching marker values" prop:value="" disabled=move || field.get().is_empty()
                    on:change=move |ev| {
                        let value = event_target_value(&ev);
                        if value.is_empty() { return; }
                        let mut selected = chosen.get_untracked();
                        if !selected.contains(&value) {
                            selected.push(value);
                            change_filter(session, layer_pick.clone(), field.get_untracked(), selected);
                        }
                        let select = event_target::<web_sys::HtmlSelectElement>(&ev); {
                            select.set_value("");
                        }
                    }>
                    <option value="">{move || if search_error.get() { "Search unavailable" } else { "Choose a value…" }}</option>
                    {move || results.get().into_iter().map(|entry| view! {
                        <option value=entry.value.clone()>{format!("{} ({})", entry.value, entry.count)}</option>
                    }).collect_view()}
                </select>
                <button class="plain-button" disabled=move || field.get().is_empty() on:click=move |_| {
                    search.set(String::new()); change_filter(session, layer_clear.clone(), String::new(), Vec::new());
                }>"Clear"</button>
                {move || chosen.get().into_iter().map(|value| {
                    let layer = layer_chip.clone();
                    let remove = value.clone();
                    view! { <button class="plain-button marker-chip" aria-label=format!("Remove {value}")
                        on:click=move |_| {
                            let mut selected = chosen.get_untracked();
                            selected.retain(|value| *value != remove);
                            change_filter(session, layer.clone(), field.get_untracked(), selected);
                        }>{format!("{value} ×")}</button> }
                }).collect_view()}
                <span class="hint">{move || current.with(|item| {
                    let Some(item) = item else { return String::new() };
                    if !item.visible {
                        return "Markers hidden".to_owned();
                    }
                    let selected = chosen.with(Vec::len);
                    match selected {
                        0 => format!("{} markers in layer", item.summary.count),
                        1 => "1 filter value selected".to_owned(),
                        count => format!("{count} filter values selected"),
                    }
                })}</span>
            </div>
        </div>
    }
}

#[component]
pub(super) fn MarkerRecordPreview(layer: String, id: u64, row: Option<usize>) -> impl IntoView {
    let session = expect_context::<Session>();
    let record = RwSignal::new(None::<serde_json::Value>);
    let selection = expect_context::<MarkerSelection>().0;
    let load_layer = layer.clone();
    Effect::new(move |_| {
        let Some(identity) = session.workspace_requests.identity() else {
            return;
        };
        let layer = load_layer.clone();
        spawn_local(async move {
            let value = if let Some(row) = row {
                let Ok(target) = crate::transport::annotations::object_row_target(
                    &identity.origin,
                    &identity.route_name,
                    &layer,
                    row,
                ) else {
                    return;
                };
                get_route(&target).await
            } else {
                let Ok(target) = crate::transport::annotations::object_item_target(
                    &identity.origin,
                    &identity.route_name,
                    &layer,
                    id,
                ) else {
                    return;
                };
                get_route(&target).await
            };
            if session.workspace_requests.accepts(&identity) {
                let _ = record.try_set(Some(value.unwrap_or_default()));
            }
        });
    });
    view! {
        <div class="marker-record">{move || {
            let Some(record) = record.get() else { return view! { <span class="hint">"Loading fields…"</span> }.into_any() };
            let Some(values) = record.get("columns").and_then(|columns| columns.as_object()) else {
                return view! { <span class="hint">"Marker fields unavailable"</span> }.into_any();
            };
            let summary = session.resources.measurements().object_layers().get_untracked()
                .into_iter().find(|item| item.id().as_str() == layer);
            let mut fields: Vec<_> = values.iter().filter(|(_, value)| !value.is_null()).collect();
            fields.sort_by_key(|(field, _)| match field.as_str() {
                "gene" => 0, "barcode" => 1, "cell_id" => 2, "confidence" => 3, _ => 4,
            });
            let rows = fields.into_iter().map(|(field, value)| {
                let text = value.as_str().map(str::to_owned)
                    .or_else(|| value.as_f64().map(|v| v.to_string())).unwrap_or_else(|| value.to_string());
                let title = text.clone();
                let copy = text.clone();
                let filter = text.clone();
                let filter_field = field.clone();
                let target = LayerId::new(layer.clone());
                let can_filter = !text.is_empty() && summary.as_ref().is_some_and(|item| item.summary.columns.iter()
                    .any(|column| column.name == *field && column.supports_categories()));
                view! {
                    <div class="marker-record-row">
                        <span>{display_field(field)}</span><strong title=title>{text}</strong>
                        {can_filter.then(|| view! { <button on:click=move |_| {
                            change_filter(session, target.clone(), filter_field.clone(), vec![filter.clone()]);
                            selection.set(Some(target.clone()));
                            session.resources.measurements().apply(crate::app::services::measurement_store::MeasurementCommand::ObjectContextClosed);
                        }>"Show only"</button> })}
                        <button on:click=move |_| {
                            let text = copy.clone();
                            spawn_local(async move {
                                use crate::app::services::browser_clipboard::{write_browser_clipboard, write_legacy_browser_clipboard};
                                if write_browser_clipboard(&text).await.is_err() { let _ = write_legacy_browser_clipboard(&text); }
                            });
                        }>"Copy"</button>
                    </div>
                }
            }).collect_view();
            view! { <div>{rows}</div> }.into_any()
        }}</div>
    }
}
