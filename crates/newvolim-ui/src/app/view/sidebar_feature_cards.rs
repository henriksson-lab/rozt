use super::channel_components::ChannelRow;
use super::metadata_components::ImageMetadataEditor;
use super::surface_controls::SurfaceControls;
use crate::app::application::session::Session;
use crate::app::core::browser_error::js_error;
use crate::app::core::job_support::{job_state_name, BUILD_PYRAMID_DEFINITION};
use crate::app::features::annotations::instance_annotations::AnnotationSourceControl;
use crate::app::features::annotations::instance_overlays::InstanceOverlaysControl;
use crate::app::features::measurements::object_ui_state::selected_object_id;
#[cfg(feature = "ui-overlay-tracking")]
use crate::app::features::tracking::view::TrackingControls;
use crate::app::services::annotation_store::AnnotationCommand;
use crate::app::services::feature_store::{
    label3d_mode_control, LabelCommand, LayerId, MeasurementPresentationCommand, ObjectCommand,
    ProofreadCommand,
};
use crate::app::view::image_group_controls::ImageGroupControls;
use crate::label_presentation::Label3dMode;
use crate::label_presentation::MergePick;
use crate::measurement_gate::ObjectDisplayMode;
use crate::overlay_colors::{color_hex, parse_color_hex};
use crate::property_ui::PropertyColumnDescriptor;
use crate::tracking_state::is_identity_column;
use crate::transport::annotations::annotation_layer_url;
use crate::transport::views::movie_keyframe_thumbnail_url;
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use crate::ui_capabilities::{compiled, OverlayCapability, UiCapability};
use crate::workspace_route::{show_share_link, WorkspacePage};
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;
use newvolim_protocol::{
    AnnotationLayerKind, ExportPopulation, LandmarkPosition, LayerChannelSummary, MovieEasing,
    MovieOutputFormat, MovieTrack, ReviewOperation,
};
use newvolim_scene::authoring;
use newvolim_scene::authoring::AnnotationRole;
use wasm_bindgen::prelude::*;

#[component]
pub(super) fn CardMenu(on_delete: Callback<()>) -> impl IntoView {
    view! {
        <details class="card-menu">
            <summary aria-label="Layer actions" title="Layer actions">"…"</summary>
            <div class="card-menu-popover">
                <button title="Remove this block from the current viewer session" on:click=move |_| on_delete.run(())>"Delete"</button>
            </div>
        </details>
    }
}

#[component]
pub(super) fn LabelCardMenu(name: String, has_color_table: bool) -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <details class="card-menu">
            <summary aria-label="Label actions and information" title="Label actions and information">"…"</summary>
            <div class="card-menu-popover object-card-menu">
                <Show when=move || has_color_table>
                    <span>"Color source"</span>
                    <div class="object-menu-status" title="This label image provides an OME-Zarr image-label color table. ROZT uses those stored colors for label IDs.">
                        "Image-label colors"
                    </div>
                    <hr/>
                </Show>
                <button title="Remove this block from the current viewer session"
                    on:click=move |_| session.trash_segmentation(name.clone())>"Delete"</button>
            </div>
        </details>
    }
}

#[component]
pub(super) fn ObjectCardMenu(
    name: String,
    table_status: String,
    view_status: String,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let export_all = name.clone();
    let export_toggled = name.clone();
    let export_gated = name.clone();
    let export_deleted = name.clone();
    let delete_name = name;
    view! {
        <details class="card-menu">
            <summary aria-label="Object actions" title="Object actions">"…"</summary>
            <div class="card-menu-popover object-card-menu">
                <span>"Status"</span>
                <div class="object-menu-status">{table_status}</div>
                <div class="object-menu-status">{view_status}</div>
                <hr/>
                <span>"Export"</span>
                <button on:click=move |_| session.export_objects(export_all.clone(), ExportPopulation::All)>"All objects"</button>
                <button on:click=move |_| session.export_objects(export_toggled.clone(), ExportPopulation::Toggled)>"Included objects"</button>
                <button on:click=move |_| session.export_objects(export_gated.clone(), ExportPopulation::Gated)>"Current gate"</button>
                <button on:click=move |_| session.export_objects(export_deleted.clone(), ExportPopulation::Deleted)>"Deleted objects"</button>
                <hr/>
                <button on:click=move |_| session.trash_segmentation(delete_name.clone())>"Delete result"</button>
            </div>
        </details>
    }
}

fn flatten_object_value(prefix: &str, value: &serde_json::Value, rows: &mut Vec<(String, String)>) {
    match value {
        serde_json::Value::Object(values) => {
            for (name, value) in values {
                let name = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}.{name}")
                };
                flatten_object_value(&name, value, rows);
            }
        }
        serde_json::Value::Null => rows.push((prefix.to_owned(), "—".into())),
        serde_json::Value::String(value) => rows.push((prefix.to_owned(), value.clone())),
        other => rows.push((prefix.to_owned(), other.to_string())),
    }
}

#[component]
fn ObjectInspectionTable(value: serde_json::Value) -> impl IntoView {
    let mut rows = Vec::new();
    flatten_object_value("", &value, &mut rows);
    view! {
        <table class="object-inspection">
            <tbody>{rows.into_iter().map(|(name, value)| view! { <tr><th>{name}</th><td>{value}</td></tr> }).collect_view()}</tbody>
        </table>
    }
}

/// Shared controlled shell for every sidebar layer card. The owner supplies the
/// disclosure state; the shell deliberately owns no local signal that can reset
/// when discovery or polling replaces a row.
#[component]
pub(super) fn LayerCardShell(
    expanded: Signal<bool>,
    on_toggle: Callback<()>,
    disclosure_label: &'static str,
    #[prop(optional, into)] class: String,
    header: Children,
    children: Children,
) -> impl IntoView {
    let class = format!("feature-card {class}");
    view! {
        <div class=class>
            <div class="card-header">
                <button class="card-disclosure" aria-label=disclosure_label
                    aria-expanded=move || expanded.get().to_string()
                    on:click=move |_| on_toggle.run(())>
                    {move || if expanded.get() { "▼" } else { "▶" }}
                </button>
                {header()}
            </div>
            <div class="card-content" class:hidden=move || !expanded.get()>{children()}</div>
        </div>
    }
}

