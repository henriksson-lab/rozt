//! Metadata editor views.
use crate::app::application::session::metadata_controller::{MetadataCommand, MetadataController};
use crate::app::application::session::Session;
use leptos::prelude::*;
use newvolim_protocol::{
    BulkImageMetadataPatchRequest, ImageMetadataDocument, ImageMetadataPatchOperation,
    ImageMetadataPatchStatus, ImageMetadataProperty, ReplaceImageMetadataRequest,
};
use std::collections::HashSet;

#[derive(Clone)]
struct MetadataDraftRow {
    key: String,
    kind: String,
    value: String,
    display_name: String,
    unit: String,
    description: String,
}

fn metadata_draft(key: String, property: ImageMetadataProperty) -> MetadataDraftRow {
    let (kind, value, display_name, unit, description) = match property {
        ImageMetadataProperty::Categorical {
            value,
            display_name,
            unit,
            description,
        } => ("categorical", value, display_name, unit, description),
        ImageMetadataProperty::String {
            value,
            display_name,
            unit,
            description,
        } => ("string", value, display_name, unit, description),
        ImageMetadataProperty::Boolean {
            value,
            display_name,
            unit,
            description,
        } => (
            "boolean",
            value.to_string(),
            display_name,
            unit,
            description,
        ),
        ImageMetadataProperty::Integer {
            value,
            display_name,
            unit,
            description,
        } => (
            "integer",
            value.to_string(),
            display_name,
            unit,
            description,
        ),
        ImageMetadataProperty::Float {
            value,
            display_name,
            unit,
            description,
        } => ("float", value.to_string(), display_name, unit, description),
    };
    MetadataDraftRow {
        key,
        kind: kind.into(),
        value,
        display_name: display_name.unwrap_or_default(),
        unit: unit.unwrap_or_default(),
        description: description.unwrap_or_default(),
    }
}

fn metadata_property(row: &MetadataDraftRow) -> Result<ImageMetadataProperty, String> {
    let display_name =
        (!row.display_name.trim().is_empty()).then(|| row.display_name.trim().to_owned());
    let unit = (!row.unit.trim().is_empty()).then(|| row.unit.trim().to_owned());
    let description =
        (!row.description.trim().is_empty()).then(|| row.description.trim().to_owned());
    let common = || (display_name.clone(), unit.clone(), description.clone());
    Ok(match row.kind.as_str() {
        "categorical" => {
            let (display_name, unit, description) = common();
            ImageMetadataProperty::Categorical {
                value: row.value.clone(),
                display_name,
                unit,
                description,
            }
        }
        "string" => {
            let (display_name, unit, description) = common();
            ImageMetadataProperty::String {
                value: row.value.clone(),
                display_name,
                unit,
                description,
            }
        }
        "boolean" => {
            let (display_name, unit, description) = common();
            ImageMetadataProperty::Boolean {
                value: row
                    .value
                    .parse()
                    .map_err(|_| format!("{} must be true or false", row.key))?,
                display_name,
                unit,
                description,
            }
        }
        "integer" => {
            let (display_name, unit, description) = common();
            ImageMetadataProperty::Integer {
                value: row
                    .value
                    .parse()
                    .map_err(|_| format!("{} must be an integer", row.key))?,
                display_name,
                unit,
                description,
            }
        }
        "float" => {
            let (display_name, unit, description) = common();
            ImageMetadataProperty::Float {
                value: row
                    .value
                    .parse()
                    .map_err(|_| format!("{} must be a number", row.key))?,
                display_name,
                unit,
                description,
            }
        }
        _ => return Err(format!("unknown metadata type {}", row.kind)),
    })
}

pub(in crate::app) fn metadata_property_text(property: &ImageMetadataProperty) -> String {
    match property {
        ImageMetadataProperty::Categorical { value, .. }
        | ImageMetadataProperty::String { value, .. } => value.clone(),
        ImageMetadataProperty::Boolean { value, .. } => value.to_string(),
        ImageMetadataProperty::Integer { value, .. } => value.to_string(),
        ImageMetadataProperty::Float { value, .. } => value.to_string(),
    }
}

