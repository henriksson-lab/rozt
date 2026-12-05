//! The viewer ribbon: tabs of labelled tool groups above the panes (View, Annotate, SAM,
//! implemented as a reusable view,
//! Tracking), replacing the floating toolbar that covered the top of the panes.

use super::pane_slot_controls::PaneSlotControls;
use std::collections::HashSet;

use crate::app::application::session::Session;
use crate::app::core::camera::Camera;
use crate::app::core::sam_mask_raster::sam_prompts_can_preview;
#[cfg(feature = "ui-ribbon-vessel")]
use crate::app::features::annotations::vessel_tracing::VesselTraceTab;
use crate::app::services::annotation_store::AnnotationCommand;
use crate::app::services::feature_store::LabelCommand;
use crate::app::services::feature_store::LayerId;
use crate::app::tool_icon::annotation_tool_icon;
use crate::tracking_state::TrackScope;
use crate::ui_capabilities::{
    capability, compiled, compiled_capabilities, PaneCapability as PanePreset,
    RibbonCapability as RibbonTab, ToolCapability as AnnotationTool, ToolWorkspace, UiCapability,
    UiCapabilityClass,
};
use crate::workspace_presentation::{Renderer, ViewMode};
use leptos::prelude::*;
use newvolim_protocol::{
    AnnotationLayerKind, OrthogonalPlane, SamAcceptMode, SamPropagationDirection,
    SamPropagationState,
};

impl RibbonTab {
    fn label(self) -> &'static str {
        crate::ui_capabilities::capability(crate::ui_capabilities::UiCapability::Ribbon(self)).label
    }
}

fn mount_ribbon_tab(tab: RibbonTab, is_2d: Signal<bool>) -> AnyView {
    let spec = capability(UiCapability::Ribbon(tab));
    if !spec.compiled() {
        return view! { <span class="capability-unavailable">{format!("{} is unavailable", spec.label)}</span> }.into_any();
    }
    RIBBON_ADAPTERS
        .iter()
        .find(|adapter| adapter.tab == tab)
        .map(|adapter| (adapter.mount)(is_2d))
        .unwrap_or_else(|| {
            view! { <span class="capability-unavailable">"Ribbon unavailable"</span> }.into_any()
        })
}

#[derive(Clone, Copy)]
struct RibbonAdapter {
    tab: RibbonTab,
    mount: fn(Signal<bool>) -> AnyView,
}

fn mount_view_tab(is_2d: Signal<bool>) -> AnyView {
    view! { <ViewTab is_2d=is_2d/> }.into_any()
}
#[cfg(feature = "ui-ribbon-annotations")]
fn mount_annotate_tab(_: Signal<bool>) -> AnyView {
    view! { <AnnotateTab/> }.into_any()
}
#[cfg(feature = "ui-ribbon-landmarks")]
fn mount_landmarks_tab(_: Signal<bool>) -> AnyView {
    view! { <LandmarksTab/> }.into_any()
}
#[cfg(feature = "ui-ribbon-deform")]
fn mount_deform_tab(_: Signal<bool>) -> AnyView {
    view! { <crate::app::features::deform_ribbon::DeformTab/> }.into_any()
}
#[cfg(feature = "ui-ribbon-fitting")]
fn mount_fitting_tab(_: Signal<bool>) -> AnyView {
    view! { <crate::app::features::fitting::ribbon::FittingTab/> }.into_any()
}
#[cfg(feature = "ui-ribbon-vessel")]
fn mount_vessel_tab(_: Signal<bool>) -> AnyView {
    view! { <VesselTraceTab/> }.into_any()
}
#[cfg(feature = "ui-ribbon-sam")]
fn mount_sam_tab(_: Signal<bool>) -> AnyView {
    view! { <SamTab/> }.into_any()
}
#[cfg(feature = "ui-ribbon-tracking")]
fn mount_tracking_tab(_: Signal<bool>) -> AnyView {
    view! { <TrackingTab/> }.into_any()
}
#[cfg(feature = "ui-ribbon-labels")]
fn mount_proofread_tab(_: Signal<bool>) -> AnyView {
    view! { <crate::app::features::labels::proofread::ProofreadTab/> }.into_any()
}

fn mount_markers_tab(_: Signal<bool>) -> AnyView {
    view! { <super::marker_tools::MarkersTab/> }.into_any()
}

static RIBBON_ADAPTERS: &[RibbonAdapter] = &[
    RibbonAdapter {
        tab: RibbonTab::View,
        mount: mount_view_tab,
    },
    RibbonAdapter { tab: RibbonTab::Markers, mount: mount_markers_tab },
    #[cfg(feature = "ui-ribbon-annotations")]
    RibbonAdapter {
        tab: RibbonTab::Annotate,
        mount: mount_annotate_tab,
    },
    #[cfg(feature = "ui-ribbon-landmarks")]
    RibbonAdapter {
        tab: RibbonTab::Landmarks,
        mount: mount_landmarks_tab,
    },
    #[cfg(feature = "ui-ribbon-deform")]
    RibbonAdapter {
        tab: RibbonTab::Deform,
        mount: mount_deform_tab,
    },
    #[cfg(feature = "ui-ribbon-fitting")]
    RibbonAdapter {
        tab: RibbonTab::Fitting,
        mount: mount_fitting_tab,
    },
    #[cfg(feature = "ui-ribbon-vessel")]
    RibbonAdapter {
        tab: RibbonTab::VesselTrace,
        mount: mount_vessel_tab,
    },
    #[cfg(feature = "ui-ribbon-sam")]
    RibbonAdapter {
        tab: RibbonTab::Sam,
        mount: mount_sam_tab,
    },
    #[cfg(feature = "ui-ribbon-tracking")]
    RibbonAdapter {
        tab: RibbonTab::Tracking,
        mount: mount_tracking_tab,
    },
    #[cfg(feature = "ui-ribbon-labels")]
    RibbonAdapter {
        tab: RibbonTab::Proofread,
        mount: mount_proofread_tab,
    },
];