/// Persistent SAM data belongs with the other annotation data in the sidebar. The ribbon only
/// contains actions that operate on the image.
#[component]
pub(super) fn SamObjectControls() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <div class="layer-block sam-object-controls">
            <h3>"SAM objects"</h3>
            <div class="sam-object-settings">
                <label class="compact-control">"Model"
                    <select aria-label="Segmentation model" title="Immutable model revision used for preview and acceptance"
                        disabled=move || session.resources.segmentation().models().get().is_empty()
                        on:change=move |ev| {
                            let revision = event_target_value(&ev);
                            session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::ModelSelected((!revision.is_empty()).then_some(revision)));
                            session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::PreviewChanged(None));
                            session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::CorrectionsLoaded(Vec::new()));
                            session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::CorrectionRedoLoaded(Vec::new()));
                            session.sam_actions().queue_sam_work_area_save();
                            session.dispatch_ui(crate::session_shell::SessionShellCommand::StatusChanged("Segmentation model changed; run Preview again".into()));
                        }>
                        <Show when=move || !session.resources.segmentation().models().get().is_empty()
                            fallback=|| view! { <option value="">"Development predictor"</option> }>
                            {move || session.resources.segmentation().models().get().into_iter().filter(|model| !model.archived).map(|model| {
                                let revision = model.revision_id.clone();
                                let selected_revision = revision.clone();
                                let label = if model.deployment_aliases.is_empty() { model.display_name } else {
                                    format!("{} ({})", model.display_name, model.deployment_aliases.join(", "))
                                };
                                view! { <option value=revision prop:selected=move || session.resources.segmentation().model_revision_id().get().as_deref() == Some(selected_revision.as_str())>{label}</option> }
                            }).collect_view()}
                        </Show>
                    </select>
                </label>
                <div class="sam-type-list" aria-label="SAM annotation types">
                    <span class="sam-list-label">"Types"</span>
                    {move || session.resources.segmentation().label_schema().get().classes.into_iter()
                        .filter(|class| !class.disabled)
                        .map(|class| {
                            let class_id = class.class_id;
                            let color = class.color_rgba;
                            view! {
                                <button class="sam-type-row" class:active=move || session.resources.segmentation().active_class_id().get() == class_id
                                    title="Select this annotation type"
                                    on:click=move |_| session.sam_actions().set_sam_annotation_type(class_id)>
                                    <span class="sam-type-color" style:background-color=format!("rgba({},{},{},{})", color[0], color[1], color[2], f64::from(color[3])/255.0)></span>
                                    <span>{class.name}</span>
                                </button>
                            }
                        }).collect_view()}
                </div>
                <div class="row">
                    <button class="plain-button" on:click=move |_| session.sam_actions().new_sam_annotation_type()>"New type…"</button>
                    <button class="plain-button" on:click=move |_| session.sam_actions().rename_sam_annotation_type()>"Rename…"</button>
                    <button class="plain-button"
                        disabled=move || !session.resources.segmentation().work_areas().get().iter().any(|area| !area.published_results.is_empty())
                        title="Copy the saved labels, prompts, image settings, and type names into an immutable training set"
                        on:click=move |_| session.sam_actions().create_sam_training_snapshot()>"Create training set…"</button>
                </div>
            </div>
            <Show when=move || !session.resources.segmentation().work_areas().get().is_empty()
                fallback=|| view! { <div class="hint">"No work areas."</div> }>
                <For each=move || session.resources.segmentation().work_areas().get() key=|area|area.id.clone() children=move|area| {
                    let id = area.id.clone();
                    let disclosure_id = id.clone();
                    let select_id = id.clone();
                    let delete_id = id.clone();
                    let active = session.resources.segmentation().work_area().get().as_ref().is_some_and(|selected| selected.id == id);
                    let result_count = area.published_results.len();
                    let expanded = Signal::derive(move || session.resources.presentation().sam_card_expanded().get().get(&id).copied().unwrap_or(false));
                    view! {
                        <LayerCardShell class="sam-object-card" expanded=expanded
                            disclosure_label="Show or hide SAM objects"
                            on_toggle=Callback::new(move |_| {
                                let next = !session.resources.presentation().sam_card_expanded().get_untracked().get(&disclosure_id).copied().unwrap_or(false);
                                session.resources.presentation().apply(crate::app::services::presentation_store::PresentationCommand::SamCardDisclosure { id: disclosure_id.clone(), expanded: next });
                            })
                            header=Box::new(move || view! {
                                <button class="card-title sam-area-title" class:active=active
                                    title="Make this the active SAM work area"
                                    on:click=move |_| session.sam_actions().select_sam_work_area(Some(select_id.clone()))>{area.name.clone()}</button>
                                <span class="layer-meta">{format!("{result_count} saved labels")}</span>
                                <CardMenu on_delete=Callback::new(move |_| session.sam_actions().delete_sam_work_area_by_id(delete_id.clone()))/>
                            }.into_any())>
                                <div class="feature-inspection">{format!("{} · slice {} · {}×{} px", area.plane.label(), area.z, area.bounds[2]-area.bounds[0], area.bounds[3]-area.bounds[1])}</div>
                                <Show when=move || result_count == 0>
                                    <div class="hint">"No saved labels."</div>
                                </Show>
                                {area.published_results.into_iter().map(|result| {
                                    let class_name = result.annotation_class.as_ref().map(|class| class.name.as_str()).unwrap_or("untyped");
                                    view! { <div class="sam-published-object">
                                        <span>{format!("{} · ID {}", result.result_name, result.label_id)}</span>
                                        <span class="layer-meta">{format!("{} · {} px", class_name, result.foreground_voxels)}</span>
                                    </div> }
                                }).collect_view()}
                        </LayerCardShell>
                    }
                }/>
            </Show>
        </div>
    }
}

