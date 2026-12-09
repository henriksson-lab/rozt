//! Orthogonal pane views and input plumbing.
use super::pane_slot_controls::PaneSlotControls;
use crate::app::application::session::Session;
use crate::app::core::annotation_geometry::{annotation_geometry, annotation_svg_path};
use crate::app::features::annotations::instance_annotations;
use crate::app::features::annotations::instance_annotations::PeerAnnotations;
#[cfg(feature = "ui-ribbon-vessel")]
use crate::app::features::annotations::vessel_tracing;
use crate::app::features::labels::proofread;
use crate::app::features::measurements::gating_view::axis_slider;
use crate::app::features::measurements::object_ui_state::object_supports_cut;
use crate::app::features::measurements::object_ui_state::{MarkerHit, ObjectContextMenu};
use crate::app::services::annotation_store::AnnotationCommand;
use crate::app::services::browser_clipboard::{
    write_browser_clipboard, write_legacy_browser_clipboard,
};
use crate::app::services::plane_viewport::PlaneViewport;
use crate::app::services::segmentation_store::SamAreaContextMenu;
use crate::app::view::input_policy::implicitly_inspects_lineage;
use crate::app::view::ortho_gesture::{ClickPanGesture, OrthoGestureController};
use crate::app::features::plane_gizmo::GizmoPart;
use crate::app::view::ortho_projection::OrthoPaneProjection;
use crate::app::view::overlay_components::{
    apply_sam_preview_corrections, draw_sam_mask_preview, sam_mask_value_at,
};
use crate::app::view::plane_gl_renderer::PlaneGlWorkspace;
use crate::app::view::plane_overlay_scene::build_plane_overlay_scene;
use crate::app::view::raw_plane_annotations::{
    annotation_z_fade, closest_annotation_edge, is_rectangle_annotation, move_annotation_drag,
    selected_handle,
};
use crate::app::view::raw_plane_components::{
    renderer_diagnostics_json, AnnotationDrag, AnnotationHandle,
};
use crate::app::view::slice_pane::{
    wheel_zoom, SlicePaneCapabilities, SlicePaneChrome, SlicePaneImageSource, SlicePaneSurface,
};
use crate::app::view::workspace_components::profile_length_label;
use crate::dataset_workspace::DatasetCommand;
use crate::tracking_state::TrackOverlay;
use crate::ui_capabilities::{compiled, OverlayCapability, UiCapability};
use crate::ui_capabilities::{PaneCapability as PanePreset, ToolCapability as AnnotationTool};
use crate::workspace_presentation::PaneId;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::OrthogonalPlane as Plane;
use newvolim_protocol::{
    AnnotationLayerKind, SamBoxPrompt, SamMaskMode, SamMaskShape, SamMaskStroke, SamPointPrompt,
};
use newvolim_scene::authoring;
use newvolim_scene::authoring::{Annotation, Geometry, Plane as AnnotationPlane};
use std::collections::HashSet;
use wasm_bindgen::prelude::*;


#[derive(Clone, Copy, PartialEq)]
struct OverlayContentKey {
    axes: (usize, usize, usize),
    cut: u32,
    scale: u64,
    pixel_radius: u64,
}

#[cfg(feature = "ui-ribbon-vessel")]
fn vessel_trace_preview(plane: Plane, scale: f64) -> AnyView {
    view! { <vessel_tracing::TracePreview plane=plane scale=scale/> }.into_any()
}

#[cfg(not(feature = "ui-ribbon-vessel"))]
fn vessel_trace_preview(_: Plane, _: f64) -> AnyView {
    ().into_any()
}

/// Smallest 2D zoom (relative to fitting the reference volume in the pane). Placed layers can lie
/// far outside the reference volume (a whole organ of discs, volumes side by side), so the floor
/// must let the whole scene fit; 0.25 did not.
const MIN_PLANE_ZOOM: f64 = 0.02;

