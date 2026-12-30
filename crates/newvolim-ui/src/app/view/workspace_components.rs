//! Workspace composition views.

use super::ortho_components::OrthoPaneLeaf;
use super::plane_gl_renderer::{PlaneGlWorkspace, PlaneGlWorkspaceCanvas};
use crate::app::application::session::Session;
#[cfg(feature = "ui-pane-gating")]
use crate::app::features::measurements::gating_view::GatePanel;
use crate::app::features::measurements::gating_view::{AxisSliders, VolumePane, YAxisSlider};
#[cfg(feature = "ui-pane-tracking")]
use crate::app::features::tracking::view::{LineagePanel, TimeSeriesPanel};
use crate::app::services::feature_store::LayerId;
use crate::app::services::measurement_store::{
    MeasurementCommand, ProfileTransition, ProofreadTransition,
};
use crate::app::services::presentation_store::PresentationCommand;
use crate::app::services::segmentation_store::SegmentationCommand;
use crate::app::view::ribbon::Ribbon;
use crate::app::view::sidebar_saved_views::MoviePane;
use crate::measurement_gate::MeasurementLut;
use crate::overlay_colors::color_hex;
use crate::plane_mapping::normalize_profile_channels;
use crate::ui_capabilities::PaneCapability as PanePreset;
use crate::ui_capabilities::{capability, PaneCapability, UiCapability};
use crate::workspace_presentation::{
    PaneContent, PaneId, PaneLayout, PaneSplitId, PaneSurfaceBackend, Renderer, SplitAxis,
};
use leptos::prelude::*;
use newvolim_protocol::{LineProfile as LineProfileResponse, ProfileSample, ReviewOperation};
use wasm_bindgen::prelude::*;

fn unavailable_pane_view(id: &str, reason: &str) -> AnyView {
    view! {
        <section class="pane capability-unavailable">
            <div class="pane-empty">
                <strong>"Pane unavailable"</strong>
                <span>{format!("{id} · {reason}")}</span>
            </div>
        </section>
    }
    .into_any()
}

fn pane_content_capability(content: PaneContent) -> Option<PaneCapability> {
    match content {
        PaneContent::GateEditor => Some(PaneCapability::TwoDGate),
        PaneContent::LineProfile => Some(PaneCapability::TwoDProfile),
        PaneContent::Lineage => Some(PaneCapability::TwoDLineage),
        PaneContent::TimeSeries => Some(PaneCapability::TwoDSeries),
        PaneContent::MovieEditor => Some(PaneCapability::TwoDMovie),
        PaneContent::Slice(_) | PaneContent::Volume3D | PaneContent::Empty | PaneContent::Spectrum => None,
    }
}

#[component]
fn PaneSplitDivider(axis: SplitAxis, id: PaneSplitId) -> impl IntoView {
    let session = expect_context::<Session>();
    let dragging = StoredValue::new(false);
    let update = move |ev: &web_sys::PointerEvent| {
        if !dragging.get_value() {
            return;
        }
        let Some(parent) = ev
            .current_target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            .and_then(|element| element.parent_element())
        else {
            return;
        };
        let rect = parent.get_bounding_client_rect();
        let ratio = match axis {
            SplitAxis::Horizontal => (ev.client_x() as f64 - rect.left()) / rect.width().max(1.0),
            SplitAxis::Vertical => (ev.client_y() as f64 - rect.top()) / rect.height().max(1.0),
        }
        .clamp(0.2, 0.8);
        match id {
            PaneSplitId::Analysis => session
                .resources
                .presentation()
                .apply(PresentationCommand::AnalysisSplitResized(ratio)),
            PaneSplitId::GridX => {
                let mut ratios = session
                    .resources
                    .presentation()
                    .grid_split_ratio()
                    .get_untracked();
                ratios[0] = ratio;
                session
                    .resources
                    .presentation()
                    .apply(PresentationCommand::GridSplitResized(ratios));
            }
            PaneSplitId::GridY => {
                let mut ratios = session
                    .resources
                    .presentation()
                    .grid_split_ratio()
                    .get_untracked();
                ratios[1] = ratio;
                session
                    .resources
                    .presentation()
                    .apply(PresentationCommand::GridSplitResized(ratios));
            }
        }
    };
    let persist = move || {
        let Ok(Some(storage)) = window().local_storage() else {
            return;
        };
        match id {
            PaneSplitId::Analysis => {
                let _ = storage.set_item(
                    "rozt.analysisSplitRatio",
                    &session
                        .resources
                        .presentation()
                        .analysis_split_ratio()
                        .get_untracked()
                        .to_string(),
                );
            }
            PaneSplitId::GridX | PaneSplitId::GridY => {
                let ratios = session
                    .resources
                    .presentation()
                    .grid_split_ratio()
                    .get_untracked();
                let _ = storage.set_item("rozt.gridSplitX", &ratios[0].to_string());
                let _ = storage.set_item("rozt.gridSplitY", &ratios[1].to_string());
            }
        }
    };
    view! {
        <div class="pane-split-divider" class:vertical=axis==SplitAxis::Vertical
            on:pointerdown=move |ev| { dragging.set_value(true); if let Some(target)=ev.current_target().and_then(|target|target.dyn_into::<web_sys::Element>().ok()){let _=target.set_pointer_capture(ev.pointer_id());} }
            on:pointermove=move |ev|update(&ev)
            on:pointerup=move |_|{dragging.set_value(false);persist();session.relayout()}
            on:pointercancel=move |_|dragging.set_value(false)></div>
    }
}