fn assert_ribbon_adapter_parity() {
    assert!(
        compiled_capabilities(UiCapabilityClass::Ribbon).all(|spec| {
            let UiCapability::Ribbon(tab) = spec.capability else {
                return false;
            };
            RIBBON_ADAPTERS.iter().any(|adapter| adapter.tab == tab)
        })
    );
    assert!(RIBBON_ADAPTERS
        .iter()
        .all(|adapter| capability(UiCapability::Ribbon(adapter.tab)).compiled()));
}

fn select_tool(session: Session, tool: AnnotationTool) {
    match tool.workspace() {
        ToolWorkspace::Landmark => {
            session.activate_annotation_editor(true);
        }
        ToolWorkspace::Annotation => {
            session.activate_annotation_editor(false);
        }
        ToolWorkspace::Global | ToolWorkspace::Sam => {}
    }
    session
        .resources
        .annotations()
        .dispatch(AnnotationCommand::SelectTool(tool));
    session
        .resources
        .annotations()
        .dispatch(AnnotationCommand::ClearDraft);
}

/// One labelled group of a ribbon tab, label underneath as in Office.
#[component]
pub(in crate::app) fn RibbonGroup(label: &'static str, children: Children) -> impl IntoView {
    view! {
        <div class="ribbon-group">
            <div class="ribbon-group-body">{children()}</div>
            <div class="ribbon-group-label">{label}</div>
        </div>
    }
}

#[component]
pub fn Ribbon() -> impl IntoView {
    assert_ribbon_adapter_parity();
    let session = expect_context::<Session>();
    let tab = RwSignal::new(RibbonTab::View);
    let collapsed = RwSignal::new(false);
    // The panes take the space the ribbon leaves. Any change of the ribbon's height (a tab with
    // another height, a details panel shown or hidden, collapsing) goes through the same relayout
    // as a splitter drag, so 2D panes and the 3D view resize their targets.
    let ribbon_node = NodeRef::<leptos::html::Div>::new();
    {
        let observed = StoredValue::new_local(None::<(web_sys::ResizeObserver, wasm_bindgen::closure::Closure<dyn FnMut(js_sys::Array, web_sys::ResizeObserver)>)>);
        let last_height = StoredValue::new(-1.0_f64);
        Effect::new(move |_| {
            let Some(element) = ribbon_node.get() else { return };
            if observed.with_value(Option::is_some) {
                return;
            }
            let target: web_sys::Element = element.clone().into();
            let measured = target.clone();
            let callback = wasm_bindgen::closure::Closure::<dyn FnMut(js_sys::Array, web_sys::ResizeObserver)>::new(
                move |_entries: js_sys::Array, _observer: web_sys::ResizeObserver| {
                    let height = measured.get_bounding_client_rect().height().round();
                    if last_height.get_value() >= 0.0 && last_height.get_value() != height {
                        session.relayout();
                    }
                    last_height.set_value(height);
                },
            );
            if let Ok(observer) = web_sys::ResizeObserver::new(wasm_bindgen::JsCast::unchecked_ref(callback.as_ref())) {
                observer.observe(&target);
                observed.set_value(Some((observer, callback)));
            }
        });
        on_cleanup(move || {
            observed.update_value(|observed| {
                if let Some((observer, _)) = observed.take() {
                    observer.disconnect();
                }
            });
        });
    }
    let marker_selection = expect_context::<super::marker_tools::MarkerSelection>().0;
    let has_markers = move || {
        session.resources.measurements().object_layers().with(|layers| !layers.is_empty())
    };
    Effect::new(move |_| {
        if marker_selection.get().is_some() {
            tab.set(RibbonTab::Markers);
            collapsed.set(false);
        }
    });
    Effect::new(move |_| {
        if tab.get() == RibbonTab::Markers && !has_markers() {
            tab.set(RibbonTab::View);
        }
    });
    let is_2d = move || {
        session
            .resources
            .workspace()
            .voxel_shape
            .get()
            .is_some_and(|shape| shape[2] == 1)
    };
    let has_tracking = move || !session.resources.features().tracking().get().is_empty();
    let has_labels = move || session.identity.dataset().get().is_some();
    // The layer card's "Open Deform tab" asks for the Deform tab through the editor context.
    #[cfg(feature = "ui-ribbon-deform")]
    if let Some(editor) = use_context::<crate::app::features::deformation::DeformationEditor>() {
        let seen = StoredValue::new(editor.open_requests_untracked());
        Effect::new(move |_| {
            let requests = editor.open_requests();
            if requests != seen.get_value() {
                seen.set_value(requests);
                tab.set(RibbonTab::Deform);
                collapsed.set(false);
            }
        });
    }
    // A tab that disappears (no tracking result any more) falls back to View.
    Effect::new(move |_| {
        if tab.get() == RibbonTab::Tracking && !has_tracking() {
            tab.set(RibbonTab::View);
        }
        if tab.get() == RibbonTab::Proofread && !has_labels() {
            tab.set(RibbonTab::View);
        }
    });
    let tab_button = move |which: RibbonTab| {
        view! {
            <button class="ribbon-tab" role="tab" aria-selected=move || (tab.get() == which).to_string()
                class:active=move || tab.get() == which && !collapsed.get()
                on:click=move |_| {
                    tab.set(which);
                    collapsed.set(false);
                    if which==RibbonTab::Landmarks {session.activate_annotation_editor(true);} else if which==RibbonTab::Annotate || which==RibbonTab::VesselTrace {session.activate_annotation_editor(false);}
                    if which == RibbonTab::Proofread {
                        session.proofread.set_tool(Some(crate::app::features::labels::proofread::ProofTool::Select));
                        if let Some(layer) = session.proofread.layer() {
                            let name = layer.summary.name;
                            session.resources.measurements().apply(crate::app::services::measurement_store::MeasurementCommand::Proofread(
                                crate::app::services::measurement_store::ProofreadTransition::LayerSelected { layer: LayerId::new(name.clone()) },
                            ));
                            session.dispatch_label(LabelCommand::SetVisible {
                                layer: LayerId::new(name), value: true,
                            });
                        }
                    }
                }>{which.label()}</button>
        }
    };
    view! {
        <div class="ribbon" node_ref=ribbon_node class:collapsed=move || collapsed.get()>
            <div class="ribbon-tabs" role="tablist">
                <span class="ribbon-global-tools">
                    <button class="ribbon-pan" title="Pan the image (hold Space to pan temporarily)"
                        aria-label="Pan image"
                        class:active=move || session.resources.annotations().tool.get() == AnnotationTool::Pan || session.resources.annotations().temporary_pan.get()
                        on:click=move |_| {
                            session.resources.annotations().dispatch(AnnotationCommand::SelectTool(AnnotationTool::Pan));
                            session.resources.annotations().dispatch(AnnotationCommand::ClearDraft);
                        }>{annotation_tool_icon(AnnotationTool::Pan)}</button>
                    <crate::app::features::undo_history::UndoRedoGroup/>
                </span>
                {compiled_capabilities(UiCapabilityClass::Ribbon).filter_map(|entry| match entry.capability {
                    UiCapability::Ribbon(which) => Some(match which {
                        RibbonTab::Markers => view! { <Show when=has_markers>{tab_button(which)}</Show> }.into_any(),
                        RibbonTab::Tracking => view! { <Show when=has_tracking>{tab_button(which)}</Show> }.into_any(),
                        RibbonTab::Proofread => view! { <Show when=has_labels>{tab_button(which)}</Show> }.into_any(),
                        _ => tab_button(which).into_any(),
                    }),
                    _ => None,
                }).collect_view()}
                <span class="ribbon-mode"></span>
                <button class="ribbon-collapse" title=move || if collapsed.get() { "Show the ribbon" } else { "Hide the ribbon (a tab click shows it again)" }
                    on:click=move |_| collapsed.update(|c| *c = !*c)>{move || if collapsed.get() { "▾" } else { "▴" }}</button>
            </div>
            <Show when=move || !collapsed.get()>
                <div class="ribbon-body">
                    {move || mount_ribbon_tab(tab.get(), Signal::derive(is_2d))}
                </div>
            </Show>
        </div>
    }
}