#[component]
fn OrthoPane(plane: Plane, pane_id: PaneId) -> impl IntoView {
    let session = expect_context::<Session>();
    let annotations_enabled = compiled(UiCapability::Overlay(OverlayCapability::Annotations));
    let landmarks_enabled = compiled(UiCapability::Overlay(OverlayCapability::Landmarks));
    let sam_enabled = compiled(UiCapability::Overlay(OverlayCapability::SamObjects));
    let labels_enabled = compiled(UiCapability::Overlay(OverlayCapability::Labels));
    let measurements_enabled = compiled(UiCapability::Overlay(OverlayCapability::Measurements));
    let tracking_enabled = compiled(UiCapability::Overlay(OverlayCapability::Tracking));
    let profile_enabled = compiled(UiCapability::Pane(
        crate::ui_capabilities::PaneCapability::TwoDProfile,
    ));
    let pane_index = plane.index();
    // Several slots may show the same plane, so each pane owns its element reference.
    let node_ref = NodeRef::<leptos::html::Div>::new();
    let cut_axis_of_pane = plane.axes().2;
    // This pane's plane index: the shared crosshair shifted by the slot's center-lock offset, or
    // the slot's own cut when unlocked. Clamped to the reference image.
    let effective_cut = move |crosshair_cut: u32, slot: newvolim_protocol::PaneSlotConfig| -> u32 {
        let last = session
            .resources
            .workspace()
            .voxel_shape
            .get_untracked()
            .map(|shape| shape[cut_axis_of_pane].saturating_sub(1))
            .unwrap_or(u32::MAX);
        if slot.lock_center {
            (i64::from(crosshair_cut) + i64::from(slot.cut_offset)).clamp(0, i64::from(last)) as u32
        } else {
            slot.cut.unwrap_or(crosshair_cut).min(last)
        }
    };
    let pane_cut_now = move || {
        effective_cut(
            session.resources.workspace().crosshair.get_untracked()[cut_axis_of_pane],
            session.resources.presentation().pane_slot_untracked(pane_id.0),
        )
    };
    let plane_workspace =
        expect_context::<StoredValue<PlaneGlWorkspace, LocalStorage>>().get_value();
    let knot_workspace = plane_workspace.clone();
    let link_workspace = plane_workspace.clone();
    let sam_preview_canvas = NodeRef::<leptos::html::Canvas>::new();
    let hidden = move || {
        !session
            .resources
            .presentation()
            .view_mode()
            .get()
            .shows_plane(plane)
    };
    let render_cut = RwSignal::new(pane_cut_now());
    // The pane size and independent pixels-per-voxel scales at zoom 1. Using the NGFF spacing
    // here keeps anisotropic side views physically registered instead of treating Z as square.
    // The pane's client rect, measured once per layout change instead of by every projection
    // consumer on every camera change: after the overlays mutate the DOM each read forced a
    // synchronous layout (about a fifth of the main-thread time of a pan).
    let resized = RwSignal::new(0_u32);
    let pane_rect = Memo::new(move |_| {
        let _ = session.shell.layout_revision().get();
        let _ = resized.get();
        let pane = node_ref.get()?;
        let rect = pane.get_bounding_client_rect();
        Some([rect.left(), rect.top(), rect.width(), rect.height()])
    });
    {
        use wasm_bindgen::{closure::Closure, JsCast};
        let bump = move || resized.try_update(|value| *value = value.wrapping_add(1));
        let on_resize = Closure::<dyn FnMut(js_sys::Array, web_sys::ResizeObserver)>::new(
            move |_: js_sys::Array, _: web_sys::ResizeObserver| {
                bump();
            },
        );
        let on_window = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
            bump();
        });
        let observer = web_sys::ResizeObserver::new(on_resize.as_ref().unchecked_ref()).ok();
        if let Some(window) = web_sys::window() {
            let _ = window.add_event_listener_with_callback("resize", on_window.as_ref().unchecked_ref());
        }
        let resources = StoredValue::<_, LocalStorage>::new_local((observer, on_resize, on_window));
        Effect::new(move |_| {
            let Some(pane) = node_ref.get() else {
                return;
            };
            resources.with_value(|(observer, _, _)| {
                if let Some(observer) = observer {
                    observer.disconnect();
                    observer.observe(&pane);
                }
            });
        });
        on_cleanup(move || {
            resources.with_value(|(observer, _, on_window)| {
                if let Some(observer) = observer {
                    observer.disconnect();
                }
                if let Some(window) = web_sys::window() {
                    let _ = window
                        .remove_event_listener_with_callback("resize", on_window.as_ref().unchecked_ref());
                }
            });
        });
    }
    let projection = move || -> Option<OrthoPaneProjection> {
        let [left, top, width, height] = pane_rect.get()?;
        let shape = session.resources.workspace().voxel_shape.get()?;
        let spacing = session.resources.workspace().voxel_spacing.get();
        let viewport = PlaneViewport::new(
            plane,
            render_cut.get(),
            [width, height],
            shape,
            spacing,
            session.resources.workspace().pane_camera(plane),
            *session.resources.workspace().zoom_2d.get().get(plane),
        )?;
        Some(OrthoPaneProjection::new(viewport, [left, top]))
    };
    let viewport = move || projection().map(|projection| projection.viewport);
    // Overlay content inputs (scale, cut) and its on-screen frame, split so a pan, which moves only
    // the frame, does not rebuild the annotation overlay.
    let overlay_content = Memo::new(move |_| {
        projection().map(|projection| {
            let inputs = projection.overlay_inputs();
            OverlayContentKey {
                axes: inputs.axes,
                cut: inputs.cut,
                scale: inputs.scale.to_bits(),
                pixel_radius: inputs.pixel_radius.to_bits(),
            }
        })
    });
    // The crosshair moves on every pan; the overlay only needs this pane's cut component.
    let crosshair_cut = Memo::new(move |_| {
        effective_cut(
            session.resources.workspace().crosshair.get()[plane.axes().2],
            session.resources.presentation().pane_slot(pane_id.0),
        )
    });
    let overlay_bounds =
        Memo::new(move |_| projection().map(|projection| projection.overlay_inputs().content_bounds));
    let placement = move || -> Option<(f64, f64, f64, f64)> {
        projection()
            .map(|projection| projection.overlay_inputs().content_bounds)
            .map(|v| (v[0], v[1], v[2], v[3]))
    };
    let scale_bar = move || {
        let units = session.resources.workspace().spatial_units.get();
        viewport()?.scale_bar(&units)
    };
    // Crosshair is the sole cut authority. Acquisition throttling belongs to the raw-plane
    // controller's explicit interaction lifecycle; sampling it again here created a second state
    // machine that could commit an intermediate linked-plane cut after a returning pan.
    let overlay_workspace = plane_workspace.clone();
    Effect::new(move |_| {
        let wanted = crosshair_cut.get();
        if session.resources.workspace().plane_interaction_active.get() {
            // Linked panes retain their admitted semantic slice while a pointer gesture is in
            // flight. Their crosshair still moves immediately; the final cut is committed when
            // interaction becomes false, avoiding a full stale-cut redraw on every input sample.
            return;
        }
        if wanted != render_cut.get_untracked() {
            render_cut.set(wanted);
        }
    });
    let plane_position = move || {
        let axis = plane.axes().2;
        let index = render_cut.get();
        // Slice indices denote calibrated sample centres, not voxel faces.
        // Include the reference origin; a comparison grid need not start at zero.
        let mut voxel = session.resources.workspace().crosshair.get().map(f64::from);
        voxel[axis] = f64::from(index);
        let physical = session
            .resources
            .workspace()
            .layers
            .get()
            .iter()
            .find(|layer| layer.instance_id == "primary")
            .map(|layer| layer.transform.voxel_to_world(voxel)[axis])
            .unwrap_or(f64::from(index) * session.resources.workspace().voxel_spacing.get()[axis]);
        let units = session.resources.workspace().spatial_units.get();
        let unit = match units[axis].as_deref().unwrap_or("") {
            "micrometer" | "micrometre" | "um" | "µm" => "µm",
            other => other,
        };
        let axis_name = ["X", "Y", "Z"][axis];
        if unit.is_empty() {
            format!("{axis_name} {index}")
        } else {
            format!("{axis_name} {index} · {physical:.3} {unit}")
        }
    };
    // A completed viewport remains a correctly registered fallback while focus and zoom move.
    // Reproject it immediately; source-aligned tiles below progressively replace it.
    Effect::new(move |_| {
        let _ = session
            .resources
            .measurements()
            .object_presentation_revision()
            .get();
        if (!measurements_enabled && !tracking_enabled)
            || hidden()
            || (measurements_enabled
                && !tracking_enabled
                && session
                    .resources
                    .measurements()
                    .object_layers()
                    .get_untracked()
                    .iter()
                    .all(|v| !v.visible))
        {
            return;
        }
        let Some(projection) = projection() else {
            return;
        };
        let layers = session
            .resources
            .measurements()
            .object_layers()
            .get_untracked();
        // The slab is a distance along the cut axis. XY needs Z positions to use it; the side
        // panes cut X or Y, which every table has.
        let slab = layers
            .iter()
            .filter(|v| v.visible && object_supports_cut(v.summary.has_z, plane))
            .map(|v| v.slab)
            .fold(0.0, f64::max);
        session.load_plane_objects(plane, projection.object_query_bounds(slab));
    });
    Effect::new(move |_| {
        // Object and track primitives are retained in plane-voxel coordinates. Camera and layout
        // changes are presentation-only and deliberately absent from this effect; the shared
        // compositor applies its current camera while drawing the retained buffers.
        let _ = session
            .resources
            .measurements()
            .object_presentation_revision()
            .get();
        if (!measurements_enabled && !tracking_enabled) || hidden() {
            overlay_workspace.set_overlay(pane_id, None);
            return;
        }
        let gate = measurements_enabled
            .then(|| session.resources.measurements().gate_editor().get())
            .flatten();
        let trails = if tracking_enabled {
            session
                .resources
                .features()
                .trails()
                .with(|trails| trails.get(plane).clone())
        } else {
            Default::default()
        };
        let has_visible_objects = measurements_enabled
            && session
                .resources
                .measurements()
                .object_layers()
                .with(|layers| layers.iter().any(|layer| layer.visible));
        if !has_visible_objects && trails.segments.is_empty() && trails.events.is_empty() {
            overlay_workspace.set_overlay(pane_id, None);
            session.resources.measurements().apply(
                crate::app::services::measurement_store::MeasurementCommand::ObjectDrawCountsObserved {
                    plane: pane_index,
                    counts: Default::default(),
                },
            );
            return;
        }
        let selection = tracking_enabled
            .then(|| session.resources.features().selected_track().get())
            .flatten();
        let highlight_ids: HashSet<u64> = selection
            .as_ref()
            .and_then(|selection| selection.detail.as_ref())
            .map(|detail| detail.detections.iter().filter_map(|d| d.id).collect())
            .unwrap_or_default();
        let (back, forward) = session.resources.features().trail_settings().get().window();
        let window = back.max(forward);
        let overlay = TrackOverlay {
            trails: &trails,
            now: session.resources.workspace().timepoint.get(),
            window,
            highlight: selection
                .as_ref()
                .map(|selection| (selection.objects.as_str(), &highlight_ids)),
        };
        let scene = if measurements_enabled {
            session
                .resources
                .measurements()
                .object_layers()
                .with(|layers| {
                    build_plane_overlay_scene(
                        layers,
                        plane,
                        render_cut.get(),
                        gate.as_ref(),
                        &overlay,
                    )
                })
        } else {
            build_plane_overlay_scene(&[], plane, render_cut.get(), None, &overlay)
        };
        let counts = scene.layer_counts();
        overlay_workspace.set_overlay(pane_id, Some(scene));
        session.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::ObjectDrawCountsObserved {
                plane: pane_index,
                counts,
            },
        );
    });
    let cleanup_workspace =
        StoredValue::<PlaneGlWorkspace, LocalStorage>::new_local(plane_workspace.clone());
    on_cleanup(move || {
        cleanup_workspace.with_value(|workspace| workspace.set_overlay(pane_id, None))
    });
    Effect::new(move |_| {
        let Some(canvas) = sam_preview_canvas.get() else {
            return;
        };
        if !sam_enabled {
            canvas.set_width(1);
            canvas.set_height(1);
            return;
        }
        let mask = session
            .resources
            .segmentation()
            .work_area()
            .get()
            .is_some_and(|area| area.plane == plane)
            .then(|| {
                let selected = session.resources.segmentation().candidate().get();
                session
                    .resources
                    .segmentation()
                    .preview()
                    .get()
                    .and_then(|preview| {
                        preview
                            .candidates
                            .into_iter()
                            .find(|candidate| candidate.candidate == selected)
                            .and_then(|candidate| candidate.mask)
                    })
            })
            .flatten();
        if let Some(mask) = mask {
            let mut corrections = session.resources.segmentation().corrections().get();
            let tool = session.resources.annotations().tool.get();
            let draft = session.resources.annotations().draft.get();
            if matches!(
                tool,
                AnnotationTool::SamCorrectionAdd
                    | AnnotationTool::SamCorrectionRemove
                    | AnnotationTool::SamCorrectionPick
            ) && !draft.is_empty()
            {
                let pixel_radius = viewport()
                    .map(|viewport| viewport.isotropic_pixel_radius(1.0))
                    .unwrap_or(1.0);
                let mode = match tool {
                    AnnotationTool::SamCorrectionAdd => SamMaskMode::Add,
                    AnnotationTool::SamCorrectionRemove => SamMaskMode::Subtract,
                    AnnotationTool::SamCorrectionPick => {
                        if sam_mask_value_at(&mask, &corrections, draft[0]).unwrap_or(false) {
                            SamMaskMode::Add
                        } else {
                            SamMaskMode::Subtract
                        }
                    }
                    _ => unreachable!(),
                };
                corrections.push(SamMaskStroke {
                    mode,
                    shape: SamMaskShape::Brush,
                    radius_level_zero: session.resources.segmentation().brush_diameter().get()
                        * 0.5
                        * pixel_radius,
                    points: draft,
                });
            }
            let corrected = apply_sam_preview_corrections(&mask, &corrections).unwrap_or(mask);
            draw_sam_mask_preview(&canvas, &corrected);
        } else {
            canvas.set_width(1);
            canvas.set_height(1);
        }
    });
    // One typed transition owner prevents pointer-cancel, pointer-up and click-to-pan state from
    // diverging. Browser events decide intent; the controller owns gesture lifetime.
    let gestures = OrthoGestureController::new();
    let sam_brush_cursor = gestures.sam_brush_cursor();
    let proof_paint_cursor = gestures.proof_paint_cursor();
    let world_at = move |ev: &web_sys::PointerEvent| -> Option<([f64; 2], PlaneViewport)> {
        let projection = projection()?;
        Some((
            projection.client_to_voxel([ev.client_x() as f64, ev.client_y() as f64]),
            projection.viewport,
        ))
    };
    let pane_voxel = move |at: [f64; 2]| {
        let (h_axis, v_axis, cut_axis) = plane.axes();
        let mut voxel = [0.0; 3];
        voxel[h_axis] = at[0];
        voxel[v_axis] = at[1];
        voxel[cut_axis] = f64::from(render_cut.get_untracked()) + 0.5;
        voxel
    };
    let pose_tool = use_context::<crate::app::features::layer_pose::PoseTool>();
    let selection = use_context::<crate::app::features::selection::Selection>();
    // A press of the Pan tool that may turn out to be a click (select what is under it):
    // (pointer id, client position, pane position, Shift or Ctrl/Cmd held).
    let select_press = StoredValue::new(None::<(i32, [i32; 2], [f64; 2], bool)>);
    // Gizmo part of the armed layer's pose gizmo under a pane point (screen-pixel hit test).
    let pose_gizmo_part = move |tool: crate::app::features::layer_pose::PoseTool,
                                at: [f64; 2],
                                viewport: PlaneViewport|
          -> Option<GizmoPart> {
        if !tool.is_armed() {
            return None;
        }
        let (anchor, full) = untrack(|| {
            crate::app::features::layer_pose::gizmo_anchor(
                session,
                tool,
                plane,
                render_cut.get_untracked(),
                session.resources.presentation().active_pane().get_untracked() == pane_id.0,
            )
        })?;
        if !full {
            return None;
        }
        crate::app::features::plane_gizmo::hit(
            viewport.voxel_to_screen(at),
            viewport.voxel_to_screen(anchor),
            1.0,
        )
    };
    let on_down = move |ev: web_sys::PointerEvent| {
        if ev.button() != 0 {
            return;
        }
        select_press.set_value(None);
        ev.prevent_default();
        // preventDefault keeps focus where it was; a form field left focused (a ribbon select or
        // number box) would then swallow the pane's keyboard shortcuts.
        if let Some(active) = web_sys::window()
            .and_then(|window| window.document())
            .and_then(|document| document.active_element())
        {
            if matches!(active.tag_name().as_str(), "INPUT" | "SELECT" | "TEXTAREA") {
                if let Ok(element) = active.dyn_into::<web_sys::HtmlElement>() {
                    let _ = element.blur();
                }
            }
        }
        if let Some(tool) = pose_tool {
            // A press always starts a new gesture: a drag whose release was missed ends here.
            tool.end_any(session);
        }
        if let (Some(tool), Some((at, input_viewport))) = (pose_tool, world_at(&ev)) {
            if let Some(part) = pose_gizmo_part(tool, at, input_viewport) {
                let mode = match part {
                    GizmoPart::Centre => crate::app::features::layer_pose::PoseDragMode::Translate,
                    GizmoPart::Ring => crate::app::features::layer_pose::PoseDragMode::Rotate,
                    GizmoPart::Pivot => crate::app::features::layer_pose::PoseDragMode::Pivot,
                };
                if crate::app::features::layer_pose::begin_drag(
                    session,
                    tool,
                    pane_id.0,
                    plane,
                    render_cut.get_untracked(),
                    pane_voxel(at),
                    ev.pointer_id(),
                    mode,
                ) {
                    session.resources.presentation().apply(
                        crate::app::services::presentation_store::PresentationCommand::ActivePaneChanged(pane_id.0),
                    );
                    if let Some(target) = ev
                        .current_target()
                        .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
                    {
                        let _ = target.set_pointer_capture(ev.pointer_id());
                    }
                    return;
                }
            }
        }
        if let Some((at, input_viewport)) = world_at(&ev) {
            if crate::app::features::deformation::begin_drag(
                session,
                plane,
                Some(input_viewport),
                at,
                ev.pointer_id(),
                crate::app::features::deformation::KnotModifiers {
                    add: ev.shift_key(),
                },
            ) {
                if let Some(target) = ev
                    .current_target()
                    .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
                {
                    let _ = target.set_pointer_capture(ev.pointer_id());
                }
                return;
            }
        }
        let tool = session.resources.annotations().tool.get_untracked();
        if tool.is_sam() && !session.selected_sam_model_supports(plane) {
            session.fail(format!(
                "The selected segmentation model does not support {} prompts",
                plane.label()
            ));
            return;
        }
        gestures.begin_pointer(ev.pointer_id());
        session
            .resources
            .workspace()
            .commands()
            .dispatch(DatasetCommand::PlaneInteractionChanged(true));
        if let Some(input_viewport) = viewport() {
            gestures.set_pan_reference([ev.client_x(), ev.client_y()], input_viewport);
        }
        if implicitly_inspects_lineage(
            session
                .resources
                .presentation()
                .pane_preset()
                .get_untracked(),
            plane,
            tool,
            session
                .resources
                .annotations()
                .temporary_pan
                .get_untracked(),
        ) {
            let Some((at, _)) = world_at(&ev) else {
                return;
            };
            if let Some(target) = ev
                .current_target()
                .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            {
                let _ = target.set_pointer_capture(ev.pointer_id());
            }
            gestures.set_panning(false);
            gestures.begin_click(ClickPanGesture {
                tool: AnnotationTool::Select,
                at,
                client: [ev.client_x(), ev.client_y()],
                additive: ev.shift_key(),
                annotation: None,
                annotation_layer: None,
            });
            return;
        }
        let temporary_pan = session
            .resources
            .annotations()
            .temporary_pan
            .get_untracked();
        let panning = tool == AnnotationTool::Pan || temporary_pan;
        select_press.set_value(
            (tool == AnnotationTool::Pan && !temporary_pan)
                .then(|| world_at(&ev))
                .flatten()
                .map(|(at, _)| {
                    (
                        ev.pointer_id(),
                        [ev.client_x(), ev.client_y()],
                        at,
                        ev.shift_key() || ev.ctrl_key() || ev.meta_key(),
                    )
                }),
        );
        if let Some(selection) = selection {
            selection.hover_clear();
        }
        gestures.set_panning(panning);
        if !panning {
            session.resources.annotations().select_draft_plane(plane);
            let Some((at, input_viewport)) = world_at(&ev) else {
                if tool.is_sam() {
                    session
                        .fail("Cannot place a SAM prompt because this pane has no image geometry");
                }
                return;
            };
            if matches!(
                tool,
                AnnotationTool::SamPositive
                    | AnnotationTool::SamNegative
                    | AnnotationTool::SamBox
                    | AnnotationTool::SamPolygon
            ) || tool.is_sam_brush()
            {
                let Some(area) = session.resources.segmentation().work_area().get_untracked()
                else {
                    session.fail("Draw or select a SAM work area first");
                    return;
                };
                if area.plane != plane {
                    session.fail(format!(
                        "The active work area is on {}; select or draw one on {}",
                        area.plane.label(),
                        plane.label()
                    ));
                    return;
                }
                let displayed_cut =
                    pane_cut_now();
                if displayed_cut != area.z {
                    session.fail(format!(
                        "The active work area is on {} slice {}; return to that slice before adding prompts",
                        plane.label(), area.z
                    ));
                    return;
                }
                let [x0, y0, x1, y1] = area.bounds.map(f64::from);
                if at[0] < x0 || at[1] < y0 || at[0] >= x1 || at[1] >= y1 {
                    session.fail("SAM prompts must be inside the active work area");
                    return;
                }
            }
            if let Some(target) = ev
                .current_target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            {
                let _ = target.set_pointer_capture(ev.pointer_id());
            }
            if tool == AnnotationTool::Select
                && session
                    .resources
                    .measurements()
                    .proofread()
                    .with_untracked(|state| state.tool)
                    == Some(proofread::ProofTool::Paint)
            {
                session
                    .resources
                    .annotations()
                    .dispatch(AnnotationCommand::BeginDraft { plane, point: at });
                return;
            }
            if tool == AnnotationTool::SamCorrectionPick {
                let selected = session.resources.segmentation().candidate().get_untracked();
                let sampled = session
                    .resources
                    .segmentation()
                    .preview()
                    .get_untracked()
                    .and_then(|preview| {
                        preview
                            .candidates
                            .into_iter()
                            .find(|candidate| candidate.candidate == selected)
                            .and_then(|candidate| candidate.mask)
                    })
                    .and_then(|mask| {
                        sam_mask_value_at(
                            &mask,
                            &session
                                .resources
                                .segmentation()
                                .corrections()
                                .get_untracked(),
                            at,
                        )
                    });
                let Some(inside) = sampled else {
                    session.fail("The selected SAM candidate has no editable raster label");
                    session
                        .resources
                        .annotations()
                        .dispatch(AnnotationCommand::ClearDraft);
                    return;
                };
                gestures.set_sam_pick_mode(Some(if inside {
                    SamMaskMode::Add
                } else {
                    SamMaskMode::Subtract
                }));
            }
            if matches!(
                tool,
                AnnotationTool::Point
                    | AnnotationTool::SamPositive
                    | AnnotationTool::SamNegative
                    | AnnotationTool::LandmarkPlace
                    | AnnotationTool::LandmarkRelocate
            ) {
                gestures.begin_click(ClickPanGesture {
                    tool,
                    at,
                    client: [ev.client_x(), ev.client_y()],
                    additive: ev.shift_key(),
                    annotation: None,
                    annotation_layer: None,
                });
                return;
            }
            match tool {
                AnnotationTool::LandmarkSelect => {
                    let cut = pane_cut_now() as f64;
                    let timepoint = session.resources.workspace().timepoint.get_untracked() as i32;
                    let chosen = session
                        .resources
                        .annotations()
                        .layers
                        .get_untracked()
                        .into_iter()
                        .filter(|layer| {
                            layer.visible && layer.kind == AnnotationLayerKind::Landmark
                        })
                        .flat_map(|layer| {
                            let layer_id = layer.id;
                            let slab = session
                                .resources
                                .annotations()
                                .styles()
                                .get(&layer_id)
                                .map(|style| style.slab)
                                .unwrap_or_else(|| {
                                    session.resources.annotations().slab.get_untracked()
                                })
                                .max(0.5);
                            layer.annotations.into_iter().filter_map(move |item| {
                                let mut item = session.annotation_display_copy(item)?;
                                if !matches!(
                                    &item.semantic,
                                    Some(newvolim_protocol::AnnotationSemantic::Landmark(_))
                                ) {
                                    return None;
                                }
                                item.geometry = instance_annotations::landmark_plane_geometry(
                                    &item, plane, cut, timepoint, slab,
                                )?;
                                item.contains(
                                    at[0],
                                    at[1],
                                    input_viewport.isotropic_pixel_radius(10.0),
                                )
                                .then_some((layer_id, item))
                            })
                        })
                        .min_by(|(_, left), (_, right)| {
                            left.geometry.area().total_cmp(&right.geometry.area())
                        });
                    gestures.begin_click(ClickPanGesture {
                        tool,
                        at,
                        client: [ev.client_x(), ev.client_y()],
                        additive: false,
                        annotation: chosen.as_ref().map(|(_, item)| item.id),
                        annotation_layer: chosen.map(|(layer, _)| layer),
                    });
                }
                AnnotationTool::Select => {
                    let cut_axis = plane.axes().2;
                    let cut =
                        pane_cut_now() as i32;
                    let timepoint = session.resources.workspace().timepoint.get_untracked() as i32;
                    let visible = session
                        .annotations
                        .active()
                        .into_iter()
                        .filter(|item| !matches!(item.semantic,Some(newvolim_protocol::AnnotationSemantic::Box3d(_))) && item.at_orthogonal_plane(plane, cut, timepoint))
                        .collect::<Vec<_>>();
                    let selected = session
                        .resources
                        .annotations()
                        .selected
                        .get_untracked()
                        .and_then(|id| visible.iter().find(|item| item.id == id))
                        .cloned();
                    let chosen = selected
                        .filter(|item| {
                            item.contains(at[0], at[1], input_viewport.isotropic_pixel_radius(8.0))
                        })
                        .or_else(|| {
                            authoring::pick_annotation(
                                &visible,
                                at[0],
                                at[1],
                                input_viewport.isotropic_pixel_radius(8.0),
                            )
                            .cloned()
                        });
                    if chosen.as_ref().is_none_or(|item| item.locked) {
                        gestures.begin_click(ClickPanGesture {
                            tool,
                            at,
                            client: [ev.client_x(), ev.client_y()],
                            additive: ev.shift_key(),
                            annotation: chosen.as_ref().map(|item| item.id),
                            annotation_layer: None,
                        });
                    }
                    if let Some(item) = chosen.filter(|item| !item.locked) {
                        session
                            .resources
                            .annotations()
                            .dispatch(AnnotationCommand::SelectObject(Some(item.id)));
                        let handle =
                            selected_handle(&item, at, input_viewport.isotropic_pixel_radius(8.0));
                        // A vertex is inserted by double-clicking an edge (on_double).
                        if ev.shift_key() {
                            if let AnnotationHandle::Vertex(path, vertex) = handle {
                                let mut edited = item;
                                if edited.geometry.remove_vertex(path, vertex) {
                                    session.annotations.remember();
                                    session.update_annotation(edited);
                                }
                            }
                        } else {
                            session.annotations.remember();
                            gestures.set_annotation_drag(Some(AnnotationDrag {
                                original: item,
                                start: at,
                                handle,
                            }));
                        }
                    }
                }
                AnnotationTool::Point
                | AnnotationTool::LandmarkPlace
                | AnnotationTool::LandmarkRelocate => {
                    unreachable!("point clicks are deferred until pointer-up")
                }
                AnnotationTool::Polygon | AnnotationTool::Polyline | AnnotationTool::SamPolygon => {
                    let mut points = session.resources.annotations().draft.get_untracked();
                    if matches!(tool, AnnotationTool::Polygon | AnnotationTool::SamPolygon)
                        && points.len() >= 3
                        && (points[0][0] - at[0]).hypot(points[0][1] - at[1])
                            < input_viewport.isotropic_pixel_radius(8.0)
                    {
                        if tool == AnnotationTool::SamPolygon {
                            session.sam_actions().finish_sam_polygon();
                        } else {
                            session.finish_annotation_draft();
                        }
                    } else {
                        points.push(at);
                        session
                            .resources
                            .annotations()
                            .change_draft_geometry(points);
                    }
                }
                AnnotationTool::Rectangle
                | AnnotationTool::Ellipse
                | AnnotationTool::Profile
                | AnnotationTool::SamArea => {
                    session
                        .resources
                        .annotations()
                        .dispatch(AnnotationCommand::BeginDraft { plane, point: at });
                    session
                        .resources
                        .annotations()
                        .dispatch(AnnotationCommand::AppendDraft(at));
                }
                AnnotationTool::FreehandRegion | AnnotationTool::FreehandLine => session
                    .resources
                    .annotations()
                    .dispatch(AnnotationCommand::BeginDraft { plane, point: at }),
                AnnotationTool::SamPositive | AnnotationTool::SamNegative => {
                    unreachable!("SAM point clicks are deferred until pointer-up")
                }
                AnnotationTool::SamBox => {
                    session
                        .resources
                        .annotations()
                        .dispatch(AnnotationCommand::BeginDraft { plane, point: at });
                    session
                        .resources
                        .annotations()
                        .dispatch(AnnotationCommand::AppendDraft(at));
                }
                AnnotationTool::SamBrushAdd
                | AnnotationTool::SamBrushSubtract
                | AnnotationTool::SamBrushErase
                | AnnotationTool::SamCorrectionAdd
                | AnnotationTool::SamCorrectionRemove
                | AnnotationTool::SamCorrectionPick => session
                    .resources
                    .annotations()
                    .dispatch(AnnotationCommand::BeginDraft { plane, point: at }),
                AnnotationTool::Pan => {}
            }
            return;
        }
        gestures.set_last([ev.client_x(), ev.client_y()]);
        if let Some(target) = ev
            .current_target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        {
            let _ = target.set_pointer_capture(ev.pointer_id());
        }
    };
    let release_workspace = plane_workspace.clone();
    let on_move = move |ev: web_sys::PointerEvent| {
        if let Some(tool) = pose_tool {
            if crate::app::features::layer_pose::dragging(tool) && ev.buttons() & 1 == 0 {
                // The release was missed: end the drag instead of continuing it.
                tool.end_any(session);
            } else if crate::app::features::layer_pose::dragging(tool) {
                if let Some((at, _)) = world_at(&ev) {
                    if crate::app::features::layer_pose::drag_to(session, tool, pane_voxel(at), ev.pointer_id(), ev.shift_key()) {
                        plane_workspace.request_frame();
                        return;
                    }
                }
            } else if ev.buttons() == 0 && tool.is_armed() {
                let part = world_at(&ev).and_then(|(at, viewport)| pose_gizmo_part(tool, at, viewport));
                tool.set_hover(part.map(|part| (pane_id.0, part)));
            }
        }
        if let Some(selection) = selection {
            let over_gizmo = pose_tool.is_some_and(|tool| tool.hover().get_untracked().is_some());
            if ev.buttons() == 0
                && !over_gizmo
                && session.resources.annotations().tool.get_untracked() == AnnotationTool::Pan
            {
                if let Some((at, viewport)) = world_at(&ev) {
                    selection.hover_plane(
                        plane,
                        render_cut.get_untracked(),
                        at,
                        viewport.isotropic_pixel_radius(1.0),
                        [ev.client_x(), ev.client_y()],
                    );
                }
            } else {
                selection.hover_clear();
            }
        }
        if session.resources.presentation().linked_cursor().get_untracked() {
            if let Some((at, _)) = world_at(&ev) {
                let (h_axis, v_axis, cut_axis) = plane.axes();
                let mut voxel = [0.0; 3];
                voxel[h_axis] = at[0];
                voxel[v_axis] = at[1];
                voxel[cut_axis] = f64::from(render_cut.get_untracked()) + 0.5;
                crate::app::view::linked_cursor::publish(
                    session,
                    Some(crate::app::services::presentation_store::LinkedCursorPosition {
                        pane: pane_id.0,
                        voxel,
                    }),
                );
            }
        }
        if let Some((at, input_viewport)) = world_at(&ev) {
            if crate::app::features::deformation::drag_to(
                session,
                plane,
                Some(input_viewport),
                at,
                ev.pointer_id(),
            ) {
                plane_workspace.note_input();
                return;
            }
        }
        let tool = session.resources.annotations().tool.get_untracked();
        let brush_tool = tool.is_sam_brush();
        if brush_tool
            && session
                .resources
                .segmentation()
                .work_area()
                .get_untracked()
                .is_some_and(|area| area.plane == plane)
        {
            sam_brush_cursor.set(world_at(&ev).map(|(at, _)| at));
        } else {
            sam_brush_cursor.set(None);
        }
        let proof_paint = tool == AnnotationTool::Select
            && session
                .resources
                .measurements()
                .proofread()
                .with_untracked(|state| state.tool)
                == Some(proofread::ProofTool::Paint);
        if proof_paint {
            proof_paint_cursor.set(world_at(&ev).map(|(at, _)| at));
        } else {
            proof_paint_cursor.set(None);
        }
        if ev.buttons() == 0 {
            if let (Some((at, _)), Some(shape)) = (
                world_at(&ev),
                session.resources.workspace().voxel_shape.get_untracked(),
            ) {
                let (h_axis, v_axis, cut_axis) = plane.axes();
                if at[0] >= 0.0
                    && at[1] >= 0.0
                    && at[0] < shape[h_axis] as f64
                    && at[1] < shape[v_axis] as f64
                {
                    let xyz = plane.frame().plane_to_xyz(
                        [at[0].floor() as u32, at[1].floor() as u32],
                        pane_cut_now(),
                    );
                    session.inspect_hovered_labels(plane, xyz);
                } else {
                    session.clear_hovered_labels();
                }
            }
        }
        if let Some(pending) = gestures.pending_click() {
            if ev.buttons() & 1 == 0 {
                return;
            }
            let distance = f64::from(ev.client_x() - pending.client[0])
                .hypot(f64::from(ev.client_y() - pending.client[1]));
            if !gestures.is_panning() && distance < 4.0 {
                return;
            }
            gestures.set_panning(true);
        }
        if !gestures.is_panning() {
            if ev.buttons() & 1 == 0 {
                return;
            }
            let Some((mut at, _)) = world_at(&ev) else {
                return;
            };
            if tool == AnnotationTool::SamBox || tool.is_sam_brush() {
                if let Some(area) = session.resources.segmentation().work_area().get_untracked() {
                    at[0] = at[0].clamp(
                        f64::from(area.bounds[0]),
                        f64::from(area.bounds[2]) - f64::EPSILON,
                    );
                    at[1] = at[1].clamp(
                        f64::from(area.bounds[1]),
                        f64::from(area.bounds[3]) - f64::EPSILON,
                    );
                }
            }
            match tool {
                AnnotationTool::Select => {
                    if proof_paint {
                        session.resources.annotations().sample_draft_point(at);
                    } else if let Some(drag) = gestures.annotation_drag() {
                        let edited = move_annotation_drag(&drag, at);
                        if let Some(layer) = session.resources.annotations().layer.get_untracked() {
                            session
                                .resources
                                .annotations()
                                .commit_annotation_edit(layer, edited);
                        }
                    }
                }
                AnnotationTool::Rectangle
                | AnnotationTool::Ellipse
                | AnnotationTool::Profile
                | AnnotationTool::SamArea => {
                    session.resources.annotations().move_draft_endpoint(at)
                }
                AnnotationTool::FreehandRegion | AnnotationTool::FreehandLine => {
                    session.resources.annotations().sample_draft_point(at)
                }
                AnnotationTool::SamBox => session.resources.annotations().move_draft_endpoint(at),
                AnnotationTool::SamBrushAdd
                | AnnotationTool::SamBrushSubtract
                | AnnotationTool::SamBrushErase
                | AnnotationTool::SamCorrectionAdd
                | AnnotationTool::SamCorrectionRemove
                | AnnotationTool::SamCorrectionPick => {
                    session.resources.annotations().sample_draft_point(at)
                }
                _ => {}
            }
            return;
        }
        let (x, y) = (ev.client_x(), ev.client_y());
        if ev.buttons() & 1 == 0 {
            return;
        }
        let Some(camera) = gestures.pan_focus([x, y]) else {
            return;
        };
        // A pan moves this pane's camera only: the shared crosshair, and with it the other panes'
        // slices, stays where it is. The camera is not clamped to the reference volume.
        session.resources.workspace().pan_pane_to(plane, camera);
    };
    let on_up = move |ev: web_sys::PointerEvent| {
        if pose_tool.is_some_and(|tool| crate::app::features::layer_pose::end_drag(session, tool, ev.pointer_id())) {
            release_workspace.request_frame();
            return;
        }
        if crate::app::features::deformation::end_drag(session, ev.pointer_id()) {
            return;
        }
        // Browser input delivery may coalesce the final pointer-move with pointer-up. Commit the
        // release coordinate from the immutable gesture origin before ending interaction mode so
        // acquisition observes the user's final camera, never an arbitrary intermediate sample.
        // A click maps back to the original camera, so this is neutral for selection tools.
        if let Some(camera) = gestures.pan_focus([ev.client_x(), ev.client_y()]) {
            session.resources.workspace().pan_pane_to(plane, camera);
        }
        let Some(finished) = gestures.finish(ev.pointer_id()) else {
            return;
        };
        if let (Some(selection), Some((pointer, client, at, toggle))) = (selection, select_press.get_value()) {
            select_press.set_value(None);
            let moved = f64::from(ev.client_x() - client[0]).hypot(f64::from(ev.client_y() - client[1]));
            if pointer == ev.pointer_id() && moved < 4.0 {
                let pixel = viewport().map_or(1.0, |viewport| viewport.isotropic_pixel_radius(1.0));
                selection.click_plane(plane, render_cut.get_untracked(), at, pixel, toggle);
            }
        }
        session
            .resources
            .workspace()
            .commands()
            .dispatch(DatasetCommand::PlaneInteractionChanged(false));
        ev.prevent_default();
        if let Some(pending) = finished.click {
            if !finished.was_panning {
                match pending.tool {
                    AnnotationTool::Point => session.add_annotation(Annotation {
                        geometry: Geometry::Point(pending.at),
                        plane: AnnotationPlane::at(
                            pane_cut_now()
                                as i32,
                            session.resources.workspace().timepoint.get_untracked() as i32,
                        ),
                        orthogonal_plane: plane,
                        ..Annotation::default()
                    }),
                    AnnotationTool::LandmarkPlace => session.add_landmark(plane, pending.at),
                    AnnotationTool::LandmarkRelocate => {
                        session.relocate_selected_landmark(plane, pending.at);
                        session
                            .resources
                            .annotations()
                            .dispatch(AnnotationCommand::SelectTool(
                                AnnotationTool::LandmarkSelect,
                            ));
                    }
                    AnnotationTool::LandmarkSelect => {
                        if let Some(layer) = pending.annotation_layer {
                            session.annotations.select_layer(Some(layer));
                        }
                        session
                            .resources
                            .annotations()
                            .dispatch(AnnotationCommand::SelectObject(pending.annotation));
                    }
                    AnnotationTool::SamPositive | AnnotationTool::SamNegative => {
                        session.sam_actions().edit_sam_prompts(
                            crate::segmentation_state::PromptEdit::AddPoint(SamPointPrompt {
                                xy: pending.at,
                                positive: pending.tool == AnnotationTool::SamPositive,
                            }),
                        );
                    }
                    AnnotationTool::Select => {
                        session
                            .resources
                            .annotations()
                            .dispatch(AnnotationCommand::SelectObject(pending.annotation));
                        if pending.annotation.is_none() {
                            let cut_axis = plane.axes().2;
                            let xyz = plane.frame().plane_to_xyz(
                                [
                                    pending.at[0].max(0.0).floor() as u32,
                                    pending.at[1].max(0.0).floor() as u32,
                                ],
                                pane_cut_now(),
                            );
                            let radius = world_at(&ev)
                                .map(|(_, viewport)| viewport.isotropic_pixel_radius(1.0))
                                .unwrap_or(1.0);
                            session.inspect_features(
                                xyz,
                                plane,
                                pending.at,
                                radius,
                                pending.additive,
                            );
                        }
                    }
                    _ => {
                        unreachable!("only click tools and selection create click-pan gestures")
                    }
                }
            }
            return;
        }
        if finished.was_panning {
            return;
        }
        let tool = session.resources.annotations().tool.get_untracked();
        if tool == AnnotationTool::Select
            && session
                .resources
                .measurements()
                .proofread()
                .with_untracked(|state| state.tool)
                == Some(proofread::ProofTool::Paint)
        {
            let points = session.resources.annotations().draft.get_untracked();
            session
                .resources
                .annotations()
                .dispatch(AnnotationCommand::ClearDraft);
            if let Some(first) = points.first().copied() {
                let radius = world_at(&ev)
                    .map(|(_, viewport)| viewport.isotropic_pixel_radius(1.0))
                    .unwrap_or(1.0);
                let diameter = session
                    .resources
                    .measurements()
                    .proofread()
                    .with_untracked(|state| state.paint_diameter)
                    * radius;
                let cut_axis = plane.axes().2;
                let sample_xyz = plane.frame().plane_to_xyz(
                    [
                        first[0].floor().max(0.0) as u32,
                        first[1].floor().max(0.0) as u32,
                    ],
                    pane_cut_now(),
                );
                session.paint_label_stroke(plane, points, diameter, sample_xyz);
            }
            return;
        }
        if tool == AnnotationTool::Select {
            if let Some(drag) = gestures.annotation_drag() {
                gestures.set_annotation_drag(None);
                if let Some((at, _)) = world_at(&ev) {
                    if (at[0] - drag.start[0]).hypot(at[1] - drag.start[1]) > 1e-6 {
                        session.update_annotation(move_annotation_drag(&drag, at));
                    }
                }
            }
        } else if tool == AnnotationTool::Profile {
            let points = session.resources.annotations().draft.get_untracked();
            if points.len() == 2
                && (points[0][0] - points[1][0]).hypot(points[0][1] - points[1][1]) > 1e-6
            {
                let level = projection()
                    .filter(|_| {
                        !session
                            .resources
                            .workspace()
                            .pyramid_shapes_xyz
                            .get_untracked()
                            .is_empty()
                    })
                    .map(|projection| {
                        projection.pyramid_level(
                            &session
                                .resources
                                .workspace()
                                .pyramid_shapes_xyz
                                .get_untracked(),
                        )
                    })
                    .unwrap_or(0);
                session.request_line_profile(plane, [points[0], points[1]], level);
                session
                    .resources
                    .annotations()
                    .dispatch(AnnotationCommand::ClearDraft);
            }
        } else if matches!(
            tool,
            AnnotationTool::Rectangle
                | AnnotationTool::Ellipse
                | AnnotationTool::FreehandRegion
                | AnnotationTool::FreehandLine
        ) {
            if session.resources.annotations().draft.get_untracked().len() > 1 {
                session.finish_annotation_draft();
            }
        } else if tool == AnnotationTool::SamArea {
            let points = session.resources.annotations().draft.get_untracked();
            if points.len() == 2
                && (points[0][0] - points[1][0]).hypot(points[0][1] - points[1][1]) > 1e-6
            {
                session
                    .sam_actions()
                    .create_sam_work_area(plane, [points[0], points[1]]);
            } else {
                session
                    .resources
                    .annotations()
                    .dispatch(AnnotationCommand::ClearDraft);
            }
        } else if tool == AnnotationTool::SamBox {
            let points = session.resources.annotations().draft.get_untracked();
            if points.len() == 2
                && (points[0][0] - points[1][0]).hypot(points[0][1] - points[1][1]) > 1e-6
            {
                let min_xy = [
                    points[0][0].min(points[1][0]),
                    points[0][1].min(points[1][1]),
                ];
                let max_xy = [
                    points[0][0].max(points[1][0]),
                    points[0][1].max(points[1][1]),
                ];
                session.sam_actions().edit_sam_prompts(
                    crate::segmentation_state::PromptEdit::AddBox(SamBoxPrompt { min_xy, max_xy }),
                );
            }
            session
                .resources
                .annotations()
                .dispatch(AnnotationCommand::ClearDraft);
        } else if tool.is_sam_brush() {
            let points = session.resources.annotations().draft.get_untracked();
            if !points.is_empty() {
                let mode = match tool {
                    AnnotationTool::SamBrushAdd | AnnotationTool::SamCorrectionAdd => {
                        SamMaskMode::Add
                    }
                    AnnotationTool::SamBrushSubtract | AnnotationTool::SamCorrectionRemove => {
                        SamMaskMode::Subtract
                    }
                    AnnotationTool::SamCorrectionPick => {
                        gestures.sam_pick_mode().unwrap_or(SamMaskMode::Subtract)
                    }
                    _ => SamMaskMode::Erase,
                };
                let pixel_radius = world_at(&ev)
                    .map(|(_, viewport)| viewport.isotropic_pixel_radius(1.0))
                    .unwrap_or(1.0);
                let radius_level_zero = session
                    .resources
                    .segmentation()
                    .brush_diameter()
                    .get_untracked()
                    * 0.5
                    * pixel_radius;
                let stroke = SamMaskStroke {
                    mode,
                    shape: SamMaskShape::Brush,
                    radius_level_zero,
                    points,
                };
                if matches!(
                    tool,
                    AnnotationTool::SamCorrectionAdd
                        | AnnotationTool::SamCorrectionRemove
                        | AnnotationTool::SamCorrectionPick
                ) {
                    session
                            .resources
                            .segmentation()
                            .apply(crate::app::services::segmentation_store::SegmentationCommand::CorrectionAdded(stroke));
                } else {
                    session.sam_actions().edit_sam_prompts(
                        crate::segmentation_state::PromptEdit::AddMaskStroke(stroke),
                    );
                }
            }
            session
                .resources
                .annotations()
                .dispatch(AnnotationCommand::ClearDraft);
            gestures.set_sam_pick_mode(None);
        }
    };
    let on_cancel = move |ev: web_sys::PointerEvent| {
        if let Some(tool) = pose_tool {
            let _ = crate::app::features::layer_pose::end_drag(session, tool, ev.pointer_id());
        }
        crate::app::features::deformation::cancel_drag(session);
        if !gestures.cancel(ev.pointer_id()) {
            return;
        }
        session
            .resources
            .workspace()
            .commands()
            .dispatch(DatasetCommand::PlaneInteractionChanged(false));
        if !matches!(
            session.resources.annotations().tool.get_untracked(),
            AnnotationTool::Polygon | AnnotationTool::Polyline | AnnotationTool::SamPolygon
        ) {
            session
                .resources
                .annotations()
                .dispatch(AnnotationCommand::ClearDraft);
        }
    };
    let on_double = move |ev: web_sys::MouseEvent| {
        // Select tool: double-click on an edge of the selected annotation inserts a vertex there.
        if session.resources.annotations().tool.get_untracked() == AnnotationTool::Select {
            let Some(projection) = projection() else {
                return;
            };
            let at = projection.client_to_voxel([f64::from(ev.client_x()), f64::from(ev.client_y())]);
            let cut = pane_cut_now() as i32;
            let timepoint = session.resources.workspace().timepoint.get_untracked() as i32;
            let radius = projection.viewport.isotropic_pixel_radius(8.0);
            let selected = session.resources.annotations().selected.get_untracked().and_then(|id| {
                session
                    .annotations
                    .active()
                    .into_iter()
                    .find(|item| item.id == id && !item.locked && item.at_orthogonal_plane(plane, cut, timepoint))
            });
            if let Some(item) = selected {
                if let Some((path, edge)) = closest_annotation_edge(&item, at, radius) {
                    let mut edited = item;
                    if edited.geometry.insert_vertex(path, edge, at) {
                        ev.prevent_default();
                        session.annotations.remember();
                        session.update_annotation(edited);
                    }
                }
            }
            return;
        }
        if matches!(
            session.resources.annotations().tool.get_untracked(),
            AnnotationTool::Polygon | AnnotationTool::Polyline | AnnotationTool::SamPolygon
        ) {
            ev.prevent_default();
            if session.resources.annotations().tool.get_untracked() == AnnotationTool::SamPolygon {
                session.sam_actions().finish_sam_polygon();
            } else {
                session.finish_annotation_draft();
            }
        }
    };
    let on_wheel = move |ev: web_sys::WheelEvent| {
        ev.prevent_default();
        if ev.shift_key()
            && session.resources.annotations().tool.get_untracked() == AnnotationTool::Select
            && session
                .resources
                .measurements()
                .proofread()
                .with_untracked(|state| state.tool)
                == Some(proofread::ProofTool::Paint)
        {
            let factor = (-ev.delta_y() * 0.002).exp();
            let diameter = session
                .resources
                .measurements()
                .proofread()
                .with_untracked(|state| state.paint_diameter * factor);
            session.resources.measurements().apply(
                crate::app::services::measurement_store::MeasurementCommand::Proofread(
                    crate::app::services::measurement_store::ProofreadTransition::BrushDiameterSet(
                        diameter,
                    ),
                ),
            );
            return;
        }
        if ev.shift_key()
            && session
                .resources
                .annotations()
                .tool
                .get_untracked()
                .is_sam_brush()
        {
            let factor = (-ev.delta_y() * 0.002).exp();
            session.resources.segmentation().apply(
                crate::app::services::segmentation_store::SegmentationCommand::BrushDiameterScaled(
                    factor,
                ),
            );
            return;
        }
        let Some(projection) = projection() else {
            return;
        };
        let centered = session
            .resources
            .presentation()
            .centered_2d_zoom()
            .get_untracked();
        let cursor = if centered {
            [0.0, 0.0]
        } else {
            projection.offset_from_center([ev.client_x() as f64, ev.client_y() as f64])
        };
        let old_zoom = *session
            .resources
            .workspace()
            .zoom_2d
            .get_untracked()
            .get(plane);
        let new_zoom = wheel_zoom(old_zoom, ev.delta_y(), 0.001, MIN_PLANE_ZOOM);
        // Centred zoom keeps the pane centre fixed (before 2D cameras could pan away from the
        // crosshair, the centre was the crosshair); pointer zoom keeps the voxel under the cursor
        // under the cursor. Either moves this pane's camera only, never the crosshair, and is not
        // clamped to the reference volume, so placed layers beside it stay reachable.
        let camera = if centered {
            projection.viewport.focus_xyz
        } else {
            projection.viewport.focus_for_zoom_at(cursor, new_zoom)
        };
        session
            .resources
            .workspace()
            .commands()
            .dispatch(DatasetCommand::PlaneZoomChanged {
                plane,
                zoom: new_zoom,
            });
        let old_crosshair = session.resources.workspace().crosshair.get_untracked();
        session.resources.workspace().pan_pane_to(plane, camera);
        // A wheel step at the pane centre does not move the crosshair, but it can still cross a
        // pyramid threshold and must ask the server for the newly appropriate source level.
        if !session.uses_plane_tile_cache()
            && session.resources.workspace().crosshair.get_untracked() == old_crosshair
        {}
    };
    let on_context = move |ev: web_sys::MouseEvent| {
        ev.prevent_default();
        session.scene_context().close();
        session.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::ObjectContextClosed,
        );
        let Some(projection) = projection() else {
            return;
        };
        let hit_radius = projection.viewport.isotropic_pixel_radius(1.0);
        let at = projection.client_to_voxel([ev.client_x() as f64, ev.client_y() as f64]);
        if sam_enabled {
            let active_area = session.resources.segmentation().work_area().get_untracked();
            let active = active_area.as_ref().map(|area| area.id.clone());
            let point_index = active_area
                .as_ref()
                .filter(|area| area.plane == plane)
                .and_then(|_| {
                    session
                        .resources
                        .segmentation()
                        .prompts()
                        .get_untracked()
                        .points
                        .iter()
                        .enumerate()
                        .map(|(index, point)| {
                            (index, (point.xy[0] - at[0]).hypot(point.xy[1] - at[1]))
                        })
                        .filter(|(_, distance)| *distance <= 10.0 * hit_radius)
                        .min_by(|left, right| left.1.total_cmp(&right.1))
                        .map(|(index, _)| index)
                });
            if let (Some(area), Some(point_index)) = (active_area.as_ref(), point_index) {
                ev.prevent_default();
                session
                    .resources
                    .measurements()
                    .apply(crate::app::services::measurement_store::MeasurementCommand::ObjectContextClosed);
                session.resources.segmentation().apply(
                    crate::app::services::segmentation_store::SegmentationCommand::AreaContextMenuChanged(Some(
                        SamAreaContextMenu {
                            client: [ev.client_x(), ev.client_y()],
                            id: area.id.clone(),
                            name: area.name.clone(),
                            point_index: Some(point_index),
                        },
                    )),
                );
                return;
            }
            let area = session
                .resources
                .segmentation()
                .work_areas()
                .get_untracked()
                .into_iter()
                .filter(|area| {
                    if area.plane != plane {
                        return false;
                    }
                    let [x0, y0, x1, y1] = area.bounds.map(f64::from);
                    at[0] >= x0 && at[0] < x1 && at[1] >= y0 && at[1] < y1
                })
                .min_by_key(|area| {
                    let [x0, y0, x1, y1] = area.bounds;
                    (
                        active.as_ref() != Some(&area.id),
                        u64::from(x1 - x0) * u64::from(y1 - y0),
                    )
                });
            if let Some(area) = area {
                ev.prevent_default();
                session
                    .resources
                    .measurements()
                    .apply(crate::app::services::measurement_store::MeasurementCommand::ObjectContextClosed);
                session.resources.segmentation().apply(
                    crate::app::services::segmentation_store::SegmentationCommand::AreaContextMenuChanged(Some(
                        SamAreaContextMenu {
                            client: [ev.client_x(), ev.client_y()],
                            id: area.id,
                            name: area.name,
                            point_index: None,
                        },
                    )),
                );
                return;
            }
        }
        session.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::AreaContextMenuChanged(
                None,
            ),
        );
        let mut nearby = Vec::<(f64, MarkerHit)>::new();
        for layer in measurements_enabled
            .then(|| {
                session
                    .resources
                    .measurements()
                    .object_layers()
                    .get_untracked()
            })
            .unwrap_or_default()
            .into_iter()
            .filter(|layer| layer.visible)
        {
            let points = layer.plane_points.get(plane);
            let (h_axis, v_axis, _) = plane.axes();
            for point in points {
                let coordinates = [point.x, point.y, point.z];
                let distance = (coordinates[h_axis] - at[0]).hypot(coordinates[v_axis] - at[1]);
                if distance <= layer.size * hit_radius * 1.5 {
                    nearby.push((distance, MarkerHit {
                        name: layer.summary.name.clone(),
                        row: point.row as usize,
                        id: point.id,
                        toggled: point.toggled,
                        centroid: coordinates,
                    }));
                }
            }
        }
        nearby.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut overlapping: Vec<_> = nearby.into_iter().take(20).map(|(_, hit)| hit).collect();
        if let Some(first) = overlapping.first().cloned() {
            let menu = ObjectContextMenu {
                client: [ev.client_x(), ev.client_y()],
                object_name: first.name.clone(),
                id: first.id.unwrap_or(first.row as u64),
                row: Some(first.row),
                has_id: first.id.is_some(),
                overlapping: std::mem::take(&mut overlapping),
                toggled: first.toggled,
                centroid: first.centroid,
                label_only: false,
                proof: None,
            };
            ev.prevent_default();
            session.resources.segmentation().apply(
                crate::app::services::segmentation_store::SegmentationCommand::AreaContextMenuChanged(None),
            );
            session.resources.measurements().apply(
                crate::app::services::measurement_store::MeasurementCommand::ObjectContextOpened(
                    menu,
                ),
            );
        } else {
            let (h_axis, v_axis, cut_axis) = plane.axes();
            let mut voxel = [0.; 3];
            voxel[h_axis] = at[0];
            voxel[v_axis] = at[1];
            voxel[cut_axis] = f64::from(render_cut.get_untracked()) + 0.5;
            session.scene_context().open_plane(session, [ev.client_x(), ev.client_y()], plane, voxel);
            if labels_enabled && at[0] >= 0.0 && at[1] >= 0.0 {
                let xyz = plane.frame().plane_to_xyz(
                    [at[0].floor() as u32, at[1].floor() as u32],
                    render_cut.get_untracked(),
                );
                session.open_label_context(xyz[0], xyz[1], xyz[2], [ev.client_x(), ev.client_y()]);
            }
        }
    };
    view! {
        <div
            class="pane ortho"
            class:panning=move || session.resources.annotations().tool.get() == AnnotationTool::Pan
                || session.resources.annotations().temporary_pan.get()
            class:hidden-pane=hidden
            node_ref=node_ref
            class:active-pane=move || session.resources.presentation().active_pane().get() == pane_id.0
            style:cursor=move || pose_tool.and_then(|tool| {
                let mode = tool.active_mode().get().filter(|(pane, _)| *pane == pane_id.0).map(|(_, mode)| match mode {
                    crate::app::features::layer_pose::PoseDragMode::Rotate => GizmoPart::Ring,
                    crate::app::features::layer_pose::PoseDragMode::Pivot => GizmoPart::Pivot,
                    _ => GizmoPart::Centre,
                });
                mode.or_else(|| tool.hover().get().filter(|(pane, _)| *pane == pane_id.0).map(|(_, part)| part))
            }).map(|part| part.cursor())
            on:pointerdown=move |ev| {
                session.resources.presentation().apply(
                    crate::app::services::presentation_store::PresentationCommand::ActivePaneChanged(pane_id.0),
                );
                on_down(ev)
            }
            on:pointermove=on_move
            on:pointerup=on_up
            on:pointercancel=on_cancel
            on:lostpointercapture=move |_: web_sys::PointerEvent| {
                if let Some(tool) = pose_tool {
                    tool.end_any(session);
                }
            }
            on:dragstart=move |ev: web_sys::DragEvent| ev.prevent_default()
            on:pointerleave=move |_| {
                if let Some(selection) = selection {
                    selection.hover_clear();
                }
                gestures.clear_cursors();
                session.clear_hovered_labels();
                crate::app::view::linked_cursor::publish(session, None);
            }
            on:dblclick=on_double
            on:wheel=on_wheel
            on:contextmenu=on_context
        >
            <SlicePaneSurface
                plane=plane
                source=SlicePaneImageSource::Cached {
                    pane_id,
                    cut: Signal::derive(move || render_cut.get()),
                    content_bounds: Signal::derive(move || placement().map(|(l,t,w,h)| [l,t,w,h])),
                }
            />
            {move || {
                // Linked cursor from another pane: DOM lines only, the image is not redrawn.
                let presentation = session.resources.presentation();
                let position = presentation.linked_cursor_position().get()
                    .filter(|position| presentation.linked_cursor().get() && position.pane != pane_id.0)?;
                let viewport = projection()?.viewport;
                let slab = presentation.pane_slot(pane_id.0).slab.extent_before_after();
                let (at, on_plane) = crate::app::view::linked_cursor::in_pane(position, plane, render_cut.get(), slab);
                let [x, y] = viewport.voxel_to_screen(at);
                let [width, height] = viewport.pane_size;
                (x >= 0.0 && y >= 0.0 && x <= width && y <= height).then(|| view! {
                    <div class="linked-cursor-h" class:off-plane=!on_plane style=format!("top:{y:.1}px")></div>
                    <div class="linked-cursor-v" class:off-plane=!on_plane style=format!("left:{x:.1}px")></div>
                    <div class="linked-cursor-ring" class:off-plane=!on_plane style=format!("left:{x:.1}px;top:{y:.1}px")
                        title=if on_plane { "Linked cursor (in this plane)" } else { "Linked cursor (off this plane)" }></div>
                })
            }}
            {move || {
                // Pose gizmo of the selected layers: the shared move/rotate gizmo at
                // the pivot (or the layer centre projected here); a dashed pivot marker in panes
                // whose slice does not hold the explicit pivot.
                let tool = pose_tool?;
                let (anchor, full) = crate::app::features::layer_pose::gizmo_anchor(
                    session,
                    tool,
                    plane,
                    render_cut.get(),
                    session.resources.presentation().active_pane().get() == pane_id.0,
                )?;
                let viewport = projection()?.viewport;
                let [x, y] = viewport.voxel_to_screen(anchor);
                let [width, height] = viewport.pane_size;
                if !full {
                    return Some(view! {
                        {(x >= 0.0 && y >= 0.0 && x <= width && y <= height).then(|| view! {
                            <div class="pose-pivot off-plane" style=format!("left:{x:.1}px;top:{y:.1}px")
                                title="Transform pivot (off this plane): set a pivot on this slice to use the gizmo here"></div>
                        })}
                    }.into_any());
                }
                let active = tool.active_mode().get().filter(|(pane, _)| *pane == pane_id.0).map(|(_, mode)| match mode {
                    crate::app::features::layer_pose::PoseDragMode::Rotate => GizmoPart::Ring,
                    crate::app::features::layer_pose::PoseDragMode::Pivot => GizmoPart::Pivot,
                    _ => GizmoPart::Centre,
                });
                let highlight = active.or_else(|| tool.hover().get().filter(|(pane, _)| *pane == pane_id.0).map(|(_, part)| part));
                let readout = tool.readout().get().filter(|(pane, _)| *pane == pane_id.0).map(|(_, text)| text);
                let gizmo = crate::app::features::plane_gizmo::view(x, y, 1.0, crate::app::features::plane_gizmo::GizmoLook {
                    colour: "#ff4fd8",
                    highlight,
                    centre_title: "Drag the centre to move the image in this plane".into(),
                    ring_title: "Drag the ring to rotate the image about the pivot".into(),
                    pivot_title: "Drag this square to move the pivot (the image stays)".into(),
                    readout,
                });
                Some(view! {
                    <svg class="pose-gizmo-layer" width="100%" height="100%"
                        style="position:absolute;inset:0;overflow:visible;pointer-events:none;z-index:4">{gizmo}</svg>
                }.into_any())
            }}
            <canvas class="sam-preview-raster" node_ref=sam_preview_canvas style=move || {
                if !sam_enabled {
                    return "display:none".to_owned();
                }
                let selected = session.resources.segmentation().candidate().get();
                let mask_geometry = session.resources.segmentation().work_area().get()
                    .is_some_and(|area| area.plane == plane).then(|| {
                    session.resources.segmentation().preview().with(|preview| preview.as_ref().and_then(|preview| {
                        preview.candidates.iter()
                            .find(|candidate| candidate.candidate == selected)
                            .and_then(|candidate| candidate.mask.as_ref())
                            .map(|mask| (mask.origin_xy, mask.extent_xy))
                    }))
                }).flatten();
                let Some(((origin, extent), projection)) = mask_geometry.zip(projection())
                else { return "display:none".to_owned(); };
                projection.mask_style(origin, extent)
            }></canvas>
            {crate::app::features::fitting::overlay::link_overlay(session, plane, pane_id, link_workspace.clone(), viewport)}
            {crate::app::features::deformation::knot_overlay(session, plane, pane_id, knot_workspace.clone(), viewport)}
            {move || {
                // Only the overlay's content depends on scale and cut; its position follows the
                // pane camera through the reactive styles below, so a pan moves the SVG instead of
                // rebuilding every annotation, handle and preview path on each pointer move.
                let (Some(shape), Some(inputs)) = (session.resources.workspace().voxel_shape.get(), overlay_content.get()) else { return view! { <span></span> }.into_any() };
                let (h_axis, _, _) = inputs.axes;
                let scale = f64::from_bits(inputs.scale);
                let pixel_radius = f64::from_bits(inputs.pixel_radius);
                let cut = inputs.cut as i32;
                let bound = move |index: usize| overlay_bounds.get().map_or(0.0, |bounds| bounds[index]);
                let timepoint = session.resources.workspace().timepoint.get() as i32;
                let selected = session.resources.annotations().selected.get();
                let layers = session.resources.annotations().layers.get();
                let active_id = session.resources.annotations().layer.get();
                let current_style = session.annotations.current_style();
                let saved_styles = session.resources.annotations().styles();
                let visible = layers.into_iter().filter(|layer| layer.visible).flat_map(|layer| {
                    let active = Some(layer.id) == active_id;
                    let style = if active { current_style.clone() } else { saved_styles.get(&layer.id).cloned().unwrap_or_default() };
                    layer.annotations.into_iter().filter_map(move |item| {
                        let enabled = if matches!(item.semantic,Some(newvolim_protocol::AnnotationSemantic::Landmark(_))) {
                            landmarks_enabled
                        } else {
                            annotations_enabled
                        };
                        if !enabled {
                            return None;
                        }
                        let box_geometry=if let Some(newvolim_protocol::AnnotationSemantic::Box3d(bounds))=&item.semantic {
                            if item.plane.t!=timepoint {return None;}
                            Some(session.box_slice_geometry(bounds,plane,cut as f64)?)
                        } else {None};
                        let item = if box_geometry.is_some() {item} else {session.annotation_display_copy(item)?};
                        if !style.filter.as_ref().is_none_or(|name| &item.label == name) {
                            return None;
                        }
                        let owning_plane = item.orthogonal_plane == plane && item.semantic.is_none();
                        let geometry = box_geometry.or_else(||instance_annotations::landmark_plane_geometry(&item,
                            plane,
                            cut as f64,
                            timepoint,
                            style.slab.max(0.5),
                        ))?;
                        if owning_plane && annotation_z_fade(&item, cut, style.slab) <= 0.0 {
                            return None;
                        }
                        let mut display = item;
                        display.geometry = geometry;
                        if !owning_plane {
                            display.nucleus = None;
                        }
                        Some((active, display, style.clone(), owning_plane))
                    })
                }).collect::<Vec<_>>();
                let draft = if session.resources.annotations().draft_plane.get() == plane {
                    session.resources.annotations().draft.get()
                } else {
                    Vec::new()
                };
                let draft_path = if draft.is_empty() { String::new() } else {
                    // Preview drag-defined shapes with the same geometry that will be saved.
                    // Treating every two-point draft as a line made a rectangle appear as a
                    // diagonal until pointer-up, even though pointer-up stored a rectangle.
                    let tool = session.resources.annotations().tool.get();
                    let preview_tool = match tool {
                        AnnotationTool::SamArea | AnnotationTool::SamBox => AnnotationTool::Rectangle,
                        AnnotationTool::SamPolygon => AnnotationTool::Polygon,
                        _ => tool,
                    };
                    if tool.is_sam_brush()
                        || (tool == AnnotationTool::Select
                            && session.resources.measurements().proofread().with(|state| state.tool)
                                == Some(proofread::ProofTool::Paint))
                    {
                        String::new()
                    } else {
                        let geometry = annotation_geometry(preview_tool, &draft).map(|(geometry, _)| geometry)
                            .unwrap_or_else(|| if draft.len() == 1 { Geometry::Point(draft[0]) } else { Geometry::LineString(draft.clone()) });
                        annotation_svg_path(&geometry, current_style.point_size * 0.5 * pixel_radius)
                    }
                };
                let sam = session.resources.segmentation().prompts().get();
                // Split seeds on this plane's current cut, at voxel centres.
                let proof_seeds = if labels_enabled {
                    let (h_axis, v_axis, cut_axis) = plane.axes();
                    let shown = crosshair_cut.get();
                    session.resources.measurements().proofread().with(|state| {
                        if state.tool != Some(proofread::ProofTool::Split) {
                            return Vec::new();
                        }
                        [(0u8, &state.seeds_a), (1u8, &state.seeds_b)]
                            .into_iter()
                            .flat_map(|(side, seeds)| seeds.iter().map(move |seed| (side, *seed)))
                            .filter(|(_, seed)| seed[cut_axis] == shown)
                            .map(|(side, seed)| ([seed[h_axis] as f64 + 0.5, seed[v_axis] as f64 + 0.5], side))
                            .collect::<Vec<_>>()
                    })
                } else {
                    Vec::new()
                };
                let selected_sam_area = sam_enabled
                    .then(|| session.resources.segmentation().work_area().get())
                    .flatten();
                let active_sam_area = selected_sam_area.as_ref().map(|area| area.id.clone());
                let sam_visible = sam_enabled
                    && session.resources.segmentation().work_area().get().is_some_and(|area| area.plane == plane);
                let mut sam_areas = sam_enabled
                    .then(|| session.resources.segmentation().work_areas().get())
                    .unwrap_or_default();
                // The selected area is also authoritative local state. Keep drawing it even if a
                // delayed list response omitted it; generation checks normally reject that
                // response, and this makes the overlay robust during any future list transition.
                if let Some(area) = selected_sam_area {
                    if !sam_areas.iter().any(|item| item.id == area.id) {
                        sam_areas.push(area);
                    }
                }
                let selected_candidate = session.resources.segmentation().candidate().get();
                // Production masks are painted by the raster canvas. This path remains only for
                // the deterministic development fallback, which has a boundary but no mask.
                let sam_preview_path = sam_visible.then(|| session.resources.segmentation().preview().get()).flatten()
                    .and_then(|preview| preview.candidates.into_iter()
                        .find(|candidate| candidate.candidate == selected_candidate))
                    .and_then(|candidate| (candidate.mask.is_none() && !candidate.boundary.is_empty())
                        .then(|| annotation_svg_path(
                            &Geometry::Polygon(vec![candidate.boundary]), pixel_radius,
                        )))
                    .unwrap_or_default();
                let sam_strokes = sam.mask_strokes.iter().map(|stroke| {
                    let geometry = match stroke.shape {
                        SamMaskShape::Brush => Geometry::LineString(stroke.points.clone()),
                        SamMaskShape::Polygon => Geometry::Polygon(vec![stroke.points.clone()]),
                    };
                    let path = annotation_svg_path(&geometry, stroke.radius_level_zero.max(pixel_radius));
                    let (class, color) = match stroke.mode {
                        SamMaskMode::Add => ("add", "#52e38c"),
                        SamMaskMode::Subtract => ("subtract", "#ff6b78"),
                        SamMaskMode::Erase => ("erase", "#dddddd"),
                    };
                    let width = match stroke.shape { SamMaskShape::Brush => stroke.radius_level_zero * 2.0, SamMaskShape::Polygon => 2.0 * pixel_radius };
                    let fill = if stroke.shape == SamMaskShape::Polygon { color } else { "none" };
                    (path, width, class, color, fill)
                }).collect::<Vec<_>>();
                let proof_paint_active = labels_enabled
                    && session.resources.measurements().proofread().with(|state| state.tool)
                    == Some(proofread::ProofTool::Paint)
                    && session.resources.annotations().tool.get() == AnnotationTool::Select;
                let proof_paint_width = session.resources.measurements().proofread().with(|state| state.paint_diameter) * pixel_radius;
                let proof_paint_path = if proof_paint_active && !draft.is_empty() {
                    annotation_svg_path(&Geometry::LineString(draft.clone()), proof_paint_width * 0.5)
                } else {
                    String::new()
                };
                let profile_display = profile_enabled.then(|| session.resources.measurements().line_profile().get())
                    .flatten().filter(|profile| profile.plane == plane).map(|profile| {
                    let midpoint = [
                        (profile.line[0][0] + profile.line[1][0]) * 0.5,
                        (profile.line[0][1] + profile.line[1][1]) * 0.5 - 8.0 * pixel_radius,
                    ];
                    let label = profile.response.as_ref().map(profile_length_label).unwrap_or_else(|| {
                        format!("{:.1} px", (profile.line[1][0] - profile.line[0][0])
                            .hypot(profile.line[1][1] - profile.line[0][1]))
                    });
                    (
                        annotation_svg_path(
                            &Geometry::LineString(profile.line.to_vec()),
                            current_style.point_size * 0.5 * pixel_radius,
                        ),
                        midpoint,
                        label,
                    )
                });
                let profile_path = profile_display.as_ref().map(|display| display.0.clone()).unwrap_or_default();
                let profile_midpoint = profile_display.as_ref().map(|display| display.1).unwrap_or_default();
                let profile_label = profile_display.map(|display| display.2).unwrap_or_default();
                view! {
                    <svg class="annotation-overlay" style:left=move || format!("{}px", bound(0)) style:top=move || format!("{}px", bound(1))
                        style:width=move || format!("{}px", bound(2)) style:height=move || format!("{}px", bound(3))
                        viewBox=format!("0 0 {} {}", shape[h_axis], shape[plane.axes().1]) preserveAspectRatio="none">
                        {annotations_enabled.then(|| view! { <PeerAnnotations plane=plane scale=scale/> })}
                        {vessel_trace_preview(plane, scale)}
                        <super::box_annotations::BoxSliceHandles plane=plane pixel_radius=pixel_radius/>
                        {visible.into_iter().map(|(active, item, style, owning_plane)| {
                            // A typed landmark has one authoritative spatial position and is
                            // projected into every orthogonal pane.  Its compatibility GeoJSON
                            // plane is therefore not allowed to decide whether the projection is
                            // selected (or it would appear selected only in the pane where it was
                            // originally created).
                            let is_spatial = item.semantic.is_some();
                            let is_selected = active && selected == Some(item.id)
                                && (is_spatial
                                    || (owning_plane
                                        && item.at_orthogonal_plane(plane, cut, timepoint)));
                            let color = item.effective_color().unwrap_or_else(|| if style.color_by_class && !item.label.is_empty() { authoring::class_color(&item.label) } else { style.class_color });
                            let stroke = format!("rgb({},{},{})", color[0], color[1], color[2]);
                            let stroke_width = item.stroke_width.map(|world| (world * scale).max(0.5)).unwrap_or(2.0);
                            let fill_color = if style.filled && matches!(item.geometry, Geometry::Polygon(_) | Geometry::MultiPolygon(_)) { stroke.clone() } else { "none".into() };
                            let radius = if style.world_radius { style.class_radii.get(&item.label).copied().unwrap_or(style.radius) }
                                else { style.point_size * 0.5 * pixel_radius };
                            let d = annotation_svg_path(&item.geometry, radius);
                            let nucleus_path = item.nucleus.as_ref().map(|nucleus| annotation_svg_path(nucleus, radius)).unwrap_or_default();
                            let alpha = style.opacity * if owning_plane { annotation_z_fade(&item, cut, style.slab) } else { 1.0 };
                            let handles = if is_selected && item.semantic.is_none() && session.resources.annotations().tool.get_untracked() == AnnotationTool::Select {
                                if item.is_ellipse || is_rectangle_annotation(&item) {
                                    item.bounds().map(|[x0,y0,x1,y1]| vec![[x0,y0],[x1,y0],[x1,y1],[x0,y1]]).unwrap_or_default()
                                } else { item.geometry.outlines().into_iter().flatten().collect() }
                            } else { Vec::new() };
                            view! {
                                <g>
                                    <path class="annotation-shape" class:selected=is_selected d=d stroke=stroke.clone()
                                        stroke-width=stroke_width.to_string() fill=fill_color fill-opacity="0.19" fill-rule="evenodd"
                                        opacity=alpha.to_string() stroke-linecap="round" stroke-linejoin="round"/>
                                    <path class="annotation-shape" class:selected=is_selected d=nucleus_path stroke=stroke
                                        stroke-width=stroke_width.to_string() fill="none" opacity=alpha.to_string()/>
                                    {handles.into_iter().map(|point| view! {
                                        <circle class="annotation-handle" cx=point[0].to_string() cy=point[1].to_string() r=(4.0*pixel_radius).to_string()/>
                                    }).collect_view()}
                                </g>
                            }
                        }).collect_view()}
                        {sam_areas.into_iter().filter(|area| area.plane == plane).map(|area| {
                            let [x0,y0,x1,y1] = area.bounds;
                            let active = active_sam_area.as_ref() == Some(&area.id);
                            view! { <rect class="sam-work-area" class:active=active x=x0 y=y0
                                width=x1-x0 height=y1-y0/> }
                        }).collect_view()}
                        <path class="sam-preview" d=sam_preview_path fill="#52e38c" fill-opacity="0.22" stroke="#52e38c" stroke-width=(2.0*pixel_radius).to_string()/>
                        {sam.boxes.into_iter().filter(|_| sam_visible).map(|prompt| view! {
                            <rect class="sam-box" x=prompt.min_xy[0] y=prompt.min_xy[1]
                                width=(prompt.max_xy[0]-prompt.min_xy[0]).to_string()
                                height=(prompt.max_xy[1]-prompt.min_xy[1]).to_string()/>
                        }).collect_view()}
                        {sam_strokes.into_iter().filter(|_| sam_visible).map(|(path,width,class,color,fill)| view! {
                            <path class=format!("sam-mask-stroke {class}") d=path stroke=color stroke-width=width.to_string() fill=fill fill-opacity="0.22" stroke-linecap="round" stroke-linejoin="round"/>
                        }).collect_view()}
                        {move || sam_brush_cursor.get().filter(|_| sam_enabled).map(|point| {
                            let color = match session.resources.annotations().tool.get() {
                                AnnotationTool::SamBrushAdd | AnnotationTool::SamCorrectionAdd => "#52e38c",
                                AnnotationTool::SamBrushSubtract | AnnotationTool::SamCorrectionRemove => "#ff6b78",
                                AnnotationTool::SamCorrectionPick => "#ffd848",
                                AnnotationTool::SamBrushErase => "#dddddd",
                                _ => "transparent",
                            };
                            let radius = session.resources.segmentation().brush_diameter().get() * 0.5 * pixel_radius;
                            view! {
                                <g class="sam-brush-cursor" pointer-events="none">
                                    <circle cx=point[0] cy=point[1] r=radius
                                        fill=color fill-opacity="0.12" stroke="#05070a"
                                        stroke-width=3.0*pixel_radius/>
                                    <circle cx=point[0] cy=point[1] r=radius
                                        fill="none" stroke=color stroke-width=1.25*pixel_radius/>
                                </g>
                            }
                        })}
                        <path class="proof-paint-preview" d=proof_paint_path stroke="#ffd848"
                            stroke-width=proof_paint_width fill="none" stroke-opacity="0.48"
                            stroke-linecap="round" stroke-linejoin="round" pointer-events="none"/>
                        {move || proof_paint_cursor.get().filter(|_| {
                            labels_enabled
                                && session.resources.annotations().tool.get() == AnnotationTool::Select
                                && session.resources.measurements().proofread().with(|state| state.tool)
                                    == Some(proofread::ProofTool::Paint)
                        }).map(|point| {
                            let radius = session.resources.measurements().proofread().with(|state| state.paint_diameter) * 0.5 * pixel_radius;
                            view! {
                                <g class="sam-brush-cursor" pointer-events="none">
                                    <circle cx=point[0] cy=point[1] r=radius fill="#ffd848"
                                        fill-opacity="0.12" stroke="#05070a" stroke-width=3.0*pixel_radius/>
                                    <circle cx=point[0] cy=point[1] r=radius fill="none"
                                        stroke="#ffd848" stroke-width=1.25*pixel_radius/>
                                </g>
                            }
                        })}
                        {sam.points.into_iter().filter(|_| sam_visible).map(|prompt| view! {
                            <g class="sam-prompt-point" class:positive=prompt.positive class:negative=!prompt.positive>
                                <circle cx=prompt.xy[0] cy=prompt.xy[1] r=(6.0*pixel_radius).to_string()/>
                                <text x=prompt.xy[0] y=prompt.xy[1]+3.5*pixel_radius font-size=10.0*pixel_radius text-anchor="middle">{if prompt.positive { "+" } else { "−" }}</text>
                            </g>
                        }).collect_view()}
                        {proof_seeds.into_iter().map(|(point, side)| view! {
                            <g class="proof-seed" class:seed-a=side == 0 class:seed-b=side == 1 pointer-events="none">
                                <circle cx=point[0] cy=point[1] r=(6.0*pixel_radius).to_string() stroke-width=(2.0*pixel_radius).to_string()/>
                                <text x=point[0] y=point[1]+3.5*pixel_radius font-size=9.0*pixel_radius text-anchor="middle">{if side == 0 { "A" } else { "B" }}</text>
                            </g>
                        }).collect_view()}
                        <path class="profile-measurement" d=profile_path stroke="#ffd848" stroke-width="2" fill="none"/>
                        <text class="profile-measurement-label" x=profile_midpoint[0] y=profile_midpoint[1]
                            font-size=12.0*pixel_radius text-anchor="middle">{profile_label}</text>
                        <path class="annotation-shape selected" d=draft_path stroke="#ffd848" stroke-width="2" fill="none"/>
                    </svg>
                }.into_any()
            }}
            <details class="pane-menu" on:pointerdown=|ev| ev.stop_propagation() on:wheel=|ev| ev.stop_propagation()>
                <summary title=format!("{} view options", plane.label()) aria-label=format!("{} view options", plane.label())>"…"</summary>
                <div class="pane-menu-popover">
                    <strong>{format!("{} view", plane.label())}</strong>
                    <PaneSlotControls pane=Signal::derive(move || pane_id.0)/>
                    <label title="Keep the shared crosshair fixed while zooming linked planes">
                        <input type="checkbox" prop:checked=move || session.resources.presentation().centered_2d_zoom().get()
                            on:change=move |ev| session.resources.presentation().apply(crate::app::services::presentation_store::PresentationCommand::CenteredZoomChanged(event_target_checked(&ev)))/>
                        " Zoom around centre"
                    </label>
                    <div class="pane-menu-actions">
                        <button type="button" title="Reset this plane's zoom" on:click=move |_| {
                            session.resources.workspace().commands().dispatch(DatasetCommand::PlaneZoomChanged { plane, zoom: 1.0 });
                        }>"Reset zoom"</button>
                        <button type="button" on:click=move |_| session.copy_view_position(Some(plane))>
                            "Copy position"
                        </button>
                        <button type="button" on:click=move |_| session.paste_view_position(Some(plane))>
                            "Paste position"
                        </button>
                        <Show when=super::pane_slot_controls::debug_tools_enabled>
                            <button type="button" on:click=move |_| {
                                spawn_local(async move {
                                    let result = match renderer_diagnostics_json() {
                                        Ok(text) => match write_browser_clipboard(&text).await {
                                            Ok(()) => Ok(()),
                                            Err(_) => write_legacy_browser_clipboard(&text),
                                        },
                                        Err(message) => Err(message),
                                    };
                                    match result {
                                        Ok(()) => session.set_ui_status("Renderer diagnostics copied"),
                                        Err(message) => session.fail(format!("Could not copy renderer diagnostics: {message}")),
                                    }
                                });
                            }>"Copy renderer diagnostics"</button>
                        </Show>
                    </div>
                </div>
            </details>
            <SlicePaneChrome
                plane=plane
                capabilities=SlicePaneCapabilities::ORTHOGONAL
                scale_bar=Signal::derive(move || scale_bar())
                status=Signal::derive(move || plane_position())
                zoom=Signal::derive(move || *session.resources.workspace().zoom_2d.get().get(plane))
            />
        </div>
    }
}

/// A slice pane and, in the 2×2 review, the slider for the axis that cuts it. Keeping the
/// control with its plane makes the mapping explicit: Z selects XY, Y selects XZ, and X selects
/// YZ. Other layouts retain their shared edge controls so a single image pane stays roomy.
#[component]
pub(in crate::app) fn OrthoPaneLeaf(plane: Plane, pane_id: PaneId) -> impl IntoView {
    let session = expect_context::<Session>();
    let cut_axis = plane.axes().2;
    let label = ["X", "Y", "Z"][cut_axis];
    view! {
        <div class="ortho-pane-leaf">
            <OrthoPane plane=plane pane_id=pane_id/>
            <Show when=move || session.resources.presentation().pane_preset().get() == PanePreset::VolumeReview>
                <div class="pane-axis-dock">
                    {axis_slider(session, cut_axis, label, "pane-axis", false)}
                </div>
            </Show>
        </div>
    }
}