fn pane_backend(content: PaneContent, renderer: Renderer) -> PaneSurfaceBackend {
    match content {
        PaneContent::Slice(_) => PaneSurfaceBackend::SharedWebGl2dViewport,
        PaneContent::Volume3D if renderer == Renderer::Browser => {
            PaneSurfaceBackend::BrowserWebGpuVolume
        }
        PaneContent::Volume3D => PaneSurfaceBackend::ServerVolumeFrame,
        _ => PaneSurfaceBackend::DomPanel,
    }
}

#[component]
fn PaneSurfaceLeaf(
    workspace: PlaneGlWorkspace,
    id: PaneId,
    content: PaneContent,
    backend: PaneSurfaceBackend,
) -> impl IntoView {
    let anchor = NodeRef::<leptos::html::Div>::new();
    let registration = StoredValue::<
        Option<super::plane_gl_renderer::PlaneLayoutRegistration>,
        LocalStorage,
    >::new_local(None);
    let workspace = StoredValue::<PlaneGlWorkspace, LocalStorage>::new_local(workspace);
    Effect::new(move |_| {
        if registration.with_value(Option::is_some) {
            return;
        }
        let Some(element) = anchor.get() else {
            return;
        };
        registration.set_value(Some(workspace.with_value(|workspace| {
            workspace.register_pane_anchor(id, content, backend, element.into())
        })));
    });
    on_cleanup(move || registration.set_value(None));
    let body = if let Some(pane) = pane_content_capability(content) {
        let spec = capability(UiCapability::Pane(pane));
        if !spec.compiled() {
            unavailable_pane_view(spec.id, "not included in this build")
        } else {
            pane_content_view(id, content)
        }
    } else {
        pane_content_view(id, content)
    };
    view! {
        <div class="pane-leaf" data-pane-id=id.0 data-pane-backend=format!("{backend:?}") node_ref=anchor>
            {body}
        </div>
    }
}

fn pane_layout_view(
    layout: PaneLayout,
    renderer: Renderer,
    workspace: PlaneGlWorkspace,
) -> AnyView {
    match layout {
        PaneLayout::Leaf { id, content } => view! {
            <PaneSurfaceLeaf workspace=workspace id=id content=content backend=pane_backend(content, renderer)/>
        }.into_any(),
        PaneLayout::Split {
            id,
            axis,
            ratio,
            first,
            second,
        } => {
            let first = pane_layout_view(*first, renderer, workspace.clone());
            let second = pane_layout_view(*second, renderer, workspace);
            view! {
                <div class="pane-split" class:vertical=axis==SplitAxis::Vertical style=format!("--split-ratio:{}%",ratio*100.0)>
                    <div class="pane-split-child first">{first}</div>
                    <div class="pane-split-child second">{second}</div>
                    <PaneSplitDivider axis=axis id=id/>
                </div>
            }.into_any()
        }
    }
}