#[component]
fn LandmarksTab() -> impl IntoView {
    let session = expect_context::<Session>();
    let has_layer = move || {
        session.editor_layers(true).into_iter().any(|layer| {
            Some(layer.id) == session.editor_target(true).layer
                && layer.kind == AnnotationLayerKind::Landmark
        })
    };
    view! {
        <RibbonGroup label="Layer">
            <select aria-label="Active landmark layer" on:change=move |ev| {
                session.activate_annotation_editor(true);
                session.annotations.select_layer(event_target_value(&ev).parse().ok());
                session.resources.annotations().dispatch(AnnotationCommand::SelectTool(AnnotationTool::LandmarkSelect));
            }>
                <option value="" prop:selected=move || !has_layer()>"Select layer…"</option>
                {move || session.editor_layers(true).into_iter()
                    .filter(|layer| layer.kind == AnnotationLayerKind::Landmark)
                    .map(|layer| view! {
                        <option value=layer.id.to_string()
                            prop:selected=move || session.editor_target(true).layer == Some(layer.id)>{layer.name}</option>
                    }).collect_view()}
            </select>
            <button class="tool-button" disabled=move || session.readonly()
                title="Create a named landmark layer" on:click=move |_| {
                    if let Ok(Some(name)) = window().prompt_with_message_and_default(
                        "Name for the new landmark layer", "landmarks"
                    ) {
                        let name = name.trim();
                        if !name.is_empty() { session.create_landmark_layer(name.to_owned()); }
                    }
                }>"New…"</button>
        </RibbonGroup>
        <RibbonGroup label="Tools">
            {[AnnotationTool::LandmarkPlace, AnnotationTool::LandmarkSelect, AnnotationTool::LandmarkRelocate]
                .into_iter().filter(|tool| compiled(UiCapability::Tool(*tool))).map(|tool| view! {
                    <button class="tool-button" title=tool.label() aria-label=tool.label()
                        disabled=move || !has_layer()
                            || (tool != AnnotationTool::LandmarkSelect && session.readonly())
                            || (tool == AnnotationTool::LandmarkRelocate && session.editor_target(true).selected.is_none())
                        class:active=move || session.resources.annotations().tool.get() == tool
                        on:click=move |_| {
                            select_tool(session, tool);
                        }>{annotation_tool_icon(tool)}</button>
                }).collect_view()}
            <button class="tool-button" title="Delete selected landmark"
                disabled=move || session.readonly() || session.editor_target(true).selected.is_none()
                on:click=move |_| if let Some(id) = session.resources.annotations().selected.get_untracked() {
                    session.delete_annotation(id);
                }>"⌫"</button>
        </RibbonGroup>
        <RibbonGroup label="New landmark">
            <label class="ribbon-number">"Name"
                <input type="text" aria-label="Name for the next landmark"
                    prop:value=move || session.resources.annotations().landmark_next_name.get()
                    on:input=move |ev| session.resources.annotations().change_landmark_next_name(event_target_value(&ev))/>
            </label>
            <label class="ribbon-number">"Type"
                <input type="text" aria-label="Type for new landmarks"
                    prop:value=move || session.resources.annotations().landmark_type.get()
                    on:input=move |ev| session.resources.annotations().change_landmark_type(event_target_value(&ev))/>
            </label>
        </RibbonGroup>
        <RibbonGroup label="3D">
            <span class="ribbon-note">"Displayed isosurfaces"</span>
            <Show when=move || session.resources.annotations().landmark_pick_inflight.get()>
                <span class="ribbon-note busy">"Picking…"</span>
            </Show>
        </RibbonGroup>
        <RibbonGroup label="Selection">
            <span class="ribbon-note">{move || session.editor_target(true).selected
                .map(|id| format!("Landmark {id}"))
                .unwrap_or_else(|| "No landmark selected".into())}</span>
        </RibbonGroup>
    }
}