fn label_color_domains(
    metadata: Option<&crate::label_map_compat::IdentityGraphMetadata>,
) -> Vec<(crate::label_map_compat::DomainId, String)> {
    metadata
        .map(|metadata| {
            metadata
                .domains
                .iter()
                .filter(|(domain, descriptor)| {
                    descriptor.role != "fragment"
                        && domain != &&metadata.default_display_domain
                        && crate::label_map_compat::has_path(metadata, domain)
                })
                .map(|(domain, descriptor)| (domain.clone(), descriptor.role.clone()))
                .collect()
        })
        .unwrap_or_default()
}

#[component]
pub(super) fn FeatureControls() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <Show when=move||compiled(UiCapability::Overlay(OverlayCapability::Labels)) && !session.resources.features().label_layers().get().is_empty()>
            <div class="layer-block"><h3>"Labels" <Show when=move||session.resources.features().label_layers().get().iter().any(|label|label.selections().next().is_some())><button class="plain-button compact-button" title="Clear every label selection" on:click=move|_|session.clear_label_selection()>"Unselect"</button></Show></h3>
            <For each=move||session.resources.features().label_layers().get() key=|label|label.id().clone() children=move|label|{let name=label.summary.name.clone();let expand_name=name.clone();let expanded_id=LayerId::new(name.clone());let expanded=Signal::derive(move||session.resources.features().label_layers().get().iter().find(|candidate|candidate.id()==&expanded_id).is_some_and(|candidate|candidate.expanded));let title_name=name.clone();let visible_id=LayerId::new(name.clone());let label_visible=Signal::derive(move||session.resources.features().label_layers().get().iter().find(|candidate|candidate.id()==&visible_id).is_some_and(|candidate|candidate.visible));let all_mode_id=LayerId::new(name.clone());let all_3d_mode=Signal::derive(move||session.resources.features().label_layers().get().iter().find(|candidate|candidate.id()==&all_mode_id).map(|candidate|label3d_mode_control(candidate.all_3d)).unwrap_or("none"));let selected_mode_id=LayerId::new(name.clone());let selected_3d_mode=Signal::derive(move||session.resources.features().label_layers().get().iter().find(|candidate|candidate.id()==&selected_mode_id).map(|candidate|label3d_mode_control(candidate.selected_3d)).unwrap_or("none"));let edit_name=name.clone();let opacity_name=name.clone();let color_name=name.clone();let outline_name=name.clone();let hover_outline_name=name.clone();let fragment_name=name.clone();let isolate_name=name.clone();let all_shape_name=name.clone();let all_shade_name=name.clone();let selected_color_mode_name=name.clone();let selected_color_name=name.clone();let shade_name=name.clone();let shape_name=name.clone();let toggled_name=name.clone();let restore_name=name.clone();let delete_name=name.clone();let merge_name=name.clone();let undo_name=name.clone();let segment_map=label.segment_map.clone();let can_edit_map=label.summary.has_segment_map||segment_map.as_ref().is_some_and(|map|map.present);let merge_pick=label.merge_pick;let selection_count=label.selections().count();let timepoints=label.summary.timepoints;let has_color_table=label.summary.has_color_table;let color_domains=label_color_domains(label.summary.identity_graph.as_ref());view!{
                <LayerCardShell expanded=expanded disclosure_label="Show or hide label settings"
                    on_toggle=Callback::new(move|_|session.dispatch_label(LabelCommand::ToggleExpanded{layer:LayerId::new(expand_name.clone())}))
                    header=Box::new(move||view!{
                        <label class="card-title" title=title_name.clone()><input type="checkbox" prop:checked=move||label_visible.get() on:change=move|ev|session.dispatch_label(LabelCommand::SetVisible{layer:LayerId::new(edit_name.clone()),value:event_target_checked(&ev)})/>{title_name.clone()}</label>
                        {(timepoints>1).then(||{let count=timepoints;view!{<span class="layer-meta">{move||format!("frame {} of {count}",session.resources.workspace().timepoint.get().min(count-1)+1)}</span>}})}
                        {(selection_count>0).then(||view!{<span class="layer-meta">{format!("{selection_count} selected")}</span>})}
                        <LabelCardMenu name=delete_name has_color_table=has_color_table/>
                    }.into_any())>
                        <label class="compact-control">"Opacity" <input type="range" min="0" max="1" step="0.05" prop:value=label.opacity.to_string() on:input=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.dispatch_label(LabelCommand::SetOpacity{layer:LayerId::new(opacity_name.clone()),value})}/></label>
                        {(!color_domains.is_empty()).then(||view!{<label class="compact-control">"Color by "<select disabled=move||session.resources.features().trail_settings().get().selected_only title="Track colours are kept while isolating the selected track or lineage" on:change=move|ev|{let value=event_target_value(&ev);let target=if value.is_empty(){None}else{crate::label_map_compat::DomainId::new(value).ok()};session.dispatch_label(LabelCommand::SetColorDomain{layer:LayerId::new(color_name.clone()),value:target});}><option value="" prop:selected=label.color_domain.is_none()>"Object ID"</option>{color_domains.into_iter().map(|(domain,role)|{let value=domain.as_str().to_owned();let selected=label.color_domain.as_ref()==Some(&domain);let title=match role.as_str(){"track"=>"Track ID","lineage"=>"Lineage","class"=>"Class",_=>role.as_str()}.to_owned();view!{<option value=value prop:selected=selected>{title}</option>}}).collect_view()}</select></label>})}
                        <div class="row"><label><input type="checkbox" prop:checked=label.outline on:change=move|ev|session.dispatch_label(LabelCommand::SetOutline{layer:LayerId::new(outline_name.clone()),value:event_target_checked(&ev)})/>" Outlines"</label><label title="Highlight only the boundary of the label under the mouse"><input type="checkbox" prop:checked=label.hover_outline on:change=move|ev|session.dispatch_label(LabelCommand::SetHoverOutline{layer:LayerId::new(hover_outline_name.clone()),value:event_target_checked(&ev)})/>" Hovered border"</label></div>
                        <div class="row label-visualization-controls">
                            <label title="Tint individual source fragments and show seams inside mapped objects"><input type="checkbox" disabled=!can_edit_map prop:checked=label.show_fragments on:change=move|ev|session.dispatch_label(LabelCommand::SetShowFragments{layer:LayerId::new(fragment_name.clone()),value:event_target_checked(&ev)})/>" Fragment structure"</label>
                            <label title="Show only the selected identity in this label layer"><input type="checkbox" prop:checked=label.isolate on:change=move|ev|session.dispatch_label(LabelCommand::SetIsolate{layer:LayerId::new(isolate_name.clone()),value:event_target_checked(&ev)})/>" Isolate"</label>
                        </div>
                        <div class="row label-visualization-controls">
                            <label class="compact-control" title="Render every nonzero identity from this label layer in 3D">"All labels in 3D "<select prop:value=move||all_3d_mode.get() on:change=move|ev|session.dispatch_label(LabelCommand::SetAll3dMode{layer:LayerId::new(all_shape_name.clone()),value:Label3dMode::from_control(&event_target_value(&ev))})><option value="none">"None"</option><option value="filled">"Filled volume"</option><option value="surface-edge">"Surface · include volume edge"</option><option value="surface-inner">"Surface · exclude volume edge"</option></select></label>
                            <label title="Shade all labels using smoothed boundary normals"><input type="checkbox" disabled=!label.all_3d.visible() prop:checked=label.all_3d.shaded() on:change=move|ev|session.dispatch_label(LabelCommand::SetShadeAll3d{layer:LayerId::new(all_shade_name.clone()),value:event_target_checked(&ev)})/>" Shade all"</label>
                        </div>
                        <div class="row label-visualization-controls">
                            <label class="compact-control" title="Choose how the selected identity from this label layer is rendered in 3D">"Selected in 3D "<select prop:value=move||selected_3d_mode.get() on:change=move|ev|session.dispatch_label(LabelCommand::SetSelected3dMode{layer:LayerId::new(shape_name.clone()),value:Label3dMode::from_control(&event_target_value(&ev))})><option value="none">"None"</option><option value="filled">"Filled volume"</option><option value="surface-edge">"Surface · include volume edge"</option><option value="surface-inner">"Surface · exclude volume edge"</option></select></label>
                            <label class="compact-control" title="Use each selected identity's categorical label color, or override it">"3D color "<select prop:value=if label.selected_3d_color.is_none(){"label"}else{"custom"} on:change=move|ev|session.dispatch_label(LabelCommand::SetSelected3dColor{layer:LayerId::new(selected_color_mode_name.clone()),value:(event_target_value(&ev)=="custom").then_some([0,229,255])})><option value="label">"Label color"</option><option value="custom">"Custom"</option></select></label>
                            {label.selected_3d_color.map(|custom|view!{<label title="Custom color for this label layer's selected labels in 3D"><input type="color" aria-label="Custom selected-label color" prop:value=color_hex(custom) on:input=move|ev|if let Some(color)=parse_color_hex(&event_target_value(&ev)){session.dispatch_label(LabelCommand::SetSelected3dColor{layer:LayerId::new(selected_color_name.clone()),value:Some(color)})}/></label>})}
                            <label title="Shade the selected label using smoothed boundary normals"><input type="checkbox" disabled=!label.selected_3d.visible() prop:checked=label.selected_3d.shaded() on:change=move|ev|session.dispatch_label(LabelCommand::SetShadeSelected3d{layer:LayerId::new(shade_name.clone()),value:event_target_checked(&ev)})/>" Shade label"</label>
                        </div>
                        <label><input type="checkbox" prop:checked=label.toggled_only on:change=move|ev|session.dispatch_label(LabelCommand::SetToggledOnly{layer:LayerId::new(toggled_name.clone()),value:event_target_checked(&ev)})/>" Included IDs only"</label>
                        {label.review.as_ref().filter(|review|!review.recently_deleted.is_empty()).map(|review|view!{<div class="recently-deleted">{review.recently_deleted.iter().copied().map(|id|{let name=restore_name.clone();view!{<button class="plain-button" on:click=move|_|session.mutate_label_review(name.clone(),vec![id],ReviewOperation::Restore)>{format!("Restore {id}")}</button>}}).collect_view()}</div>})}
                        <div class="row proofread-controls">
                            <button class="plain-button" class:active=merge_pick.is_some() disabled=!can_edit_map title="Click a segment, then the segment to merge it with" on:click=move|_|session.dispatch_proofread(ProofreadCommand::SetMergePick{layer:LayerId::new(merge_name.clone()),value:if merge_pick.is_some(){None}else{Some(MergePick::First)}})>{match merge_pick{None=>"Merge…".to_owned(),Some(MergePick::First)=>"Merge: pick segment A".to_owned(),Some(MergePick::Second(a))=>format!("Merge {a} with: pick B")}}</button>
                            <button class="plain-button" title="Undo the latest segment map edit" disabled=!segment_map.as_ref().is_some_and(|m|m.can_undo) on:click=move|_|session.undo_segment_map(undo_name.clone())>"Undo merge"</button>
                            {segment_map.as_ref().filter(|m|m.present).map(|m|view!{<span class="layer-meta" title=format!("{} mapped fragments, stored in the {}",m.fragments,m.storage)>{format!("map rev {}",m.revision)}</span>})}
                        </div>
                </LayerCardShell>
            }}/></div>
        </Show>
        <Show when=move||compiled(UiCapability::Overlay(OverlayCapability::Measurements)) && !session.resources.measurements().measurement_tables().get().is_empty()>
            <div class="layer-block"><h3>"Measurement tables"</h3>
            <For each=move||session.resources.measurements().measurement_tables().get() key=|table|table.summary.name.clone() children=move|table|{let name=table.summary.name.clone();let expand_name=name.clone();let color_name=name.clone();let delete_name=name.clone();view!{
                <div class="feature-card"><div class="card-header">
                    <button class="card-disclosure" aria-label="Show or hide measurement settings" aria-expanded=table.expanded.to_string() on:click=move|_|session.dispatch_measurement(MeasurementPresentationCommand::ToggleExpanded{table:expand_name.clone()})>{if table.expanded{"▼"}else{"▶"}}</button>
                    <span class="card-title">{name.clone()}</span><span class="layer-meta">{format!("{} rows{}",table.summary.count,table.summary.region.as_ref().map(|v|format!(" · {v}")).unwrap_or_default())}</span>
                    <CardMenu on_delete=Callback::new(move |_|session.dispatch_measurement(MeasurementPresentationCommand::Delete{table:delete_name.clone()}))/>
                </div>
                <div class="card-content" class:hidden=!table.expanded>
                <label class="compact-control">"Paint labels"<select on:change=move|ev|session.dispatch_measurement(MeasurementPresentationCommand::SetColorBy{table:color_name.clone(),value:event_target_value(&ev).parse::<usize>().ok()})><option value="">"off"</option>{table.summary.columns.iter().enumerate().filter_map(|(i,column)|{let descriptor=PropertyColumnDescriptor::from_object_column(column,false);descriptor.colorable.then(||view!{<option value=i.to_string() prop:selected=table.color_by==Some(i)>{descriptor.label_with_unit()}</option>})}).collect_view()}</select></label>
                {table.color_by.and_then(|column|table.summary.columns.get(column).and_then(|c|c.range).map(|full|(column,full))).map(|(_column,full)|{let range=table.filter.unwrap_or(full);let low=name.clone();let high=name.clone();view!{<div class="measurement-filter"><span>"visible"</span><input type="number" step="any" prop:value=range[0].to_string() on:change=move|ev|{if let Ok(value)=event_target_value(&ev).parse::<f64>(){session.dispatch_measurement(MeasurementPresentationCommand::SetFilter{table:low.clone(),value:[value.min(range[1]),range[1]]});}}/><span>"–"</span><input type="number" step="any" prop:value=range[1].to_string() on:change=move|ev|{if let Ok(value)=event_target_value(&ev).parse::<f64>(){session.dispatch_measurement(MeasurementPresentationCommand::SetFilter{table:high.clone(),value:[range[0],value.max(range[0])]});}}/></div>}})}
                </div>
                </div>
            }}/></div>
        </Show>
        <Show when=move||compiled(UiCapability::Overlay(OverlayCapability::Measurements)) && !session.resources.measurements().object_layers().get().is_empty()>
            <div class="layer-block"><h3>"Objects & measurements"</h3>
            <For each=move||session.resources.measurements().object_layers().get() key=|layer|layer.id().clone() children=move|layer|{let name=layer.summary.name.clone();let count_plane=session.resources.presentation().view_mode().get().single_plane().unwrap_or(Plane::Xy);let drawn=session.resources.measurements().object_drawn_counts().get()[count_plane.index()].get(&name).copied().unwrap_or(0);let table_status=match layer.summary.timepoints{Some(count)=>format!("{} rows · t {}/{}",layer.summary.count,session.resources.workspace().timepoint.get()+1,count),None=>format!("{} rows",layer.summary.count)};let view_status=if *layer.plane_too_dense.get(count_plane){format!("{} detections in view · zoom in to show them (limit 100,000)",layer.plane_totals.get(count_plane))}else if layer.visible&&*layer.plane_decimated.get(count_plane){format!("{drawn} drawn · showing a {} sample of {} in view · zoom in for all",layer.plane_points.get(count_plane).len(),layer.plane_totals.get(count_plane))}else if layer.visible&&drawn!=layer.plane_points.get(count_plane).len(){format!("{drawn} drawn · {} loaded",layer.plane_points.get(count_plane).len())}else if layer.visible{format!("{drawn} detections in view")}else{"Hidden".into()};let gated_count=session.resources.measurements().gate_editor().get().filter(|editor|editor.object_name==name).and_then(|editor|editor.response.map(|response|response.matching));let expand_name=name.clone();let expanded_id=LayerId::new(name.clone());let expanded=Signal::derive(move||session.resources.measurements().object_layers().get().iter().find(|candidate|candidate.id()==&expanded_id).is_some_and(|candidate|candidate.expanded));let header_name=name.clone();let menu_name=name.clone();let visibility_id=layer.id().clone();let object_visible=move||session.resources.measurements().object_layers().with(|layers| {
                layers.iter().any(|layer| layer.id() == &visibility_id && layer.visible)
            });let visible_name=name.clone();let color_name=name.clone();let size_name=name.clone();let opacity_name=name.clone();let slab_name=name.clone();let color_by_name=name.clone();let size_by_name=name.clone();let mode_name=name.clone();let gate_mode_name=name.clone();let restore_name=name.clone();let undo_name=name.clone();let isolate_3d_name=name.clone();let selected_id=selected_object_id(&layer);let tracking=session.resources.features().tracking().get();view!{
                <LayerCardShell expanded=expanded disclosure_label="Show or hide object settings"
                    on_toggle=Callback::new(move|_|session.dispatch_object(ObjectCommand::ToggleExpanded{layer:LayerId::new(expand_name.clone())}))
                    header=Box::new(move||view!{
                        <label class="card-title"><input type="checkbox" prop:checked=object_visible.clone() on:change=move|ev|session.dispatch_object(ObjectCommand::SetVisible{layer:LayerId::new(visible_name.clone()),value:event_target_checked(&ev)})/>{header_name.clone()}</label>
                        {selected_id.map(|id|view!{<span class="layer-meta selected-object-id">{format!("Selected: ID {id}")}</span>})}
                        <ObjectCardMenu name=menu_name table_status=table_status view_status=view_status/>
                    }.into_any())>
                    <div class="row"><label>"Color "<input type="color" prop:value=color_hex(layer.color) on:input=move|ev|if let Some(value)=parse_color_hex(&event_target_value(&ev)){session.dispatch_object(ObjectCommand::SetColor{layer:LayerId::new(color_name.clone()),value})}/></label></div>
                    <label class="compact-control">"Size"<input type="range" min="2" max="40" step="1" prop:value=layer.size.to_string() on:input=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.dispatch_object(ObjectCommand::SetSize{layer:LayerId::new(size_name.clone()),value})}/></label>
                    <label class="compact-control">"Opacity"<input type="range" min="0" max="1" step="0.05" prop:value=layer.opacity.to_string() on:input=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.dispatch_object(ObjectCommand::SetOpacity{layer:LayerId::new(opacity_name.clone()),value})}/></label>
                    <label class="compact-control">"Show"<select on:change=move|ev|{let value=match event_target_value(&ev).as_str(){"toggled"=>ObjectDisplayMode::Toggled,"gated"=>ObjectDisplayMode::Gated,_=>ObjectDisplayMode::All};session.dispatch_object(ObjectCommand::SetDisplayMode{layer:LayerId::new(mode_name.clone()),value})}><option value="all" prop:selected=layer.display_mode==ObjectDisplayMode::All>"all"</option><option value="toggled" prop:selected=layer.display_mode==ObjectDisplayMode::Toggled>"toggled"</option><option value="gated" disabled=move||session.resources.measurements().gate_editor().get().as_ref().is_none_or(|editor|editor.object_name!=gate_mode_name||editor.gate.all.is_empty()) prop:selected=layer.display_mode==ObjectDisplayMode::Gated>"gated"</option></select></label>
                    <label title="Render only the selected object from this table in the 3D view"><input type="checkbox" disabled=selected_id.is_none() prop:checked=layer.isolate_selected_3d on:change=move|ev|session.dispatch_object(ObjectCommand::SetIsolateSelected3d{layer:LayerId::new(isolate_3d_name.clone()),value:event_target_checked(&ev)})/><span>" Only selected in 3D"</span></label>
                    {layer.review.as_ref().map(|review|view!{<div class="feature-inspection">{format!("{} total · {} toggled{} · {} deleted",review.total,review.toggled,gated_count.map(|count|format!(" · {count} gated")).unwrap_or_default(),review.deleted)}</div>})}
                    {layer.review.as_ref().filter(|review|review.can_undo).map(|_|view!{<button class="plain-button" on:click=move|_|session.mutate_object_review(undo_name.clone(),Vec::new(),ReviewOperation::Undo)>"Undo gate application"</button>})}
                    {layer.review.as_ref().filter(|review|!review.recently_deleted.is_empty()).map(|review|view!{<details><summary>{format!("Recently deleted ({})",review.recently_deleted.len())}</summary><div class="recently-deleted">{review.recently_deleted.iter().copied().map(|id|{let name=restore_name.clone();view!{<button class="plain-button" on:click=move|_|session.mutate_object_review(name.clone(),vec![id],ReviewOperation::Restore)>{format!("Restore {id}")}</button>}}).collect_view()}</div></details>})}
                    {layer.summary.has_z.then(||view!{<label class="compact-control">"Z slab"<input type="range" min="0" max="64" step="1" prop:value=layer.slab.to_string() on:input=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.dispatch_object(ObjectCommand::SetSlab{layer:LayerId::new(slab_name.clone()),value})}/></label>})}
                    {let categorical_name=name.clone();view!{<label title="Colour each value of the column by its own hashed colour (as label ids are) instead of on a ramp"><input type="checkbox" prop:checked=layer.categorical on:change=move|ev|session.dispatch_object(ObjectCommand::SetCategorical{layer:LayerId::new(categorical_name.clone()),value:event_target_checked(&ev)})/>" Categorical colours"</label>}}
                    <label class="compact-control">"Color by"<select on:change=move|ev|{let value:Option<usize>=event_target_value(&ev).parse().ok();let current=session.resources.measurements().object_layers().get_untracked().into_iter().find(|v|v.id().as_str()==color_by_name);if let Some(current)=current{let tracked=session.resources.features().tracking().get_untracked();let categorical=value.and_then(|i|current.summary.columns.get(i)).is_some_and(|column| (column.name == "gene_id" && !current.summary.gene_groups.is_empty()) || is_identity_column(&column.name,&current.summary,&tracked));session.dispatch_object(ObjectCommand::SetColorBy{layer:LayerId::new(color_by_name.clone()),value,categorical})}}><option value="">"fixed"</option>{layer.summary.columns.iter().enumerate().filter_map(|(i,column)|{let descriptor=PropertyColumnDescriptor::from_object_column(column,is_identity_column(&column.name,&layer.summary,&tracking));descriptor.colorable.then(||view!{<option value=i.to_string() prop:selected=layer.color_by==Some(i)>{descriptor.label_with_unit()}</option>})}).collect_view()}</select></label>
                    <label class="compact-control" title="3D marker size: a numeric voxel-count column draws each object as a sphere of that volume">"3D size by"<select on:change=move|ev|{let value=event_target_value(&ev).parse().ok();session.dispatch_object(ObjectCommand::SetSizeBy{layer:LayerId::new(size_by_name.clone()),value})}><option value="">"fixed (Size)"</option>{layer.summary.columns.iter().enumerate().filter_map(|(i,column)|{let descriptor=PropertyColumnDescriptor::from_object_column(column,is_identity_column(&column.name,&layer.summary,&tracking));descriptor.plottable.then(||view!{<option value=i.to_string() prop:selected=layer.size_by==Some(i)>{descriptor.label_with_unit()}</option>})}).collect_view()}</select></label>
                    <details class="object-filter-menu"><summary>"Measurement filters"</summary><div>
                    {layer.summary.columns.iter().enumerate()
                        .filter(|(_,meta)|PropertyColumnDescriptor::from_object_column(meta,is_identity_column(&meta.name,&layer.summary,&tracking)).gateable)
                        .filter_map(|(column,meta)|meta.range.map(|range| {
                            let filter=layer.filters[column].unwrap_or(range);
                            let low_name=name.clone();
                            let high_name=name.clone();
                            view! {
                                <div class="measurement-filter">
                                    <span>{meta.name.clone()}</span>
                                    <input type="number" step="any" prop:value=filter[0].to_string()
                                        on:change=move |ev| { if let Ok(value)=event_target_value(&ev).parse::<f64>() {
                                            session.dispatch_object(ObjectCommand::SetFilter { layer:LayerId::new(low_name.clone()), column, value:[value.min(filter[1]),filter[1]] });
                                        }}/>
                                    <span>"–"</span>
                                    <input type="number" step="any" prop:value=filter[1].to_string()
                                        on:change=move |ev| { if let Ok(value)=event_target_value(&ev).parse::<f64>() {
                                            session.dispatch_object(ObjectCommand::SetFilter { layer:LayerId::new(high_name.clone()), column, value:[filter[0],value.max(filter[0])] });
                                        }}/>
                                </div>
                            }
                        })).collect_view()}
                    </div></details>
                    {(layer.visible&&layer.plane_decimated.iter().any(|(_,value)|*value)).then(||view!{<div class="feature-inspection">{format!("XZ/YZ: sampled {} of {} / {} of {} in slab",layer.plane_points.xz.len(),layer.plane_totals.xz,layer.plane_points.yz.len(),layer.plane_totals.yz)}</div>})}
                    {selected_id.map(|id|(id,layer.selected.as_ref().and_then(|selected|selected.values.get("toggled")).and_then(|v|v.as_bool()).unwrap_or(true))).map(|(id,toggled)|{let toggle_name=name.clone();let delete_object_name=name.clone();view!{<div class="row"><button class="plain-button" on:click=move|_|session.mutate_object_review(toggle_name.clone(),vec![id],if toggled{ReviewOperation::Exclude}else{ReviewOperation::Include})>{if toggled{"Exclude"}else{"Include"}}</button><button class="plain-button" on:click=move|_|session.mutate_object_review(delete_object_name.clone(),vec![id],ReviewOperation::Delete)>"Delete object"</button></div>}})}
                    {layer.selected.clone().map(|selected|view!{<ObjectInspectionTable value=selected.values/>})}
                </LayerCardShell>
            }}/>
            {move||session.resources.measurements().object_marker_stats().get().filter(|_|session.resources.measurements().object_layers().get().iter().any(|v|v.visible)).map(|(shown,total)|view!{<div class="feature-inspection" title="Above the 3D budget a deterministic hash of each object ID selects an unbiased sample">{if shown<total{format!("3D: showing {shown} of {total} detections (sampled)")}else{format!("3D: showing all {total} detections")}}</div>})}
            <Show when=move||!session.resources.features().label_layers().get().is_empty()><button class="plain-button" on:click=move|_|{let labels=session.resources.features().label_layers().get_untracked();let objects=session.resources.measurements().object_layers().get_untracked();if let(Some(label),Some(object))=(labels.first(),objects.first()){session.count_regions(label.summary.name.clone(),object.summary.name.clone())}}>"Count objects by atlas region"</button></Show>
            <Show when=move||!session.resources.features().region_counts().get().is_empty()><div class="region-counts">{move||session.resources.features().region_counts().get().into_iter().take(100).map(|row|view!{<div><span>{row.acronym.or(row.name).unwrap_or_else(||format!("ID {}",row.id))}</span><strong>{row.count}</strong></div>}).collect_view()}</div></Show>
            </div>
        </Show>
        <Show when=move||compiled(UiCapability::Overlay(OverlayCapability::Labels)) && !session.resources.features().segmentation_trash().get().is_empty()>
            <div class="layer-block"><details><summary>"Segmentation trash"</summary>
                {move||session.resources.features().segmentation_trash().get().into_iter().map(|entry|{let id=entry.id.clone();view!{<div class="row trash-entry"><span>{format!("{}{}{}",entry.name,if entry.labels{" · labels"}else{""},if entry.objects{" · objects"}else{""})}</span><button class="plain-button" on:click=move|_|session.restore_segmentation(id.clone())>"Restore"</button></div>}}).collect_view()}
            </details></div>
        </Show>
    }
}