fn pane_content_view(id: crate::workspace_presentation::PaneId, content: PaneContent) -> AnyView {
    match content {
        PaneContent::Slice(plane) => view! { <OrthoPaneLeaf plane=plane pane_id=id/> }.into_any(),
        PaneContent::Volume3D => view! { <VolumePane pane_id=id/> }.into_any(),
        PaneContent::Spectrum => view! { <super::spectrum_panel::SpectrumPanel pane=id.0/> }.into_any(),
        PaneContent::Empty => {
            view! { <section class="pane"><div class="pane-empty">"Empty pane"</div></section> }
                .into_any()
        }
        #[cfg(feature = "ui-pane-gating")]
        PaneContent::GateEditor => view! { <GatePanel/> }.into_any(),
        #[cfg(feature = "ui-pane-profile")]
        PaneContent::LineProfile => view! { <LineProfilePanel/> }.into_any(),
        #[cfg(feature = "ui-pane-tracking")]
        PaneContent::Lineage => view! { <LineagePanel/> }.into_any(),
        #[cfg(feature = "ui-pane-tracking")]
        PaneContent::TimeSeries => view! { <TimeSeriesPanel/> }.into_any(),
        #[cfg(feature = "ui-pane-movies")]
        PaneContent::MovieEditor => view! { <MoviePane/> }.into_any(),
        #[allow(unreachable_patterns)]
        other => {
            let id = pane_content_capability(other)
                .map(|pane| capability(UiCapability::Pane(pane)).id)
                .unwrap_or("pane.unknown");
            unavailable_pane_view(id, "not included in this build")
        }
    }
}

#[component]
pub(in crate::app) fn ViewerShell() -> impl IntoView {
    let session = expect_context::<Session>();
    let plane_workspace = PlaneGlWorkspace::new();
    provide_context(StoredValue::<PlaneGlWorkspace, LocalStorage>::new_local(
        plane_workspace.clone(),
    ));
    let layout_workspace =
        StoredValue::<PlaneGlWorkspace, LocalStorage>::new_local(plane_workspace.clone());
    let is_2d = move || {
        session
            .resources
            .workspace()
            .voxel_shape
            .get()
            .is_some_and(|shape| shape[2] == 1)
    };
    let pane_axis_sliders =
        move || session.resources.presentation().pane_preset().get() == PanePreset::VolumeReview;
    view! {
        <div class="viewer-shell">
            <Ribbon/>
            <div class="viewer-row">
                <div
                    class="viewer-area"
                >
                    <PlaneGlWorkspaceCanvas workspace=plane_workspace/>
                    <div class="pane-layout">{move||{
                        if let Some(saved) = session.resources.presentation().unavailable_pane().get() {
                            let reason = match crate::ui_capabilities::project_persisted(saved.clone()) {
                                crate::ui_capabilities::CapabilityProjection::Unavailable { reason, .. } => format!("{reason:?}"),
                                crate::ui_capabilities::CapabilityProjection::Available(_) => "adapter unavailable".into(),
                            };
                            unavailable_pane_view(&saved.id, &reason)
                        } else {
                            pane_layout_view(
                                session.pane_layout(),
                                session.resources.presentation().renderer().get(),
                                layout_workspace.get_value(),
                            )
                        }
                    }}</div>
                    <super::scene_context_menu::SceneContextMenuView/>
                    <crate::app::features::selection::SelectionHoverTip/>
                    <crate::app::features::selection::SelectionHighlightSync/>
                    <ObjectContextMenuView/>
                    <SamAreaContextMenuView/>
                </div>
                <Show when=move || !pane_axis_sliders()>
                    <YAxisSlider/>
                </Show>
            </div>
            <Show when=move || !pane_axis_sliders() || session.resources.workspace().timepoint_count.get().gt(&1)>
                <AxisSliders/>
            </Show>
            {
                // A cfg attribute directly in `view!` is rendered as text, not applied.
                #[cfg(feature = "ui-pane-profile")]
                let profile = view! {
                    <Show when=move || session.resources.presentation().pane_preset().get() != PanePreset::TwoDProfile>
                        <LineProfilePanel/>
                    </Show>
                }
                .into_any();
                #[cfg(not(feature = "ui-pane-profile"))]
                let profile = ().into_any();
                profile
            }
            <Show when=move||session.resources.measurements().review_undo_toast().get().is_some()>
                {move||session.resources.measurements().review_undo_toast().get().map(|(name,id)|{let restore_name=name.clone();view!{<div class="undo-toast"><span>{format!("Deleted {name} ID {id}")}</span><button on:click=move|_|session.mutate_object_review(restore_name.clone(),vec![id],ReviewOperation::Restore)>"Undo"</button><button aria-label="Dismiss" on:click=move|_|session.resources.measurements().apply(MeasurementCommand::ReviewUndoDismissed)>"×"</button></div>}})}
            </Show>
            <div class="status-bar">
                <span class:busy=move || session.shell.busy_projection().get()>{move || if session.shell.busy_projection().get() { "●" } else { "○" }}</span>
                <span>{move || session.shell.status_projection().get()}</span>
                <Show when=move || session.resources.measurements().feature_loading().get()>
                    <span class="readout busy">"Loading labels and detections…"</span>
                </Show>
                <Show when=move || session.resources.annotations().loading.get()>
                    <span class="readout busy">{move || session.resources.annotations().loading_count.get().map(|count| format!("Drawing {count} annotations…")).unwrap_or_else(|| "Loading annotations…".into())}</span>
                </Show>
                <span class="readout">{move || {
                    let c = session.resources.workspace().crosshair.get();
                    match session.resources.workspace().voxel_shape.get() {
                        Some(s) => format!("crosshair {} {} {} of {}×{}×{}", c[0], c[1], c[2], s[0], s[1], s[2]),
                        None => String::new(),
                    }
                }}</span>
                <Show when=move || !session.resources.features().hovered_labels().get().is_empty()>
                    <span class="readout">{move || {
                        let position = session.resources.features().hovered_label_position().get().map(|(plane, xyz)| {
                            format!("{} ({}, {}, {}) · ", plane.label(), xyz[0], xyz[1], xyz[2])
                        }).unwrap_or_default();
                        format!("{position}{}", session.resources.features().hovered_labels().get().into_iter().map(|(layer, value)| {
                        let region = value.acronym.or(value.name).map(|name| format!(" {name}")).unwrap_or_default();
                        format!("{layer}{region} · ID {}", value.id)
                    }).collect::<Vec<_>>().join(" | "))}}</span>
                </Show>
                <Show when=move || !is_2d()>
                    <span class="readout">{move || format!("3D zoom {:.2}", session.resources.presentation().camera().get().zoom)}</span>
                </Show>
                <Show when=move || session.shell.notice_projection().get().is_some()>
                    <span class="error">{move || session.shell.notice_projection().get().unwrap_or_default()}</span>
                </Show>
                <Show when=move || session.shell.error_projection().get().is_some()>
                    <span class="error">{move || session.shell.error_projection().get().unwrap_or_default()}</span>
                </Show>
            </div>
        </div>
    }
}