#[component]
fn ViewTab(is_2d: Signal<bool>) -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <RibbonGroup label="Layout">
            <select aria-label="Pane layout" title="Pane layout" on:change=move|ev|{
                let key=event_target_value(&ev);
                if let Some(pane)=PanePreset::from_layout_key(&key) { session.set_pane_preset(pane); }
                else { match key.as_str(){ "xz"=>session.set_view_mode(ViewMode::Xz), "yz"=>session.set_view_mode(ViewMode::Yz), "3d"=>session.set_view_mode(ViewMode::Volume), _=>{} } }
            }>
                <Show when=move||!is_2d.get()><option value="grid" prop:selected=move||session.resources.presentation().pane_preset().get()==PanePreset::VolumeReview&&session.resources.presentation().view_mode().get()==ViewMode::Grid>"2×2 review"</option></Show>
                <Show when=move||!is_2d.get() && compiled(UiCapability::Pane(PanePreset::VolumeGate))><option value="volume-gate" prop:selected=move||session.resources.presentation().pane_preset().get()==PanePreset::VolumeGate>"Volume + gate"</option></Show>
                <Show when=move||!is_2d.get() && compiled(UiCapability::Pane(PanePreset::VolumeMovie))><option value="volume-movie" prop:selected=move||session.resources.presentation().pane_preset().get()==PanePreset::VolumeMovie>"3D + movie"</option></Show>
                <option value="xy" prop:selected=move||session.resources.presentation().pane_preset().get()==PanePreset::TwoDReview&&session.resources.presentation().view_mode().get()==ViewMode::Xy>"XY"</option>
                <Show when=move||!is_2d.get()>
                    <option value="xz" prop:selected=move||session.resources.presentation().view_mode().get()==ViewMode::Xz>"XZ"</option>
                    <option value="yz" prop:selected=move||session.resources.presentation().view_mode().get()==ViewMode::Yz>"YZ"</option>
                    <option value="3d" prop:selected=move||session.resources.presentation().view_mode().get()==ViewMode::Volume>"3D"</option>
                </Show>
                <Show when=move||compiled(UiCapability::Pane(PanePreset::TwoDGate))><option value="2d-gate" prop:selected=move||session.resources.presentation().pane_preset().get()==PanePreset::TwoDGate>"XY + gate"</option></Show>
                <Show when=move||compiled(UiCapability::Pane(PanePreset::TwoDMovie))><option value="2d-movie" prop:selected=move||session.resources.presentation().pane_preset().get()==PanePreset::TwoDMovie>"XY + movie"</option></Show>
                <Show when=move||compiled(UiCapability::Pane(PanePreset::TwoDProfile)) && session.resources.measurements().line_profile().get().is_some()><option value="2d-profile" prop:selected=move||session.resources.presentation().pane_preset().get()==PanePreset::TwoDProfile>"XY + profile"</option></Show>
                <Show when=move||compiled(UiCapability::Pane(PanePreset::TwoDLineage)) && !session.resources.features().tracking().get().is_empty()><option value="2d-lineage" prop:selected=move||session.resources.presentation().pane_preset().get()==PanePreset::TwoDLineage>"XY + lineage"</option><option value="2d-series" prop:selected=move||session.resources.presentation().pane_preset().get()==PanePreset::TwoDSeries>"XY + time series"</option></Show>
            </select>
            <Show when=move || !compiled(UiCapability::Pane(session.resources.presentation().pane_preset().get()))>
                <span class="capability-unavailable" data-capability=move || capability(UiCapability::Pane(session.resources.presentation().pane_preset().get())).id>
                    "Saved layout unavailable in this build"
                </span>
            </Show>
        </RibbonGroup>
        <Show when=move || compiled(UiCapability::Tool(AnnotationTool::Profile))><RibbonGroup label="Measure">
            <button class="tool-button" title="Draw a line intensity profile" aria-label="Line profile"
                class:active=move || session.resources.annotations().tool.get() == AnnotationTool::Profile
                on:click=move |_| {
                    session.resources.annotations().dispatch(AnnotationCommand::SelectTool(AnnotationTool::Profile));
                    session.resources.annotations().dispatch(AnnotationCommand::ClearDraft);
                }>{annotation_tool_icon(AnnotationTool::Profile)}</button>
        </RibbonGroup></Show>
        <RibbonGroup label="Navigation">
            <label class="ribbon-check" title="Keep the shared crosshair fixed while wheel zooming linked orthogonal panes">
                <input type="checkbox" prop:checked=move || session.resources.presentation().centered_2d_zoom().get()
                    on:change=move |ev| session.resources.presentation().apply(crate::app::services::presentation_store::PresentationCommand::CenteredZoomChanged(event_target_checked(&ev)))/>
                "Centre zoom"
            </label>
            <label class="ribbon-check" title="Mark the 3D position under the pointer in every other pane (2D and 3D)">
                <input type="checkbox" prop:checked=move || session.resources.presentation().linked_cursor().get()
                    on:change=move |ev| session.resources.presentation().apply(crate::app::services::presentation_store::PresentationCommand::LinkedCursorChanged(event_target_checked(&ev)))/>
                "Linked cursor"
            </label>
        </RibbonGroup>
        <super::sidebar_saved_views::BookmarkRibbon/>
        <div class="ribbon-group active-pane-group"><div class="ribbon-group-body">
            <PaneSlotControls
                pane=Signal::derive(move || session.resources.presentation().active_pane().get())
                compact=true/>
            <button class="tool-button" title="Previous plane bookmark of this view ([); saved views are under Saved views"
                on:click=move |_| super::pane_slot_controls::step_plane_bookmark(session, -1)>"◀"</button>
            <button class="tool-button" title="Next plane bookmark (])"
                on:click=move |_| super::pane_slot_controls::step_plane_bookmark(session, 1)>"▶"</button>
        </div><div class="ribbon-group-label">{move || {
            let slot = session.resources.presentation().active_pane().get();
            let names = ["top left", "bottom left", "top right", "bottom right"];
            format!("Active pane · {}", names.get(usize::from(slot)).copied().unwrap_or("pane"))
        }}</div></div>
        <Show when=move || !is_2d.get()>
            <RibbonGroup label="3D">
                <select class="compact-select" aria-label="3D renderer"
                    title="3D renderer: Server renders volume frames on the server; WebGPU renders in this browser and fetches only the chunks it misses"
                    prop:value=move || if session.resources.presentation().renderer().get() == Renderer::Browser { "browser" } else { "server" }
                    on:change=move |ev| session.set_renderer(if event_target_value(&ev) == "browser" { Renderer::Browser } else { Renderer::Server })>
                    <option value="server">"Server"</option>
                    <option value="browser">"WebGPU"</option>
                </select>
                <button class="tool-button" title="Reset only the 3D camera" on:click=move |_| { session.resources.presentation().apply(crate::app::services::presentation_store::PresentationCommand::CameraChanged(Camera::default())); session.request_volume(); }>"Reset camera"</button>
            </RibbonGroup>
        </Show>
    }
}