#[component]
pub(super) fn LandmarkControls() -> impl IntoView {
    let session = expect_context::<Session>();
    let expanded = RwSignal::new(false);
    let active = move || {
        session.editor_layers(true).into_iter().find(|layer| {
            layer.kind == AnnotationLayerKind::Landmark
                && Some(layer.id) == session.editor_target(true).layer
        })
    };
    let selected = move || {
        active().and_then(|layer| {
            layer.annotations.into_iter().find(|item| {
                Some(item.id) == session.editor_target(true).selected
                    && matches!(
                        item.semantic,
                        Some(newvolim_protocol::AnnotationSemantic::Landmark(_))
                    )
            })
        })
    };
    view! {
        <div class="annotation-editor-panel" on:pointerdown=move |_|{session.activate_annotation_editor(true);} on:focusin=move |_|{session.activate_annotation_editor(true);}>
        <div class="card-header section-card-header">
            <button class="card-disclosure" aria-label="Show or hide landmark settings"
                aria-expanded=move || expanded.get().to_string()
                on:click=move |_| expanded.update(|value| *value = !*value)>
                {move || if expanded.get() { "▼" } else { "▶" }}
            </button>
            <h3>"Landmarks"</h3>
            <button class="plain-button compact-button" disabled=move || session.readonly()
                on:click=move |_| if let Ok(Some(name)) = window().prompt_with_message_and_default(
                    "Name for the new landmark layer", "landmarks"
                ) {
                    let name = name.trim();
                    if !name.is_empty() { session.create_landmark_layer(name.to_owned()); }
                }>"New layer"</button>
            <Show when=move || active().is_some()>
                <CardMenu on_delete=Callback::new(move |_| session.remove_annotation_layer())/>
            </Show>
        </div>
        <Show when=move || expanded.get()>
            <AnnotationSourceControl landmarks=true/>
            <div class="row">
                <select aria-label="Active landmark layer" on:change=move |ev| {
                    session.annotations.select_layer(event_target_value(&ev).parse().ok());
                    session.resources.annotations().dispatch(AnnotationCommand::SelectTool(AnnotationTool::LandmarkSelect));
                }>
                    <option value="">"Select landmark layer…"</option>
                    {move || session.editor_layers(true).into_iter()
                        .filter(|layer| layer.kind == AnnotationLayerKind::Landmark)
                        .map(|layer| view! {
                            <option value=layer.id.to_string()
                                prop:selected=move || session.editor_target(true).layer == Some(layer.id)>{layer.name}</option>
                        }).collect_view()}
                </select>
            </div>
            <Show when=move || active().is_some()>
                <div class="row">
                    <input type="text" class="annotation-name" aria-label="Landmark save target"
                        prop:value=move || active().map(|layer| layer.save_target).unwrap_or_default()
                        on:input=move |ev| {
                            let target = event_target_value(&ev);
                            if let Some(layer) = session.resources.annotations().layer.get_untracked() {
                                session.resources.annotations().change_layer_save_target(layer, target);
                            }
                        }/>
                    <button class="plain-button" on:click=move |_| session.save_annotations()>"Save"</button>
                </div>
                <label class="hint"><input type="checkbox"
                    prop:checked=move || active().is_some_and(|layer| layer.visible)
                    on:change=move |ev| session.set_annotation_visibility(event_target_checked(&ev))/>
                    " Show layer"
                </label>
                <div class="hint">{move || active().map(|layer| format!(
                    "{} landmarks{} · {}",
                    layer.annotations.len(),
                    if layer.dirty { " • unsaved" } else { "" },
                    layer.source_revision
                )).unwrap_or_default()}</div>
                <div class="annotation-list">
                    {move || active().map(|layer| layer.annotations.into_iter().filter_map(|item| {
                        let Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) = item.semantic.as_ref() else { return None; };
                        let id = item.id;
                        let label = item.name.clone().unwrap_or_else(|| landmark.landmark_id.clone());
                        let kind = landmark.landmark_type.clone().unwrap_or_default();
                        Some(view! { <button class="annotation-row"
                            class:active=move || session.editor_target(true).selected == Some(id)
                            title=format!("{} {}", landmark.landmark_id, kind)
                            on:click=move |_| {
                                session.resources.annotations().dispatch(AnnotationCommand::SelectObject(Some(id)));
                                session.resources.annotations().dispatch(AnnotationCommand::SelectTool(AnnotationTool::LandmarkSelect));
                            }>{if kind.is_empty() { label } else { format!("{label} · {kind}") }}</button> })
                    }).collect_view()).unwrap_or_default()}
                </div>
                <Show when=move || selected().is_some()>
                    <div class="annotation-edit">
                        <label>"Name" <input type="text" aria-label="Selected landmark name"
                            prop:value=move || selected().and_then(|item| item.name).unwrap_or_default()
                            on:change=move |ev| { let value = event_target_value(&ev); session.edit_selected_annotation(|item| item.name = (!value.trim().is_empty()).then_some(value)); }/>
                        </label>
                        <label>"Type" <input type="text" aria-label="Selected landmark type"
                            prop:value=move || selected().and_then(|item| match item.semantic {
                                Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) => landmark.landmark_type,
                                _ => None,
                            }).unwrap_or_default()
                            on:change=move |ev| { let value = event_target_value(&ev); session.edit_selected_annotation(|item| {
                                item.label = value.clone();
                                if let Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) = item.semantic.as_mut() {
                                    landmark.landmark_type = (!value.trim().is_empty()).then_some(value);
                                }
                            }); }/>
                        </label>
                        <div class="hint">{move || selected().and_then(|item| match item.semantic {
                            Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) => Some(match landmark.position {
                                LandmarkPosition::D2 { coordinates: [x, y] } => format!("x {x:.3} · y {y:.3}"),
                                LandmarkPosition::D3 { coordinates: [x, y, z] } => format!("x {x:.3} · y {y:.3} · z {z:.3}"),
                            }),
                            _ => None,
                        }).unwrap_or_default()}</div>
                        <div class="row">
                            <button class="plain-button" on:click=move |_| session.resources.annotations().dispatch(AnnotationCommand::SelectTool(AnnotationTool::LandmarkRelocate))>"Relocate"</button>
                            <button class="plain-button" on:click=move |_| if let Some(id) = session.resources.annotations().selected.get_untracked() { session.delete_annotation(id); }>"Delete"</button>
                        </div>
                    </div>
                </Show>
            </Show>
        </Show>
        </div>
    }
}