#[allow(dead_code)]
#[component]
fn AnalysisDivider() -> impl IntoView {
    let session = expect_context::<Session>();
    let dragging = StoredValue::new(false);
    let update = move |ev: &web_sys::PointerEvent| {
        if !dragging.get_value() {
            return;
        }
        let Some(element) = ev
            .current_target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
        else {
            return;
        };
        let Some(parent) = element.parent_element() else {
            return;
        };
        let rect = parent.get_bounding_client_rect();
        let ratio = if session
            .resources
            .presentation()
            .pane_preset()
            .get_untracked()
            == PanePreset::TwoDProfile
        {
            (ev.client_y() as f64 - rect.top()) / rect.height().max(1.0)
        } else {
            (ev.client_x() as f64 - rect.left()) / rect.width().max(1.0)
        };
        session
            .resources
            .presentation()
            .apply(PresentationCommand::AnalysisSplitResized(
                ratio.clamp(0.2, 0.8),
            ));
    };
    view! {
        <div class="analysis-divider"
            class:horizontal=move||session.resources.presentation().pane_preset().get()==PanePreset::TwoDProfile
            style=move||format!("--divider-position:{}%",session.resources.presentation().analysis_split_ratio().get()*100.0)
            on:pointerdown=move |ev| { dragging.set_value(true); if let Some(target) = ev.current_target().and_then(|target| target.dyn_into::<web_sys::Element>().ok()) { let _ = target.set_pointer_capture(ev.pointer_id()); } }
            on:pointermove=move |ev| update(&ev)
            on:pointerup=move |_| { dragging.set_value(false); if let Ok(Some(storage)) = window().local_storage() { let _ = storage.set_item("rozt.analysisSplitRatio", &session.resources.presentation().analysis_split_ratio().get_untracked().to_string()); } session.relayout(); }
            on:pointercancel=move |_| dragging.set_value(false)></div>
    }
}