#[component]
fn AnnotateTab() -> impl IntoView {
    let session = expect_context::<Session>();
    // Tools that create annotations need write access; inspection does not.
    let tool_button = move |tool: AnnotationTool| {
        let writes = !matches!(
            tool,
            AnnotationTool::Pan | AnnotationTool::Select | AnnotationTool::Profile
        );
        view! {
            <button class="tool-button" title=tool.label() aria-label=tool.label()
                disabled=move || writes && session.readonly()
                class:active=move || session.resources.annotations().tool.get() == tool
                on:click=move |_| {
                    select_tool(session, tool);
                }>{annotation_tool_icon(tool)}</button>
        }
    };
    view! {
        <RibbonGroup label="Regions">
            {[AnnotationTool::Point, AnnotationTool::Rectangle, AnnotationTool::Ellipse, AnnotationTool::Polygon, AnnotationTool::FreehandRegion]
                .into_iter().filter(|tool| compiled(UiCapability::Tool(*tool))).map(tool_button).collect_view()}
        </RibbonGroup>
        <RibbonGroup label="Lines">
            {[AnnotationTool::Polyline, AnnotationTool::FreehandLine].into_iter().filter(|tool| compiled(UiCapability::Tool(*tool))).map(tool_button).collect_view()}
        </RibbonGroup>
        <RibbonGroup label="Edit">
            {tool_button(AnnotationTool::Select)}
        </RibbonGroup>
    }
}