#[component]
pub(in crate::app) fn ImageMetadataEditor(dataset: String, open: RwSignal<bool>) -> impl IntoView {
    let session = expect_context::<Session>();
    let controller = MetadataController::new(
        session.identity,
        session.request_authority(),
        Callback::new(move |list| session.apply_dataset_list(list)),
    );
    let snapshot = controller.snapshot();
    let rows = RwSignal::new(Vec::<MetadataDraftRow>::new());
    let request_error = controller.error();
    let validation_error = RwSignal::new(None::<String>);
    let dataset = StoredValue::new(dataset);
    Effect::new(move |_| {
        if !open.get() {
            controller.dispatch(MetadataCommand::Retire);
            return;
        }
        controller.dispatch(MetadataCommand::Load {
            dataset: dataset.get_value(),
        });
    });
    Effect::new(move |_| {
        if let Some(value) = snapshot.get() {
            rows.set(
                value
                    .document
                    .properties
                    .into_iter()
                    .map(|(key, property)| metadata_draft(key, property))
                    .collect(),
            );
        }
    });
    Effect::new(move |_| {
        if controller.saved_revision().get() > 0 {
            open.set(false);
        }
    });
    view! {
        <Show when=move || open.get()>
            <div class="modal-backdrop" on:pointerdown=move |_| open.set(false)>
                <section class="metadata-dialog" on:pointerdown=|event: web_sys::PointerEvent| event.stop_propagation()>
                    <header><h3>"Image metadata"</h3><button class="plain-button" on:click=move |_| open.set(false)>"Close"</button></header>
                    {move || request_error.get().or_else(|| validation_error.get()).map(|message| view! { <div class="error">{message}</div> })}
                    <div class="metadata-table">
                        <div class="metadata-heading"><b>"Key"</b><b>"Type"</b><b>"Value"</b><b>"Name"</b><b>"Unit"</b><b>"Description"</b><span></span></div>
                        {move || rows.get().into_iter().enumerate().map(|(index, row)| view! {
                            <div class="metadata-row">
                                <input value=row.key on:input=move |event| rows.update(|rows| rows[index].key = event_target_value(&event))/>
                                <select on:change=move |event| rows.update(|rows| rows[index].kind = event_target_value(&event))>
                                    {(["categorical", "string", "boolean", "integer", "float"]).into_iter().map(|kind| view! { <option value=kind selected=row.kind == kind>{kind}</option> }).collect_view()}
                                </select>
                                <input value=row.value on:input=move |event| rows.update(|rows| rows[index].value = event_target_value(&event))/>
                                <input value=row.display_name on:input=move |event| rows.update(|rows| rows[index].display_name = event_target_value(&event))/>
                                <input value=row.unit on:input=move |event| rows.update(|rows| rows[index].unit = event_target_value(&event))/>
                                <input value=row.description on:input=move |event| rows.update(|rows| rows[index].description = event_target_value(&event))/>
                                <button class="plain-button" title="Delete property" on:click=move |_| rows.update(|rows| { rows.remove(index); })>"×"</button>
                            </div>
                        }).collect_view()}
                    </div>
                    <footer>
                        <button class="plain-button" on:click=move |_| rows.update(|rows| rows.push(MetadataDraftRow { key: String::new(), kind: "categorical".into(), value: String::new(), display_name: String::new(), unit: String::new(), description: String::new() }))>"Add property"</button>
                        <button class="accent-button" disabled=move || snapshot.get().is_none_or(|value| !value.writable) on:click=move |_| {
                            let Some(current) = snapshot.get_untracked() else { return; };
                            let result = rows.get_untracked().into_iter().map(|row| Ok((row.key.trim().to_owned(), metadata_property(&row)?))).collect::<Result<std::collections::BTreeMap<_, _>, String>>();
                            match result {
                                Err(message) => validation_error.set(Some(message.to_string())),
                                Ok(properties) => {
                                    if properties == current.document.properties {
                                        open.set(false);
                                        return;
                                    }
                                    let request = ReplaceImageMetadataRequest { expected_revision: current.revision, document: ImageMetadataDocument { schema_version: newvolim_protocol::IMAGE_METADATA_SCHEMA_VERSION, properties, provenance: Some(newvolim_protocol::ImageMetadataProvenance { writer: "rozt".into(), updated_at_ms: js_sys::Date::now() as u64 }) } };
                                    controller.dispatch(MetadataCommand::Replace {
                                        dataset: dataset.get_value(),
                                        request,
                                    });
                                }
                            }
                        }>"Save"</button>
                    </footer>
                </section>
            </div>
        </Show>
    }
}