#[component]
fn ObjectContextMenuView() -> impl IntoView {
    let session = expect_context::<Session>();
    view! { <Show when=move||session.resources.measurements().object_context_menu().get().is_some()>
        {move||session.resources.measurements().object_context_menu().get().map(|menu|{let toggle_name=menu.object_name.clone();let inspect_name=menu.object_name.clone();let delete_name=menu.object_name.clone();let centroid=menu.centroid;let toggle_label=menu.label_only;let delete_label=menu.label_only;view!{
            <div class="object-context-menu" style:left=format!("{}px",menu.client[0]) style:top=format!("{}px",menu.client[1]) on:pointerleave=move|_|session.resources.measurements().apply(MeasurementCommand::ObjectContextClosed)>
                <div class="context-title">{format!("{} · {} {}",menu.object_name,if menu.has_id {"ID"}else{"Row"},menu.id)}</div>
                {(menu.overlapping.len()>1).then(|| {
                    let hits=menu.overlapping.clone();
                    let next=menu.clone();
                    let options=hits.iter().enumerate().map(|(i,hit)| view! {
                        <option value=i.to_string() selected=menu.row==Some(hit.row)&&menu.object_name==hit.name>
                            {format!("{} · {} {}",hit.name,if hit.id.is_some(){"ID"}else{"Row"},hit.id.unwrap_or(hit.row as u64))}
                        </option>
                    }).collect_view();
                    view! { <select aria-label="Overlapping markers" on:change=move|event| {
                        use leptos::prelude::event_target_value;
                        let Some(hit)=event_target_value(&event).parse::<usize>().ok().and_then(|i|hits.get(i)) else {return};
                        let mut selected=next.clone();
                        selected.object_name=hit.name.clone();
                        selected.row=Some(hit.row);
                        selected.id=hit.id.unwrap_or(hit.row as u64);
                        selected.has_id=hit.id.is_some();
                        selected.toggled=hit.toggled;
                        selected.centroid=hit.centroid;
                        session.resources.measurements().apply(MeasurementCommand::ObjectContextOpened(selected));
                    }>{options}</select> }
                })}
                {(!menu.label_only).then(|| view! { <super::marker_tools::MarkerRecordPreview layer=menu.object_name.clone() id=menu.id row=menu.row/> })}

                <button disabled=!menu.has_id on:click=move|_|{let operation=if menu.toggled{ReviewOperation::Exclude}else{ReviewOperation::Include};if toggle_label {session.mutate_label_review(toggle_name.clone(),vec![menu.id],operation)} else {session.mutate_object_review(toggle_name.clone(),vec![menu.id],operation)};session.resources.measurements().apply(MeasurementCommand::ObjectContextClosed)}>{if menu.toggled{"Exclude"}else{"Include"}}</button>
                <button on:click=move|_|{session.centre_object(centroid);session.resources.measurements().apply(MeasurementCommand::ObjectContextClosed)}>"Centre in views"</button>
                <button disabled=menu.label_only||!menu.has_id on:click=move|_|{session.inspect_object_id(inspect_name.clone(),menu.id);session.resources.measurements().apply(MeasurementCommand::ObjectContextClosed)}>"Inspect measurements"</button>
                {(!menu.label_only&&session.resources.features().tracking().get_untracked().iter().any(|set|set.detections==menu.object_name)).then(||{let include_name=menu.object_name.clone();let exclude_name=menu.object_name.clone();let select_name=menu.object_name.clone();view!{
                    <button on:click=move|_|{session.tracking_actions().select_track_by_detection(select_name.clone(),menu.id);session.resources.measurements().apply(MeasurementCommand::ObjectContextClosed)}>"Select track"</button>
                    <button on:click=move|_|{session.tracking_actions().review_whole_track(include_name.clone(),menu.id,ReviewOperation::Include);session.resources.measurements().apply(MeasurementCommand::ObjectContextClosed)}>"Include whole track"</button>
                    <button on:click=move|_|{session.tracking_actions().review_whole_track(exclude_name.clone(),menu.id,ReviewOperation::Exclude);session.resources.measurements().apply(MeasurementCommand::ObjectContextClosed)}>"Exclude whole track"</button>
                }})}
                {menu.proof.clone().map(|proof|{
                    let selected=session.proofread.selected_id();
                    let readonly=session.readonly();
                    let can_split=session.resources.features().label_layers().get_untracked().iter().find(|l|l.summary.name==proof.layer).is_some_and(|l|l.summary.has_region_graph||l.segment_map.as_ref().is_some_and(|m|m.region_graph));
                    let (p1,p2,p3,p4,p5)=(proof.clone(),proof.clone(),proof.clone(),proof.clone(),proof.clone());
                    view!{
                    <div class="context-title">{format!("Edit label · segment {}",proof.segment)}</div>
                    <button on:click=move|_|{session.resources.measurements().apply(MeasurementCommand::Proofread(ProofreadTransition::LayerSelected { layer: LayerId::new(p1.layer.clone()) }));session.select_proof_segment(p1.layer.clone(),p1.segment);session.resources.measurements().apply(MeasurementCommand::ObjectContextClosed)}>"Select segment"</button>
                    <button on:click=move|_|{session.resources.measurements().apply(MeasurementCommand::Proofread(ProofreadTransition::LayerSelected { layer: LayerId::new(p2.layer.clone()) }));session.isolate_proof_segment(p2.layer.clone(),p2.segment);session.resources.measurements().apply(MeasurementCommand::ObjectContextClosed)}>"Isolate segment"</button>
                    <button disabled=readonly||selected.is_none_or(|s|s==proof.segment) title=selected.map_or("Select a segment first".to_owned(),|s|format!("Merge segment {} into selected segment {s}",proof.segment))
                        on:click=move|_|{session.merge_with_selected(p3.layer.clone(),p3.segment);session.resources.measurements().apply(MeasurementCommand::ObjectContextClosed)}>"Merge with selected segment"</button>
                    <button disabled=readonly||!can_split title="Start splitting this segment with this point as a part A seed"
                        on:click=move|_|{session.start_split_at(p4.layer.clone(),p4.segment,p4.xyz);session.resources.measurements().apply(MeasurementCommand::ObjectContextClosed)}>"Split segment here…"</button>
                    <button disabled=readonly title="Move the fragment under the pointer into a new segment"
                        on:click=move|_|{session.proof_detach(p5.layer.clone(),p5.xyz);session.resources.measurements().apply(MeasurementCommand::ObjectContextClosed)}>"Detach this fragment"</button>
                }})}
                <button class="danger" disabled=!menu.has_id on:click=move|_|{if delete_label {session.mutate_label_review(delete_name.clone(),vec![menu.id],ReviewOperation::Delete)} else {session.mutate_object_review(delete_name.clone(),vec![menu.id],ReviewOperation::Delete)};session.resources.measurements().apply(MeasurementCommand::ObjectContextClosed)}>"Delete object"</button>
            </div>
        }})}
    </Show> }
}