#[component]
fn SamTab() -> impl IntoView {
    let session = expect_context::<Session>();
    let can_preview = move || {
        sam_prompts_can_preview(&session.resources.segmentation().prompts().get())
            || session
                .resources
                .segmentation()
                .mask_session()
                .get()
                .is_some_and(|mask| mask.tile_count > 0)
    };
    view! {
        <RibbonGroup label="Work area">
            <button class="tool-button" class:active=move || session.resources.annotations().tool.get() == AnnotationTool::SamArea
                disabled=move || session.readonly()
                title="Draw a new bounded SAM work area in XY" aria-label="New SAM work area"
                on:click=move |_| { session.resources.annotations().dispatch(AnnotationCommand::SelectTool(AnnotationTool::SamArea)); session.resources.annotations().dispatch(AnnotationCommand::ClearDraft); }>{annotation_tool_icon(AnnotationTool::SamArea)}</button>
        </RibbonGroup>
            <RibbonGroup label="Annotation type">
                <select class="sam-type-select" aria-label="Current SAM annotation type" title="Type assigned when the displayed label is saved"
                    on:change=move |ev| {
                        if let Ok(class_id) = event_target_value(&ev).parse::<u32>() {
                            session.sam_actions().set_sam_annotation_type(class_id);
                        }
                    }>
                    {move || session.resources.segmentation().label_schema().get().classes.into_iter()
                        .filter(|class| !class.disabled)
                        .map(|class| {
                            let class_id = class.class_id;
                            view! { <option value=class_id prop:selected=move || session.resources.segmentation().active_class_id().get() == class_id>{class.name}</option> }
                        }).collect_view()}
                </select>
            </RibbonGroup>
            <RibbonGroup label="Prompts">
                <Show when=move || session.resources.segmentation().work_area().get().is_none()
                    && !session.resources.segmentation().work_areas().get().is_empty()>
                    <span class="ribbon-note">"Select a SAM work area in the sidebar"</span>
                </Show>
                {[AnnotationTool::SamPositive, AnnotationTool::SamNegative, AnnotationTool::SamBox, AnnotationTool::SamPolygon,
                    AnnotationTool::SamBrushAdd, AnnotationTool::SamBrushSubtract, AnnotationTool::SamBrushErase]
                    .into_iter().filter(|tool| compiled(UiCapability::Tool(*tool))).map(|tool| view! {
                        <button class="tool-button" title=tool.label() aria-label=tool.label()
                            disabled=move || session.resources.segmentation().work_area().get().is_none() || !session.sam_tool_supported(tool)
                            class:active=move || session.resources.annotations().tool.get() == tool
                            on:click=move |_| select_tool(session, tool)>{annotation_tool_icon(tool)}</button>
                    }).collect_view()}
                <label class="sam-brush-size" title="Brush diameter in screen pixels; [ and ] or Shift+wheel resize it">"Size"
                    <input type="range" min="2" max="256" step="1" aria-label="SAM brush diameter"
                        prop:value=move || session.resources.segmentation().brush_diameter().get().to_string()
                        on:input=move |ev| { if let Ok(value)=event_target_value(&ev).parse::<f64>() { session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::BrushDiameterSet(value.clamp(2.0,512.0))); } }/>
                    <input class="sam-brush-number" type="number" min="2" max="512" step="1" aria-label="SAM brush diameter in screen pixels"
                        prop:value=move || format!("{:.0}", session.resources.segmentation().brush_diameter().get())
                        on:change=move |ev| { if let Ok(value)=event_target_value(&ev).parse::<f64>() { session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::BrushDiameterSet(value.clamp(2.0,512.0))); } }/>
                    <span>"px"</span>
                </label>
            </RibbonGroup>
            <RibbonGroup label="Prompt history">
                <button class="tool-button" title="Clear SAM prompts" on:click=move |_| session.sam_actions().clear_sam_prompts()>"Clear"</button>
            </RibbonGroup>
            <RibbonGroup label="Edit label">
                {[AnnotationTool::SamCorrectionPick, AnnotationTool::SamCorrectionAdd, AnnotationTool::SamCorrectionRemove]
                    .into_iter().filter(|tool| compiled(UiCapability::Tool(*tool))).map(|tool| view! {
                        <button class="tool-button" title=tool.label() aria-label=tool.label()
                            disabled=move || session.resources.segmentation().preview().get().is_none()
                            class:active=move || session.resources.annotations().tool.get() == tool
                            on:click=move |_| select_tool(session, tool)>{annotation_tool_icon(tool)}</button>
                    }).collect_view()}
                <button class="tool-button" disabled=move || session.resources.segmentation().corrections().get().is_empty()
                    title="Remove every direct correction and reveal the model proposal"
                    on:click=move |_| session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::CorrectionsCleared)>"Clear"</button>
            </RibbonGroup>
            <RibbonGroup label="Preview · Save label">
                <button class="tool-button primary" disabled=move || session.resources.segmentation().inference().get()
                    || session.resources.segmentation().work_area().get().is_none() || !can_preview()
                    title="Run SAM for the current prompts" on:click=move |_| session.sam_actions().request_sam_preview()>"Preview"</button>
                <Show when=move || session.resources.segmentation().inference().get()><span class="busy">"●"</span></Show>
                <Show when=move || !can_preview()>
                    <span class="ribbon-note">"Place a positive point, box, or label first"</span>
                </Show>
                {move || session.resources.segmentation().preview().get().map(|preview| view! {
                    <span class="sam-candidates">
                        {preview.candidates.into_iter().map(|candidate| {
                            let id = candidate.candidate;
                            let score = candidate.score;
                            view! {
                                <button class="tool-button" class:active=move || session.resources.segmentation().candidate().get() == id
                                    title=format!("Candidate {} score {:.3}",id+1,score)
                                    on:click=move |_| session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::CandidateSelected(id))>{format!("{score:.2}")}</button>
                            }
                        }).collect_view()}
                    </span>
                })}
                <Show when=move || session.resources.segmentation().preview().get().is_some() && session.resources.segmentation().propagation().get().is_none()>
                    <select aria-label="SAM commit operation" title="How the selected candidate changes the label result"
                        on:change=move |ev| {
                            let mode = match event_target_value(&ev).as_str() {
                                "add" => SamAcceptMode::Add,
                                "replace" => SamAcceptMode::Replace,
                                "subtract" => SamAcceptMode::Subtract,
                                _ => SamAcceptMode::NewResult,
                            };
                            session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::AcceptModeSelected(mode));
                            if mode != SamAcceptMode::NewResult {
                                let current = session.resources.segmentation().result_name().get_untracked();
                                let labels = session.resources.features().label_layers().get_untracked();
                                if !labels.iter().any(|label| label.summary.name == current) {
                                    if let Some(label) = labels.first() {
                                        session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::ResultNamed(label.summary.name.clone()));
                                    }
                                }
                            }
                        }>
                        <option value="new" prop:selected=move || session.resources.segmentation().accept_mode().get() == SamAcceptMode::NewResult>"New label layer"</option>
                        <option value="replace" prop:selected=move || session.resources.segmentation().accept_mode().get() == SamAcceptMode::Replace>"Replace label ID"</option>
                        <option value="add" prop:selected=move || session.resources.segmentation().accept_mode().get() == SamAcceptMode::Add>"Add to label ID"</option>
                        <option value="subtract" prop:selected=move || session.resources.segmentation().accept_mode().get() == SamAcceptMode::Subtract>"Erase from label ID"</option>
                    </select>
                    <Show when=move || session.resources.segmentation().accept_mode().get() == SamAcceptMode::NewResult
                        fallback=move || view! {
                            <select class="sam-result-name" aria-label="Existing label result"
                                on:change=move |ev| session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::ResultNamed(event_target_value(&ev)))>
                                {move || session.resources.features().label_layers().get().into_iter().map(|label| {
                                    let name = label.summary.name;
                                    view! { <option value=name.clone() prop:selected=move || session.resources.segmentation().result_name().get() == name>{name.clone()}</option> }
                                }).collect_view()}
                            </select>
                            <label class="sam-label-id" title="Nonzero label ID to edit">"ID"
                                <input type="number" min="1" step="1" prop:value=move || session.resources.segmentation().label_id().get().to_string()
                                    on:change=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<u64>() { session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::LabelIdSelected(value.max(1))); } }/>
                            </label>
                        }>
                        <input class="sam-result-name" aria-label="SAM result name" title="New label result name"
                            prop:value=move || session.resources.segmentation().result_name().get()
                            on:input=move |ev| session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::ResultNamed(event_target_value(&ev)))/>
                    </Show>
                    <button class="tool-button primary" disabled=move || session.resources.segmentation().inference().get() || session.resources.segmentation().result_name().get().trim().is_empty()
                        title="Write the displayed label to the chosen label layer"
                        on:click=move |_| session.sam_actions().accept_sam_preview()>{move || match session.resources.segmentation().accept_mode().get() {
                            SamAcceptMode::NewResult => "Save new label",
                            SamAcceptMode::Add => "Add label",
                            SamAcceptMode::Replace => "Replace label",
                            SamAcceptMode::Subtract => "Erase label",
                        }}</button>
                </Show>
            </RibbonGroup>
            <RibbonGroup label="Propagate through z">
                <label class="sam-z-range" title="Inclusive z range for SAM propagation">"z"
                    <input type="number" min="0" aria-label="SAM propagation first z"
                        prop:value=move || session.resources.segmentation().z_start().get().to_string()
                        on:change=move |ev| { if let Ok(value)=event_target_value(&ev).parse::<u32>() { session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::PropagationRangeStart(value)); } }/>
                    <span>"–"</span>
                    <input type="number" min="0" aria-label="SAM propagation last z"
                        prop:value=move || session.resources.segmentation().z_end().get().to_string()
                        on:change=move |ev| { if let Ok(value)=event_target_value(&ev).parse::<u32>() { session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::PropagationRangeEnd(value)); } }/>
                </label>
                <select aria-label="SAM propagation direction" title="Direction from the prompted slice"
                    on:change=move |ev| session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::PropagationDirectionSelected(match event_target_value(&ev).as_str() {
                        "forward" => SamPropagationDirection::Forward,
                        "reverse" => SamPropagationDirection::Reverse,
                        _ => SamPropagationDirection::Both,
                    }))>
                    <option value="both" prop:selected=move || session.resources.segmentation().direction().get() == SamPropagationDirection::Both>"Both"</option>
                    <option value="forward" prop:selected=move || session.resources.segmentation().direction().get() == SamPropagationDirection::Forward>"Forward"</option>
                    <option value="reverse" prop:selected=move || session.resources.segmentation().direction().get() == SamPropagationDirection::Reverse>"Reverse"</option>
                </select>
                <button class="tool-button primary" disabled=move || { session.resources.segmentation().inference().get() || session.resources.segmentation().z_start().get() > session.resources.segmentation().z_end().get()
                        || session.resources.segmentation().work_area().get().is_some_and(|area| area.plane != OrthogonalPlane::Xy) }
                    title="Propagate an XY label through the z stack" on:click=move |_| session.sam_actions().start_sam_propagation()>"Propagate z"</button>
                <Show when=move || session.resources.segmentation().propagation().get().is_some_and(|status| status.state == SamPropagationState::Ready)>
                    <input class="sam-result-name" aria-label="Propagated SAM result name"
                        title="New 3D label result name" prop:value=move || session.resources.segmentation().result_name().get()
                        on:input=move |ev| session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::ResultNamed(event_target_value(&ev)))/>
                    <label class="sam-label-id" title="Nonzero label ID for the propagated object">"ID"
                        <input type="number" min="1" step="1" prop:value=move || session.resources.segmentation().label_id().get().to_string()
                            on:change=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<u64>() { session.resources.segmentation().apply(crate::app::services::segmentation_store::SegmentationCommand::LabelIdSelected(value.max(1))); } }/>
                    </label>
                    <button class="tool-button" disabled=move || session.resources.segmentation().inference().get()
                        title="Correct the propagated object from prompts on this slice"
                        on:click=move |_| session.sam_actions().correct_sam_propagation()>"Correct z"</button>
                    <button class="tool-button primary"
                        disabled=move || session.resources.segmentation().inference().get() || session.resources.segmentation().result_name().get().trim().is_empty()
                        title="Publish all propagated slices as one 3D label object and measurement row"
                        on:click=move |_| session.sam_actions().commit_sam_propagation()>"Save 3D label"</button>
                </Show>
                <Show when=move || session.resources.segmentation().propagation().get().is_some_and(|status| !status.state.terminal())>
                    <button class="tool-button" title="Cancel z propagation"
                        on:click=move |_| session.sam_actions().cancel_sam_propagation()>"Cancel"</button>
                </Show>
                {move || session.resources.segmentation().propagation().get().map(|status| view! {
                    <span class="sam-propagation-progress" title=format!("{:?}", status.state)>
                        {format!("{}/{} z", status.completed, status.total)}
                    </span>
                })}
            </RibbonGroup>
    }
}