#[component]
pub(in crate::app) fn BulkMetadataEditor(
    open: RwSignal<bool>,
    selected: RwSignal<HashSet<String>>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let mode = RwSignal::new("set".to_owned());
    let row = RwSignal::new(MetadataDraftRow {
        key: String::new(),
        kind: "categorical".into(),
        value: String::new(),
        display_name: String::new(),
        unit: String::new(),
        description: String::new(),
    });
    let controller = MetadataController::new(
        session.identity,
        session.request_authority(),
        Callback::new(move |list| session.apply_dataset_list(list)),
    );
    let busy = controller.bulk_busy();
    let message = RwSignal::new(None::<String>);
    Effect::new(move |_| {
        let Some(result) = controller.bulk_result().get() else {
            return;
        };
        let text = match result {
            Ok(response) => {
                let changed = response
                    .results
                    .iter()
                    .filter(|result| matches!(result.status, ImageMetadataPatchStatus::Updated))
                    .count();
                let unchanged = response
                    .results
                    .iter()
                    .filter(|result| matches!(result.status, ImageMetadataPatchStatus::Unchanged))
                    .count();
                let failures = response
                    .results
                    .iter()
                    .filter(|result| {
                        !matches!(
                            result.status,
                            ImageMetadataPatchStatus::Updated | ImageMetadataPatchStatus::Unchanged
                        )
                    })
                    .map(|result| {
                        format!(
                            "{}: {}",
                            result.dataset_id,
                            result.message.clone().unwrap_or_else(|| "failed".into())
                        )
                    })
                    .collect::<Vec<_>>();
                if failures.is_empty() {
                    format!("Updated {changed}; {unchanged} already matched.")
                } else {
                    format!(
                        "Updated {changed}; {unchanged} unchanged. {}",
                        failures.join(" · ")
                    )
                }
            }
            Err(error) => error,
        };
        message.set(Some(text));
    });
    Effect::new(move |_| {
        if !open.get() {
            controller.dispatch(MetadataCommand::Retire);
        }
    });
    view! {
        <Show when=move || open.get()>
            <div class="modal-backdrop" on:pointerdown=move |_| open.set(false)>
                <section class="metadata-dialog bulk-metadata-dialog" on:pointerdown=|event: web_sys::PointerEvent| event.stop_propagation()>
                    <header><h3>{move || format!("Edit metadata for {} images", selected.get().len())}</h3><button class="plain-button" on:click=move |_| open.set(false)>"Close"</button></header>
                    <div class="bulk-metadata-form">
                        <label>"Operation"<select prop:value=move || mode.get() on:change=move |event| mode.set(event_target_value(&event))><option value="set">"Set property"</option><option value="remove">"Remove property"</option></select></label>
                        <label>"Key"<input prop:value=move || row.get().key on:input=move |event| row.update(|row| row.key = event_target_value(&event))/></label>
                        <Show when=move || mode.get() == "set">
                            <label>"Type"<select prop:value=move || row.get().kind on:change=move |event| row.update(|row| row.kind = event_target_value(&event))>{(["categorical", "string", "boolean", "integer", "float"]).into_iter().map(|kind| view! { <option value=kind>{kind}</option> }).collect_view()}</select></label>
                            <label>"Value"<input prop:value=move || row.get().value on:input=move |event| row.update(|row| row.value = event_target_value(&event))/></label>
                            <label>"Display name"<input prop:value=move || row.get().display_name on:input=move |event| row.update(|row| row.display_name = event_target_value(&event))/></label>
                            <label>"Unit"<input prop:value=move || row.get().unit on:input=move |event| row.update(|row| row.unit = event_target_value(&event))/></label>
                            <label class="bulk-description">"Description"<input prop:value=move || row.get().description on:input=move |event| row.update(|row| row.description = event_target_value(&event))/></label>
                        </Show>
                    </div>
                    <div class="hint">{move || {
                        let key = row.get().key.trim().to_owned();
                        if key.is_empty() { return "Choose a key to inspect the selection.".to_owned(); }
                        let selection = selected.get();
                        let entries = session.identity.catalog().get().entries;
                        let targets = entries.iter().filter(|entry| selection.contains(&entry.name)).collect::<Vec<_>>();
                        let present = targets.iter().filter(|entry| entry.metadata.as_ref().is_some_and(|metadata| metadata.properties.contains_key(&key))).count();
                        let unavailable = targets.iter().filter(|entry| entry.metadata.as_ref().is_none_or(|metadata| !metadata.writable || metadata.error.is_some())).count();
                        format!("{present} of {} already have this key · {unavailable} read-only or unavailable", targets.len())
                    }}</div>
                    {move || message.get().map(|message| view! { <div class="hint">{message}</div> })}
                    <footer>
                        <span class="hint">"Existing values for this key will be replaced."</span>
                        <button class="accent-button" disabled=move || busy.get() || selected.get().is_empty() || row.get().key.trim().is_empty() on:click=move |_| {
                            let draft = row.get_untracked();
                            let operation = if mode.get_untracked() == "remove" {
                                Ok(ImageMetadataPatchOperation::Remove { key: draft.key.trim().to_owned() })
                            } else {
                                metadata_property(&draft).map(|property| ImageMetadataPatchOperation::Set { key: draft.key.trim().to_owned(), property })
                            };
                            let operation = match operation { Ok(operation) => operation, Err(error) => { message.set(Some(error.to_string())); return; } };
                            let ids = selected.get_untracked().into_iter().collect::<Vec<_>>();
                            let entries = session.identity.catalog().get_untracked().entries;
                            let affected = entries.iter().filter(|entry| ids.contains(&entry.name)).filter(|entry| {
                                let existing = entry.metadata.as_ref().and_then(|metadata| metadata.properties.get(draft.key.trim()));
                                match &operation {
                                    ImageMetadataPatchOperation::Set { property, .. } => existing.is_some_and(|value| value != property),
                                    ImageMetadataPatchOperation::Remove { .. } => existing.is_some(),
                                }
                            }).count();
                            if affected > 0 && !window().confirm_with_message(&format!("This will replace or remove an existing value in {affected} image(s). Continue?")).unwrap_or(false) { return; }
                            let expected_revisions = ids.iter().filter_map(|id| entries.iter().find(|entry| &entry.name == id).and_then(|entry| entry.metadata.as_ref()).map(|metadata| (id.clone(), metadata.revision.clone()))).collect();
                            let request = BulkImageMetadataPatchRequest { dataset_ids: ids, operation, expected_revisions };
                            message.set(Some("Applying metadata…".into()));
                            controller.dispatch(MetadataCommand::BulkPatch { request });
                        }>{move || if busy.get() { "Applying…" } else { "Apply" }}</button>
                    </footer>
                </section>
            </div>
        </Show>
    }
}