#[component]
fn SamAreaContextMenuView() -> impl IntoView {
    let session = expect_context::<Session>();
    view! { <Show when=move || session.resources.segmentation().area_context_menu().get().is_some()>
        {move || session.resources.segmentation().area_context_menu().get().map(|menu| {
            let activate_id = menu.id.clone();
            let delete_id = menu.id.clone();
            let point_index = menu.point_index;
            let active = session
                .resources.segmentation().work_area()
                .get_untracked()
                .is_some_and(|area| area.id == menu.id);
            view! {
                <div class="object-context-menu" style:left=format!("{}px", menu.client[0])
                    style:top=format!("{}px", menu.client[1])
                    on:pointerleave=move |_| session.resources.segmentation().apply(SegmentationCommand::AreaContextMenuChanged(None))>
                    <div class="context-title">{format!("SAM area · {}", menu.name)}</div>
                    <Show when=move || point_index.is_some()>
                        <button class="danger" on:click=move |_| {
                            if let Some(index) = point_index {
                                session.sam_actions().delete_sam_point(index);
                            }
                            session.resources.segmentation().apply(SegmentationCommand::AreaContextMenuChanged(None));
                        }>"Delete point"</button>
                    </Show>
                    <button disabled=active on:click=move |_| {
                        session.sam_actions().select_sam_work_area(Some(activate_id.clone()));
                        session.resources.segmentation().apply(SegmentationCommand::AreaContextMenuChanged(None));
                    }>{if active { "Active work area" } else { "Make active" }}</button>
                    <button class="danger" on:click=move |_| {
                        session.resources.segmentation().apply(SegmentationCommand::AreaContextMenuChanged(None));
                        session.sam_actions().delete_sam_work_area_by_id(delete_id.clone());
                    }>"Delete area"</button>
                </div>
            }
        })}
    </Show> }
}