#[component]
fn TrackingTab() -> impl IntoView {
    let session = expect_context::<Session>();
    let has_drift = move || {
        session
            .resources
            .features()
            .tracking()
            .get()
            .iter()
            .any(|s| s.has_drift)
    };
    let has_track = move || {
        session
            .resources
            .features()
            .selected_track()
            .get()
            .is_some()
    };
    view! {
        <RibbonGroup label="Display">
            <label class="ribbon-check" title="Show trajectory paths in XY and 3D">
                <input type="checkbox" prop:checked=move || session.resources.features().trail_settings().get().enabled
                    on:change=move |ev| session.tracking_actions().set_tracking_paths(event_target_checked(&ev))/>
                "Paths"
            </label>
            <label class="ribbon-check" title="Show only cells and paths in the selected track or lineage, in XY and 3D">
                <input type="checkbox" disabled=move || !has_track() prop:checked=move || session.resources.features().trail_settings().get().selected_only
                    on:change=move |ev| session.tracking_actions().set_tracking_isolation(event_target_checked(&ev))/>
                "Show selected only"
            </label>
            <label class="ribbon-check" title="Align paths with the current frame using the estimated image drift">
                <input type="checkbox" disabled=move || !has_drift() prop:checked=move || session.resources.features().trail_settings().get().drift
                    on:change=move |ev| session.tracking_actions().set_tracking_drift_compensation(event_target_checked(&ev))/>
                "Correct drift"
            </label>
            <label class="ribbon-number">"Selection"
                <select disabled=move || !has_track() on:change=move |ev|session.tracking_actions().set_tracking_scope(match event_target_value(&ev).as_str(){"lineage"=>TrackScope::Lineage,"ancestors"=>TrackScope::Ancestors,"descendants"=>TrackScope::Descendants,_=>TrackScope::Track})>
                    {[(TrackScope::Track,"track","Track"),(TrackScope::Lineage,"lineage","Whole lineage"),(TrackScope::Ancestors,"ancestors","Ancestors"),(TrackScope::Descendants,"descendants","Descendants")].into_iter().map(|(scope,value,name)|view!{
                        <option value=value prop:selected=move ||session.resources.features().selected_track().get().is_some_and(|s|s.scope==scope)>{name}</option>
                    }).collect_view()}
                </select>
            </label>
            <span class="ribbon-note">{move || {let n=session.resources.features().trails().with(|trails|trails.get(OrthogonalPlane::Xy).segments.iter().map(|s|s.track).collect::<HashSet<_>>().len());if session.resources.features().trail_settings().get().enabled{format!("{n} paths")}else{String::new()}}}</span>
        </RibbonGroup>
        <RibbonGroup label="Track">
            <span class="ribbon-note">{move || session.resources.features().selected_track().get().map(|s| format!("track {}", s.track_id)).unwrap_or_else(|| "click a cell".into())}</span>
            <button class="tool-button" class:active=move || session.resources.annotations().tool.get() == AnnotationTool::Select
                title="Inspect a cell or annotation in the XY view" on:click=move |_| {
                    session.resources.annotations().dispatch(AnnotationCommand::SelectTool(AnnotationTool::Select));
                    session.resources.annotations().dispatch(AnnotationCommand::ClearDraft);
                }>"Inspect"</button>
            <button class="tool-button" disabled=move || !has_track() title="Previous frame of the track ([)" on:click=move |_| session.tracking_actions().step_track(-1)>"◀"</button>
            <button class="tool-button" disabled=move || !has_track() title="Next frame of the track (])" on:click=move |_| session.tracking_actions().step_track(1)>"▶"</button>
            <button class="tool-button" disabled=move || !has_track() title="Parent track ({)" on:click=move |_| session.tracking_actions().jump_lineage(false)>"⤒"</button>
            <button class="tool-button" disabled=move || !has_track() title="Child track (})" on:click=move |_| session.tracking_actions().jump_lineage(true)>"⤓"</button>
            <button class="tool-button" disabled=move || !has_track() title="Clear the selected track" on:click=move |_| session.tracking_actions().clear_track()>"×"</button>
        </RibbonGroup>
        <RibbonGroup label="Panels">
            <button class="tool-button" class:active=move || session.resources.presentation().pane_preset().get() == PanePreset::TwoDLineage
                title="XY slice with the lineage tree" on:click=move |_| session.set_pane_preset(PanePreset::TwoDLineage)>"Lineage"</button>
            <button class="tool-button" class:active=move || session.resources.presentation().pane_preset().get() == PanePreset::TwoDSeries
                title="XY slice with measurements over time" on:click=move |_| session.set_pane_preset(PanePreset::TwoDSeries)>"Time series"</button>
            <button class="tool-button" class:active=move || session.resources.presentation().pane_preset().get() == PanePreset::TwoDReview
                title="XY slice only" on:click=move |_| session.set_pane_preset(PanePreset::TwoDReview)>"XY only"</button>
        </RibbonGroup>
    }
}