fn profile_polyline(
    samples: &[ProfileSample],
    values: &[f32],
    width: f32,
    height: f32,
    pad: f32,
    y_min: f32,
    y_max: f32,
) -> String {
    let x_max = samples
        .last()
        .map(|sample| sample.distance.max(1.0))
        .unwrap_or(1.0);
    samples
        .iter()
        .zip(values)
        .filter(|(_, value)| value.is_finite())
        .map(|(sample, value)| {
            let x = pad + sample.distance / x_max * (width - 2.0 * pad);
            let y = height - pad - (*value - y_min) / (y_max - y_min) * (height - 2.0 * pad);
            format!("{x:.2},{y:.2}")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(in crate::app) fn measurement_color(value: f64) -> [u8; 3] {
    measurement_lut_color(MeasurementLut::Viridis, value)
}

fn measurement_lut_stops(lut: MeasurementLut) -> &'static [[u8; 3]] {
    match lut {
        MeasurementLut::Viridis => &[
            [68, 1, 84],
            [59, 82, 139],
            [33, 145, 140],
            [94, 201, 98],
            [253, 231, 37],
        ],
        MeasurementLut::Cividis => &[
            [0, 34, 78],
            [78, 87, 108],
            [126, 124, 117],
            [180, 165, 100],
            [255, 233, 69],
        ],
        MeasurementLut::Magma => &[
            [0, 0, 4],
            [81, 18, 124],
            [183, 55, 121],
            [252, 137, 97],
            [252, 253, 191],
        ],
        MeasurementLut::BlueOrange => &[
            [0, 114, 178],
            [86, 180, 233],
            [238, 238, 238],
            [230, 159, 0],
            [213, 94, 0],
        ],
        MeasurementLut::Grayscale => &[[0, 0, 0], [255, 255, 255]],
    }
}

pub(in crate::app) fn measurement_lut_color(lut: MeasurementLut, value: f64) -> [u8; 3] {
    let stops = measurement_lut_stops(lut);
    let scaled = value.clamp(0.0, 1.0) * (stops.len() - 1) as f64;
    let index = (scaled.floor() as usize).min(stops.len() - 2);
    let fraction = scaled - index as f64;
    std::array::from_fn(|axis| {
        (f64::from(stops[index][axis]) * (1.0 - fraction)
            + f64::from(stops[index + 1][axis]) * fraction)
            .round() as u8
    })
}

pub(in crate::app) fn measurement_lut_gradient(lut: MeasurementLut) -> String {
    let stops = measurement_lut_stops(lut);
    let colors = stops
        .iter()
        .enumerate()
        .map(|(index, [r, g, b])| {
            let position = index as f64 * 100.0 / (stops.len() - 1) as f64;
            format!("rgb({r},{g},{b}) {position:.1}%")
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("linear-gradient(90deg,{colors})")
}

pub(in crate::app) fn format_gate_axis_value(value: f64, span: f64) -> String {
    let magnitude = value.abs().max(span.abs());
    if magnitude != 0.0 && !(1.0e-3..1.0e5).contains(&magnitude) {
        format!("{value:.2e}")
    } else if span.abs() < 0.01 {
        format!("{value:.4}")
    } else if span.abs() < 10.0 {
        format!("{value:.2}")
    } else {
        format!("{value:.0}")
    }
}

pub(in crate::app) fn profile_length_label(response: &LineProfileResponse) -> String {
    let pixels = format!("{:.1} px", response.pixel_length);
    let Some(length) = response.physical_length else {
        return pixels;
    };
    let unit = match response.physical_unit.as_deref().unwrap_or("") {
        "micrometer" | "micrometre" | "um" | "µm" => "µm",
        other => other,
    };
    if unit.is_empty() {
        pixels
    } else {
        format!("{pixels} · {length:.2} {unit}")
    }
}

#[component]
fn LineProfilePanel() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <Show when=move || session.resources.measurements().line_profile().get().is_some()>
            {move || {
                let Some(profile) = session.resources.measurements().line_profile().get() else {
                    return view! { <span></span> }.into_any();
                };
                let channel_views = session.resources.workspace().layers.get().first().map(|layer| layer.channels.clone())
                    .unwrap_or_default();
                let legend = channel_views.iter().filter(|channel| channel.enabled).map(|channel| {
                    let color = color_hex(channel.color_srgb);
                    let name = channel.label.clone().filter(|label| !label.trim().is_empty())
                        .unwrap_or_else(|| format!("Channel {}", channel.source_index + 1));
                    view! {
                        <span class="profile-channel">
                            <span class="profile-swatch" style:background=color></span>
                            {name}
                        </span>
                    }
                }).collect_view();
                let body = if profile.loading {
                    view! { <div class="profile-empty">"Sampling…"</div> }.into_any()
                } else if let Some(error) = profile.error {
                    view! { <div class="profile-error">{error}</div> }.into_any()
                } else if let Some(mut response) = profile.response {
                    let normalized = session.resources.measurements().profile_normalize().get();
                    if normalized {
                        normalize_profile_channels(&mut response.channels);
                    }
                    let mut y_min = f32::INFINITY;
                    let mut y_max = f32::NEG_INFINITY;
                    for channel in &response.channels {
                        for value in &channel.values {
                            if value.is_finite() {
                                y_min = y_min.min(*value);
                                y_max = y_max.max(*value);
                            }
                        }
                    }
                    if !y_min.is_finite() || !y_max.is_finite() {
                        view! { <div class="profile-empty">"No finite values on this line."</div> }.into_any()
                    } else {
                        if (y_max - y_min).abs() < f32::EPSILON {
                            y_max = y_min + 1.0;
                        }
                        let width = 640.0_f32;
                        let height = 140.0_f32;
                        let pad = 10.0_f32;
                        let length_label = profile_length_label(&response);
                        let lines = response.channels.iter().filter_map(|channel| {
                            let view = channel_views.iter().find(|view| view.source_index == channel.index)?;
                            let points = profile_polyline(
                                &response.samples, &channel.values, width, height, pad, y_min, y_max,
                            );
                            (!points.is_empty()).then(|| view! {
                                <polyline class="profile-line" points=points stroke=color_hex(view.color_srgb)/>
                            })
                        }).collect_view();
                        view! {
                            <div class="profile-plot">
                                <svg viewBox=format!("0 0 {width} {height}") preserveAspectRatio="none">
                                    <line class="profile-axis" x1=pad y1=height-pad x2=width-pad y2=height-pad/>
                                    <line class="profile-axis" x1=pad y1=pad x2=pad y2=height-pad/>
                                    {lines}
                                </svg>
                                <div class="profile-range">
                                    <span>{format!("{y_min:.3}")}</span>
                                    <span>{format!("{length_label} · level {}", response.level)}</span>
                                    <span>{format!("{y_max:.3}")}</span>
                                </div>
                            </div>
                        }.into_any()
                    }
                } else {
                    view! { <div class="profile-empty">"Draw a line in XY."</div> }.into_any()
                };
                view! {
                    <section class="profile-panel">
                        <header class="profile-header">
                            <div>
                                <h3>"Line profile"</h3>
                                <div class="profile-channels">{legend}</div>
                            </div>
                            <div class="profile-actions">
                                <button class="profile-normalize" class:active=move || session.resources.measurements().profile_normalize().get()
                                    aria-pressed=move || session.resources.measurements().profile_normalize().get().to_string()
                                    title="Scale each channel by its own largest profile intensity"
                                    on:click=move |_| session.resources.measurements().apply(MeasurementCommand::Profile(ProfileTransition::NormalizeToggled))>
                                    "Normalize"
                                </button>
                                <button class="profile-close" title="Close profile" on:click=move |_| session.close_line_profile()>"×"</button>
                            </div>
                        </header>
                        {body}
                    </section>
                }.into_any()
            }}
        </Show>
    }
}
