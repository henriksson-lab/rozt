use super::demand_runtime::execute::demand_driven_scene_camera_draw_with_rays;
use super::error::{PortableRenderFailure, PortableRenderFailureKind};
use super::geometry::{layer_world_box, scene_to_source_rows, source_layer_world_box};
use super::model::{
    desktop_frame_size, AnnotationPickPayload, BinaryFrameAttachments, ExecutedRenderReceipt,
    NativePortableDrawRequest, RouteBackendFailure, RouteFrame, RouteRenderer,
};
use super::overlays::{
    depth_aware_annotation_batch_pick, palace_annotation_primitives,
    palace_annotation_primitives_for_route, session_marker_camera,
};
use super::palace::{palace_annotated_scene_on_adapter, prepare_palace_scene_overlay};
use super::projection::{
    native_portable_scene_camera_draw_for_session, palace_scalar_encoding,
    render_palace_portable_camera_draw,
};
use super::rays::portable_world_camera;
use super::transfer::portable_opacity_reference;
use crate::session::LocalSession;
use newvolim_render::overlay as render_overlay;
use palace_frame::{CameraControls, FrameSize};

type DirectRouteExecutor = fn(
    &LocalSession,
    &newvolim_render::NativePortableCameraDrawInput,
    &[crate::session::PalacePhysicalRay],
) -> Result<RouteFrame, RouteBackendFailure>;

type SceneRouteExecutor = fn(
    &LocalSession,
    NativePortableDrawRequest,
    bool,
    Option<&newvolim_render::NativePortableSceneCameraDrawInput>,
) -> Result<RouteFrame, RouteBackendFailure>;

/// Portable execution adapter installed for one renderer-core execution identity. The renderer
/// registry remains the sole ordered capability catalogue; this table attaches crate-local typed
/// executors without making `newvolim-render` depend back on the portable implementation.
#[derive(Clone, Copy)]
struct PortableRendererAdapter {
    execution: newvolim_render::RendererExecution,
    renderer: RouteRenderer,
    direct: Option<DirectRouteExecutor>,
    scene: SceneRouteExecutor,
}

const PORTABLE_RENDERER_ADAPTERS: &[PortableRendererAdapter] = &[
    #[cfg(feature = "renderer-demand")]
    PortableRendererAdapter {
        execution: newvolim_render::RendererExecution::PortableDemand,
        renderer: RouteRenderer::Demand,
        direct: None,
        scene: execute_demand_scene,
    },
    #[cfg(feature = "renderer-static")]
    PortableRendererAdapter {
        execution: newvolim_render::RendererExecution::PortableStatic,
        renderer: RouteRenderer::Palace,
        direct: Some(execute_palace_direct),
        scene: execute_palace_scene,
    },
    #[cfg(feature = "renderer-wgpu")]
    PortableRendererAdapter {
        execution: newvolim_render::RendererExecution::PortableWgpu,
        renderer: RouteRenderer::Native,
        direct: Some(execute_wgpu_direct),
        scene: execute_wgpu_scene,
    },
];

#[cfg(test)]
mod adapter_registry_tests {
    use super::*;

    #[test]
    fn every_installed_portable_renderer_has_one_exact_executor_adapter() {
        let registry = newvolim_render::RenderExtensions::builtin().renderers();
        for descriptor in registry.descriptors() {
            let matching = PORTABLE_RENDERER_ADAPTERS
                .iter()
                .filter(|adapter| adapter.execution == descriptor.execution)
                .collect::<Vec<_>>();
            let is_portable = matches!(
                descriptor.execution,
                newvolim_render::RendererExecution::PortableDemand
                    | newvolim_render::RendererExecution::PortableStatic
                    | newvolim_render::RendererExecution::PortableWgpu
            );
            assert_eq!(matching.len(), usize::from(is_portable));
            if let Some(adapter) = matching.first() {
                assert_eq!(adapter.renderer.backend(), descriptor.backend);
            }
        }
        for adapter in PORTABLE_RENDERER_ADAPTERS {
            let descriptor = registry
                .descriptors()
                .iter()
                .find(|descriptor| descriptor.execution == adapter.execution)
                .expect("every portable executor is advertised by renderer-core");
            assert_eq!(adapter.renderer.backend(), descriptor.backend);
        }
    }

    #[test]
    fn scene_plan_and_receipt_preserve_the_host_renderer_identity() {
        let custom_id = newvolim_render::RendererId::new("test.host.empty");
        let descriptor = newvolim_render::RendererDescriptor {
            id: custom_id,
            ..newvolim_render::RendererDescriptor::for_backend(
                newvolim_render::planner::RenderBackend::EmptyScene,
            )
        };
        let extensions = newvolim_render::RenderExtensions::new(
            newvolim_render::RendererRegistry::new([descriptor]).unwrap(),
            newvolim_render::OverlayRegistry::new([]).unwrap(),
        );
        let plan = scene_render_plan_with_extensions(
            &LocalSession::default(),
            &render_overlay::MarkerSet::default(),
            false,
            false,
            false,
            &extensions,
        );
        let attempt = plan
            .attempt(newvolim_render::planner::RenderBackend::EmptyScene)
            .expect("the host-installed empty renderer is admitted");
        let receipt = attempt
            .executed_receipt(
                extensions.renderers(),
                newvolim_render::planner::RenderBackend::EmptyScene,
                newvolim_render::ExecutedComposition::default(),
            )
            .unwrap();

        assert_eq!(receipt.renderer_id, custom_id);
    }
}

fn portable_adapter(
    descriptor: &newvolim_render::RendererDescriptor,
) -> Result<&'static PortableRendererAdapter, String> {
    PORTABLE_RENDERER_ADAPTERS
        .iter()
        .find(|adapter| adapter.execution == descriptor.execution)
        .ok_or_else(|| format!("{} is not a portable renderer", descriptor.backend.name()))
}

#[cfg(feature = "gpu-runtime")]
fn has_portable_recorder(session: &LocalSession) -> bool {
    session.portable_recorder().is_some()
}

#[cfg(not(feature = "gpu-runtime"))]
fn has_portable_recorder(_session: &LocalSession) -> bool {
    false
}

/// Build the complete portable fallback order before executing any renderer.  Store-specific
/// admission can still reject an individual candidate, but an executor cannot silently choose a
/// different backend.
/// Pick against a route frame at one pixel: the annotation nearest along that pixel's ray, no
/// further than the frame's first-opacity distance there (`+infinity` where the ray found no
/// volume, so nothing is occluded).
pub fn pick_in_route_frame(
    frame: &RouteFrame,
    index: usize,
    annotations: &newvolim_render::AnnotationPrimitiveBatch,
) -> Result<Option<AnnotationPickPayload>, String> {
    let distance = *frame
        .attachments
        .first_opacity_distance
        .get(index)
        .ok_or_else(|| "the route frame omitted the requested depth pixel".to_owned())?;
    let ray = *frame
        .rays
        .get(index)
        .ok_or_else(|| "the route frame omitted the requested pixel ray".to_owned())?;
    depth_aware_annotation_batch_pick(annotations, ray, f64::from(distance))
}

/// The direct route's rays in the physical annotation frame, with the factor that takes the
/// native recorder's voxel-space ray parameter to physical distance.
pub fn direct_route_physical_rays(
    session: &LocalSession,
    packet: &newvolim_render::NativePortableCameraDrawInput,
) -> Result<Vec<crate::session::PalacePhysicalRay>, String> {
    packet
        .rays
        .iter()
        .map(|ray| {
            let global_origin = std::array::from_fn(|axis| {
                f64::from(ray.origin_xyz[axis]) + packet.voxel_origin_xyz[axis] as f64
            });
            session
                .portable_voxel_ray_to_physical(global_origin, ray.direction_xyz.map(f64::from))
                .map_err(|error| error.to_string())
        })
        .collect()
}

/// The frame the direct route displays for an admitted packet.
///
/// Palace's page DVR owns an annotation-free packet. A packet carrying projected annotation
/// records is composited by the native recorder until Palace's overlay pass reaches this route,
/// and its depth is then the surface on screen. The native recorder's distances are its
/// voxel-space ray parameter; they are converted per ray to physical here, so the transported
/// PFM and the pick share one unit, as `newvolim-render`'s `RayDistanceF32` contract requires.
#[cfg(test)]
pub(crate) fn direct_route_frame(
    session: &LocalSession,
    packet: &newvolim_render::NativePortableCameraDrawInput,
    physical_rays: &[crate::session::PalacePhysicalRay],
) -> Result<RouteFrame, String> {
    direct_route_frame_with_receipt(session, packet, physical_rays).map(|(frame, _)| frame)
}

/// Execute only renderer-core-admitted direct attempts and return proof for the exact backend
/// that produced the frame. Executor failure advances only within that immutable plan.
pub fn direct_route_frame_with_receipt(
    session: &LocalSession,
    packet: &newvolim_render::NativePortableCameraDrawInput,
    physical_rays: &[crate::session::PalacePhysicalRay],
) -> Result<(RouteFrame, newvolim_render::planner::ExecutedRenderReceipt), String> {
    direct_route_frame_with_receipt_and_extensions(
        session,
        packet,
        physical_rays,
        newvolim_render::RenderExtensions::builtin(),
    )
}

/// Execute the direct route against the exact renderer authority installed by the host.
pub fn direct_route_frame_with_receipt_and_extensions(
    session: &LocalSession,
    packet: &newvolim_render::NativePortableCameraDrawInput,
    physical_rays: &[crate::session::PalacePhysicalRay],
    extensions: &newvolim_render::RenderExtensions,
) -> Result<(RouteFrame, newvolim_render::planner::ExecutedRenderReceipt), String> {
    if physical_rays.len() != packet.rays.len() {
        return Err("direct route rays do not match the packet".into());
    }
    let registry = extensions.renderers();
    let intent = newvolim_render::planner::RenderIntent {
        visible_image_layers: 1,
        enabled_channels: packet.draw.volume.channels.len(),
        projected_annotations: !packet.draw.annotation_words.is_empty(),
        wants_depth: true,
        ..Default::default()
    };
    let render_plan = newvolim_render::planner::plan_with_extensions(
        intent,
        newvolim_render::planner::RenderEnvironment::PORTABLE_ONLY,
        extensions,
    );
    let mut failures = Vec::new();
    for plan in render_plan.portable_attempts() {
        let descriptor = registry
            .by_backend(plan.backend)
            .map_err(|error| error.to_string())?;
        let adapter = portable_adapter(descriptor).map_err(|error| error.to_string())?;
        let Some(execute) = adapter.direct else {
            failures.push(format!("{} has no direct adapter", plan.backend.name()));
            continue;
        };
        if adapter.renderer == RouteRenderer::Palace && !packet.draw.annotation_words.is_empty() {
            failures.push(format!(
                "{} rejected projected annotations",
                plan.backend.name()
            ));
            continue;
        }
        match execute(session, packet, physical_rays) {
            Ok(frame) => {
                let mut consumed = newvolim_render::ExecutedComposition::default();
                if !packet.draw.annotation_words.is_empty() {
                    consumed.consumed(
                        newvolim_render::CompositionSemantic::ProjectedAnnotations,
                        newvolim_render::CompositionOwner::Backend,
                    );
                }
                let receipt = plan
                    .executed_receipt(registry, frame.renderer.backend(), consumed)
                    .map_err(|error| format!("invalid direct execution receipt: {error:?}"))?;
                return Ok((frame, receipt));
            }
            Err(failure) => failures.push(failure.to_string()),
        }
    }
    Err(failures
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; "))
}

#[cfg(feature = "renderer-static")]
fn execute_palace_direct(
    session: &LocalSession,
    packet: &newvolim_render::NativePortableCameraDrawInput,
    physical_rays: &[crate::session::PalacePhysicalRay],
) -> Result<RouteFrame, RouteBackendFailure> {
    let renderer = RouteRenderer::Palace;
    let fail = |message: String| RouteBackendFailure::internal(renderer, message);
    let rays = physical_rays.iter().map(|ray| ray.ray).collect::<Vec<_>>();
    if !packet.draw.annotation_words.is_empty() {
        return Err(fail("projected annotation records are unsupported".into()));
    }
    let attachments = render_palace_portable_camera_draw(session, packet).map_err(fail)?;
    Ok(RouteFrame {
        attachments,
        rays,
        renderer,
    })
}

#[cfg(feature = "renderer-wgpu")]
fn execute_wgpu_direct(
    _session: &LocalSession,
    packet: &newvolim_render::NativePortableCameraDrawInput,
    physical_rays: &[crate::session::PalacePhysicalRay],
) -> Result<RouteFrame, RouteBackendFailure> {
    let renderer = RouteRenderer::Native;
    let fail = |message: String| RouteBackendFailure::internal(renderer, message);
    let frame = newvolim_wgpu_frame::render_portable_camera_draw(packet, 0).map_err(fail)?;
    let distances = frame
        .ray_distances
        .iter()
        .zip(physical_rays)
        .map(|(distance, ray)| {
            if distance.is_finite() {
                (f64::from(*distance) * ray.physical_distance_per_palace_unit) as f32
            } else {
                *distance
            }
        })
        .collect();
    let attachments = palace_core::gpu::PortableFrameAttachments::new(
        packet.draw.extent_pixels[0],
        packet.draw.extent_pixels[1],
        frame.rgba.into_iter().flatten().collect(),
        distances,
    )
    .ok_or_else(|| fail("native WGPU renderer returned an invalid paired frame".into()))?;
    Ok(RouteFrame {
        attachments,
        rays: physical_rays.iter().map(|ray| ray.ray).collect(),
        renderer,
    })
}

/// The volume frame the scene route displays for a request, in the display's own order of
/// preference: renderer-driven demand over the whole level first (the webview's chunk region is
/// not consulted), then Palace's static-page scene over that region, then the native scene
/// recorder. Annotation compositing is the render command's step on top; the pick needs only the
/// volume surface, which compositing leaves untouched.
#[cfg(test)]
pub fn scene_route_frame(
    session: &LocalSession,
    request: NativePortableDrawRequest,
) -> Result<RouteFrame, String> {
    scene_route_frame_inner(session, request, true)
}

/// Render for display without constructing one `PickRay` per pixel. A pick calls
/// [`scene_route_frame`] and receives the matching rays from that render instead.
#[cfg(test)]
pub fn scene_route_frame_for_display(
    session: &LocalSession,
    request: NativePortableDrawRequest,
) -> Result<(palace_core::gpu::PortableFrameAttachments, RouteRenderer), String> {
    let frame = scene_route_frame_inner(session, request, false)?;
    Ok((frame.attachments, frame.renderer))
}

/// Prepare detection geometry independently of the image attachments, then resolve it
/// on the resident DVR output before vector annotations and the final readback.
#[cfg(test)]
pub fn scene_route_frame_for_display_with_markers(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    markers: &render_overlay::MarkerSet,
) -> Result<(palace_core::gpu::PortableFrameAttachments, RouteRenderer), String> {
    let frame = scene_route_frame_for_display_with_markers_report(session, request, markers)?;
    Ok((frame.attachments, frame.renderer))
}

#[cfg(test)]
pub fn scene_route_frame_for_display_with_markers_report(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    markers: &render_overlay::MarkerSet,
) -> Result<ExecutedRenderReceipt, String> {
    if markers.points.is_empty() && markers.segments.is_empty() && markers.masks.is_empty() {
        let frame = scene_route_frame_inner(session, request, false)?;
        let attachments = frame.attachments;
        let renderer = frame.renderer;
        let backend_composition = backend_composition(session, markers, &attachments);
        let execution = receipt_for_renderer(session, markers, renderer, &backend_composition)?;
        return Ok(ExecutedRenderReceipt {
            attachments,
            rays: frame.rays,
            renderer,
            backend_composition,
            execution,
            physical_surfaces_are_integrated: renderer.physical_surfaces_are_integrated(),
        });
    }
    let frame = if session.portable_recorder().is_some() {
        let controls = overlay_camera_controls(request)?;
        let camera = session_marker_camera(session, controls)?;
        let packet = prepare_palace_scene_overlay(request.width, request.height, &camera, markers)?;
        scene_route_frame_inner(&session.with_prepared_scene_overlay(packet), request, false)?
    } else {
        scene_route_frame_inner(
            &session.with_deferred_portable_annotations(),
            request,
            false,
        )?
    };
    let attachments = frame.attachments;
    let renderer = frame.renderer;
    let backend_composition = backend_composition(session, markers, &attachments);
    let execution = receipt_for_renderer(session, markers, renderer, &backend_composition)?;
    Ok(ExecutedRenderReceipt {
        attachments,
        rays: frame.rays,
        renderer,
        backend_composition,
        execution,
        physical_surfaces_are_integrated: renderer.physical_surfaces_are_integrated(),
    })
}

/// Execute one already-selected portable scene backend.  This is the server planner boundary:
/// the executor may reject the concrete backend, but it cannot silently advance to another
/// renderer.  Fallback order belongs to the caller that owns the complete render plan.
pub fn execute_scene_route_frame_for_display_with_markers(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    markers: &render_overlay::MarkerSet,
    plan: &newvolim_render::planner::PlannedRender,
) -> Result<ExecutedRenderReceipt, RouteBackendFailure> {
    execute_scene_route_frame_for_display_with_markers_and_extensions(
        session,
        request,
        markers,
        plan,
        newvolim_render::RenderExtensions::builtin(),
    )
}

/// Execute a selected portable backend against the same host registry used for admission.
pub fn execute_scene_route_frame_for_display_with_markers_and_extensions(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    markers: &render_overlay::MarkerSet,
    plan: &newvolim_render::planner::PlannedRender,
    extensions: &newvolim_render::RenderExtensions,
) -> Result<ExecutedRenderReceipt, RouteBackendFailure> {
    execute_scene_route_frame_with_options(session, request, markers, plan, extensions, false)
}

fn execute_scene_route_frame_with_options(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    markers: &render_overlay::MarkerSet,
    plan: &newvolim_render::planner::PlannedRender,
    extensions: &newvolim_render::RenderExtensions,
    include_pick_rays: bool,
) -> Result<ExecutedRenderReceipt, RouteBackendFailure> {
    let _profile = super::profile::Span::new("route", request.width, request.height);
    let registry = extensions.renderers();
    let descriptor = registry
        .by_backend(plan.backend)
        .map_err(|error| RouteBackendFailure::internal(RouteRenderer::Native, error.to_string()))?;
    let adapter = portable_adapter(descriptor)
        .map_err(|message| RouteBackendFailure::internal(RouteRenderer::Native, message))?;
    let renderer = adapter.renderer;
    let prepared_session = if plan.intent.overlay_free() {
        session.with_deferred_portable_annotations()
    } else if markers.points.is_empty() && markers.segments.is_empty() && markers.masks.is_empty() {
        session.clone()
    } else if has_portable_recorder(session) {
        let controls = overlay_camera_controls(request)
            .map_err(|message| RouteBackendFailure::internal(renderer, message))?;
        let camera = session_marker_camera(session, controls)
            .map_err(|message| RouteBackendFailure::internal(renderer, message))?;
        let packet = prepare_palace_scene_overlay(request.width, request.height, &camera, markers)
            .map_err(|message| RouteBackendFailure::internal(renderer, message))?;
        session.with_prepared_scene_overlay(packet)
    } else {
        session.with_deferred_portable_annotations()
    };
    let frame = execute_scene_route_backend_planned(
        &prepared_session,
        request,
        include_pick_rays,
        adapter,
    )?;
    let backend_composition = backend_composition(session, markers, &frame.attachments);
    let execution = plan
        .executed_receipt(registry, renderer.backend(), backend_composition.clone())
        .map_err(|error| {
            RouteBackendFailure::internal(
                renderer,
                format!("invalid renderer execution receipt: {error:?}"),
            )
        })?;
    let renderer = frame.renderer;
    Ok(ExecutedRenderReceipt {
        attachments: frame.attachments,
        rays: frame.rays,
        renderer,
        backend_composition,
        execution,
        physical_surfaces_are_integrated: renderer.physical_surfaces_are_integrated(),
    })
}

#[cfg(test)]
fn receipt_for_renderer(
    session: &LocalSession,
    markers: &render_overlay::MarkerSet,
    renderer: RouteRenderer,
    composition: &newvolim_render::ExecutedComposition,
) -> Result<newvolim_render::planner::ExecutedRenderReceipt, String> {
    let registry = newvolim_render::RenderExtensions::builtin().renderers();
    let plan = scene_render_plan(session, markers, true, true, false)
        .attempt(renderer.backend())
        .cloned()
        .ok_or_else(|| format!("{} is not admitted", renderer.backend().name()))?;
    plan.executed_receipt(registry, renderer.backend(), composition.clone())
        .map_err(|error| format!("invalid renderer execution receipt: {error:?}"))
}

impl newvolim_render::planner::RenderScene for LocalSession {
    fn image_layer_semantics(&self) -> newvolim_render::planner::ImageLayerSemantics {
        let layers = self.layer_channels();
        let mut semantics = newvolim_render::planner::ImageLayerSemantics::default();
        for layer in layers.iter().filter(|layer| layer.visible) {
            let enabled = layer
                .channels
                .iter()
                .filter(|channel| channel.enabled)
                .count();
            semantics.enabled_channels += enabled;
            if enabled != 0 {
                semantics.visible_image_layers += 1;
                semantics.transformed_layers |= layer.transform != layer.source_transform;
            }
        }
        semantics
    }
}

/// Build the single renderer-core plan used by the native server scheduler and portable
/// executors. This is the only translation from session/overlay state into renderer semantics.
pub fn scene_render_plan(
    session: &LocalSession,
    markers: &render_overlay::MarkerSet,
    wants_depth: bool,
    include_session_overlays: bool,
    palace_native_available: bool,
) -> newvolim_render::planner::RenderPlan {
    scene_render_plan_with_extensions(
        session,
        markers,
        wants_depth,
        include_session_overlays,
        palace_native_available,
        newvolim_render::RenderExtensions::builtin(),
    )
}

/// Build a scene plan against the exact host extension authority that will execute it.
pub fn scene_render_plan_with_extensions(
    session: &LocalSession,
    markers: &render_overlay::MarkerSet,
    wants_depth: bool,
    include_session_overlays: bool,
    palace_native_available: bool,
    extensions: &newvolim_render::RenderExtensions,
) -> newvolim_render::planner::RenderPlan {
    newvolim_render::planner::plan_with_extensions(
        {
            let image = newvolim_render::planner::RenderScene::image_layer_semantics(session);
            newvolim_render::planner::RenderIntent {
                visible_image_layers: image.visible_image_layers,
                enabled_channels: image.enabled_channels,
                transformed_layers: image.transformed_layers,
                projected_annotations: include_session_overlays
                    && session.has_projected_annotation_fallback(),
                world_annotations: include_session_overlays
                    && session.world_graph_annotations().is_some(),
                marker_points: !markers.points.is_empty(),
                marker_segments: !markers.segments.is_empty(),
                mask_volumes: !markers.masks.is_empty(),
                wants_depth,
            }
        },
        if palace_native_available {
            newvolim_render::planner::RenderEnvironment::ALL
        } else {
            newvolim_render::planner::RenderEnvironment::PORTABLE_ONLY
        },
        extensions,
    )
}

/// Execute only the portable attempts already admitted and ordered by renderer-core.
pub fn execute_portable_render_plan(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    markers: &render_overlay::MarkerSet,
    render_plan: &newvolim_render::planner::RenderPlan,
) -> Result<
    (
        newvolim_render::planner::PlannedRender,
        ExecutedRenderReceipt,
    ),
    PortableRenderFailure,
> {
    execute_portable_render_plan_with_extensions(
        session,
        request,
        markers,
        render_plan,
        newvolim_render::RenderExtensions::builtin(),
    )
}

pub fn execute_portable_render_plan_with_extensions(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    markers: &render_overlay::MarkerSet,
    render_plan: &newvolim_render::planner::RenderPlan,
    extensions: &newvolim_render::RenderExtensions,
) -> Result<
    (
        newvolim_render::planner::PlannedRender,
        ExecutedRenderReceipt,
    ),
    PortableRenderFailure,
> {
    execute_portable_render_plan_with_options(
        session,
        request,
        markers,
        render_plan,
        extensions,
        false,
    )
}

fn execute_portable_render_plan_with_options(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    markers: &render_overlay::MarkerSet,
    render_plan: &newvolim_render::planner::RenderPlan,
    extensions: &newvolim_render::RenderExtensions,
    include_pick_rays: bool,
) -> Result<
    (
        newvolim_render::planner::PlannedRender,
        ExecutedRenderReceipt,
    ),
    PortableRenderFailure,
> {
    if let Some(reason) = session.three_d_unrenderable() {
        return Err(PortableRenderFailure::unrenderable(reason));
    }
    let mut failures = render_plan
        .rejections
        .iter()
        .filter(|rejection| {
            matches!(
                rejection.backend,
                newvolim_render::planner::RenderBackend::PortableDemandScene
                    | newvolim_render::planner::RenderBackend::PortableStaticScene
                    | newvolim_render::planner::RenderBackend::PortableWgpuScene
            )
        })
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let mut failure_kinds = Vec::new();
    for plan in render_plan.portable_attempts() {
        match execute_scene_route_frame_with_options(
            session,
            request,
            markers,
            plan,
            extensions,
            include_pick_rays,
        ) {
            Ok(receipt) => return Ok((plan.clone(), receipt)),
            Err(failure) => {
                failure_kinds.push(failure.kind);
                failures.push(failure.to_string());
            }
        }
    }
    let message = if failures.is_empty() {
        "no portable backend was admitted".to_owned()
    } else {
        failures.join("; ")
    };
    let kind = failure_kinds
        .into_iter()
        .find(|kind| *kind == PortableRenderFailureKind::ResourceBound)
        .unwrap_or(PortableRenderFailureKind::Internal);
    Err(PortableRenderFailure::new(kind, message))
}

/// Build the complete scientific intent once, then admit and execute portable backends in the
/// renderer-core order. Callers cannot invoke fallback renderers without receiving both the
/// selected plan and its execution receipt.
pub fn planned_scene_route_frame(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    markers: &render_overlay::MarkerSet,
    wants_depth: bool,
    include_session_overlays: bool,
) -> Result<
    (
        newvolim_render::planner::PlannedRender,
        ExecutedRenderReceipt,
    ),
    PortableRenderFailure,
> {
    planned_scene_route_frame_with_extensions(
        session,
        request,
        markers,
        wants_depth,
        include_session_overlays,
        newvolim_render::RenderExtensions::builtin(),
    )
}

/// Plan and execute a portable scene against one host-owned extension authority.
pub fn planned_scene_route_frame_with_extensions(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    markers: &render_overlay::MarkerSet,
    wants_depth: bool,
    include_session_overlays: bool,
    extensions: &newvolim_render::RenderExtensions,
) -> Result<
    (
        newvolim_render::planner::PlannedRender,
        ExecutedRenderReceipt,
    ),
    PortableRenderFailure,
> {
    let render_plan = scene_render_plan_with_extensions(
        session,
        markers,
        wants_depth,
        include_session_overlays,
        false,
        extensions,
    );
    execute_portable_render_plan_with_extensions(
        session,
        request,
        markers,
        &render_plan,
        extensions,
    )
}

/// Render a pickable scientific frame through the same planner and executor as display.
/// Only picking materializes matching physical rays; ordinary frames retain GPU ray generation.
pub fn planned_scene_route_frame_for_picking_with_extensions(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    markers: &render_overlay::MarkerSet,
    include_session_overlays: bool,
    extensions: &newvolim_render::RenderExtensions,
) -> Result<
    (
        newvolim_render::planner::PlannedRender,
        ExecutedRenderReceipt,
    ),
    PortableRenderFailure,
> {
    let plan = scene_render_plan_with_extensions(
        session,
        markers,
        true,
        include_session_overlays,
        false,
        extensions,
    );
    execute_portable_render_plan_with_options(session, request, markers, &plan, extensions, true)
}

fn backend_composition(
    session: &LocalSession,
    markers: &render_overlay::MarkerSet,
    attachments: &palace_core::gpu::PortableFrameAttachments,
) -> newvolim_render::ExecutedComposition {
    use newvolim_render::{CompositionOwner, CompositionSemantic};

    let mut executed = newvolim_render::ExecutedComposition::default();
    if attachments.annotation_revision.is_some() {
        if session.has_projected_annotation_fallback() {
            executed.consumed(
                CompositionSemantic::ProjectedAnnotations,
                CompositionOwner::Backend,
            );
        }
        if session.world_graph_annotations().is_some() {
            executed.consumed(
                CompositionSemantic::WorldAnnotations,
                CompositionOwner::Backend,
            );
        }
    }
    if attachments.scene_overlay_revision.is_some() {
        if !markers.points.is_empty() {
            executed.consumed(CompositionSemantic::MarkerPoints, CompositionOwner::Backend);
        }
        if !markers.segments.is_empty() {
            executed.consumed(
                CompositionSemantic::MarkerSegments,
                CompositionOwner::Backend,
            );
        }
        if !markers.masks.is_empty() {
            executed.consumed(CompositionSemantic::MaskVolumes, CompositionOwner::Backend);
        }
    }
    executed
}

pub(crate) fn overlay_camera_controls(
    request: NativePortableDrawRequest,
) -> Result<CameraControls, String> {
    CameraControls {
        focus_xyz: request.focus_xyz,
        orientation: request.orientation,
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
    }
    .validate()
    .map_err(|e| e.to_string())
}

#[cfg(test)]
fn scene_route_frame_inner(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    include_pick_rays: bool,
) -> Result<RouteFrame, String> {
    if let Some(reason) = session.three_d_unrenderable() {
        return Err(reason);
    }
    let mut packet = None;
    let mut failures = Vec::new();
    let render_plan = scene_render_plan(
        session,
        &render_overlay::MarkerSet::default(),
        true,
        true,
        false,
    );
    let renderer_registry = newvolim_render::RenderExtensions::builtin().renderers();
    for attempt in render_plan.portable_attempts() {
        let descriptor = renderer_registry
            .by_backend(attempt.backend)
            .expect("planned renderer remains installed");
        let Ok(adapter) = portable_adapter(descriptor) else {
            continue;
        };
        let renderer = adapter.renderer;
        if renderer != RouteRenderer::Demand && packet.is_none() {
            match native_portable_scene_camera_draw_for_session(request, session) {
                Ok(prepared) => packet = Some(prepared),
                Err(message) => {
                    failures.push(RouteBackendFailure::internal(
                        renderer,
                        format!("static scene preparation failed: {message}"),
                    ));
                    // Palace and native WGPU consume the same immutable prepared packet. If its
                    // construction failed, neither executor can legally run.
                    if renderer == RouteRenderer::Palace {
                        failures.push(RouteBackendFailure::internal(
                            RouteRenderer::Native,
                            format!("static scene preparation failed: {message}"),
                        ));
                    }
                    break;
                }
            }
        }
        match (adapter.scene)(session, request, include_pick_rays, packet.as_ref()) {
            Ok(frame) => return Ok(frame),
            Err(failure) => failures.push(failure),
        }
    }
    Err(failures
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; "))
}

/// Prepare immutable inputs for, and execute, exactly one scene backend.
fn execute_scene_route_backend_planned(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    include_pick_rays: bool,
    adapter: &PortableRendererAdapter,
) -> Result<RouteFrame, RouteBackendFailure> {
    let renderer = adapter.renderer;
    let packet = if adapter.execution == newvolim_render::RendererExecution::PortableDemand
        || renderer == RouteRenderer::Palace
    {
        None
    } else {
        Some(
            native_portable_scene_camera_draw_for_session(request, session).map_err(|message| {
                RouteBackendFailure::internal(
                    renderer,
                    format!("static scene preparation failed: {message}"),
                )
            })?,
        )
    };
    (adapter.scene)(session, request, include_pick_rays, packet.as_ref())
}

#[cfg(feature = "renderer-demand")]
fn execute_demand_scene(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    include_pick_rays: bool,
    _packet: Option<&newvolim_render::NativePortableSceneCameraDrawInput>,
) -> Result<RouteFrame, RouteBackendFailure> {
    let renderer = RouteRenderer::Demand;
    let fail = |message: String| RouteBackendFailure::internal(renderer, message);
    let (attachments, rays) = demand_driven_scene_camera_draw_with_rays(session, request)
        .map_err(|failure| RouteBackendFailure::from_failure(renderer, failure))?;
    let rays = if include_pick_rays {
        rays.iter()
            .map(|ray| {
                newvolim_render::PickRay::new(
                    ray.origin().map(f64::from),
                    ray.direction().map(f64::from),
                )
                .map_err(|error| fail(error.to_string()))
            })
            .collect::<Result<Vec<_>, _>>()?
    } else {
        Vec::new()
    };
    Ok(RouteFrame {
        attachments,
        rays,
        renderer,
    })
}

#[cfg(feature = "renderer-static")]
fn execute_palace_scene(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    include_pick_rays: bool,
    _packet: Option<&newvolim_render::NativePortableSceneCameraDrawInput>,
) -> Result<RouteFrame, RouteBackendFailure> {
    let renderer = RouteRenderer::Palace;
    let fail = |message: String| RouteBackendFailure::internal(renderer, message);
    // A scene fallback must represent every visible source. The scalar chunk-region
    // request is only an admission probe; rendering it as the full scene can silently
    // omit tissue after camera rotation. Reuse full-level admission and its coarsening
    // policy, with immutable world annotations composed by the adapter exactly once.
    let (scene, table, rays, _) = super::demand::full_level_scene_inputs_fitting(session, request)
        .map_err(|failure| RouteBackendFailure::from_failure(renderer, failure))?;
    let (attachments, _, _) =
        palace_annotated_scene_on_adapter(session, request, &scene, Some(&table)).map_err(fail)?;
    let rays = if include_pick_rays {
        rays.iter()
            .map(|ray| {
                newvolim_render::PickRay::new(
                    ray.origin().map(f64::from),
                    ray.direction().map(f64::from),
                )
                .map_err(|error| fail(error.to_string()))
            })
            .collect::<Result<Vec<_>, _>>()?
    } else {
        Vec::new()
    };
    Ok(RouteFrame {
        attachments,
        rays,
        renderer,
    })
}

#[cfg(feature = "renderer-wgpu")]
fn execute_wgpu_scene(
    _session: &LocalSession,
    _request: NativePortableDrawRequest,
    include_pick_rays: bool,
    packet: Option<&newvolim_render::NativePortableSceneCameraDrawInput>,
) -> Result<RouteFrame, RouteBackendFailure> {
    let renderer = RouteRenderer::Native;
    let fail = |message: String| RouteBackendFailure::internal(renderer, message);
    let packet = packet.ok_or_else(|| fail("prepared scene packet is absent".into()))?;
    let frame = newvolim_wgpu_frame::render_portable_scene_camera_draw(packet, 0).map_err(fail)?;
    let attachments = palace_core::gpu::PortableFrameAttachments::new(
        packet.draw.extent_pixels[0],
        packet.draw.extent_pixels[1],
        frame.rgba.into_iter().flatten().collect(),
        frame.ray_distances,
    )
    .ok_or_else(|| fail("native scene renderer returned an invalid paired frame".into()))?;
    Ok(RouteFrame {
        attachments,
        rays: scene_packet_rays(packet, include_pick_rays).map_err(fail)?,
        renderer,
    })
}

fn scene_packet_rays(
    packet: &newvolim_render::NativePortableSceneCameraDrawInput,
    include_pick_rays: bool,
) -> Result<Vec<newvolim_render::PickRay>, String> {
    if !include_pick_rays {
        return Ok(Vec::new());
    }
    packet
        .rays
        .iter()
        .map(|ray| {
            newvolim_render::PickRay::new(ray.origin_world, ray.direction_world)
                .map_err(|error| error.to_string())
        })
        .collect()
}

/// Convert the already-admitted ordered scene and its one-authority world rays to Palace's
/// bounded physical scene contract.  Page owners are global static binding slots, never channel
/// ordinals, so a channel cannot accidentally read a neighbour's resident scalar range.
pub fn palace_dvr_scene_from_native_camera(
    input: &newvolim_render::NativePortableSceneCameraDrawInput,
) -> Result<palace_core::gpu::PortableDvrSceneFrameInput, String> {
    let scene = &input.draw.scene;
    let pages = &scene.frame.page_submission.pages;
    let mut layers = Vec::new();
    for layer in &scene.layers {
        let (minimum, maximum) = source_layer_world_box(
            layer.transform,
            layer.voxel_origin_xyz,
            layer.dimensions_xyz,
        );
        let mut channels = Vec::new();
        for channel in &layer.channels {
            let first = channel.page_offset as usize;
            let end = first
                .checked_add(channel.page_count as usize)
                .ok_or("scene page range overflows")?;
            let channel_pages = pages
                .get(first..end)
                .ok_or("scene page range is outside admission")?
                .iter()
                .enumerate()
                .map(|(offset, words)| {
                    palace_core::gpu::PortableTensorPage::new(
                        (first + offset + 1) as u64,
                        words.clone(),
                    )
                    .ok_or("scene page is not admitted")
                })
                .collect::<Result<Vec<_>, _>>()?;
            let volume = palace_core::gpu::PortableDvrVolumeLevel::new(
                layer.dimensions_xyz,
                minimum,
                maximum,
                channel_pages,
            )
            .ok_or("scene volume is invalid")?;
            let transfer = channel.transfer;
            let lo = transfer.window_start as f32;
            let hi = transfer.window_end as f32;
            if !lo.is_finite() || !hi.is_finite() || hi <= lo {
                return Err("scene transfer window is invalid".into());
            }
            let lut = (0..256)
                .map(|i| {
                    let intensity = i as f32 / 255.0;
                    let intensity = if transfer.inverted {
                        1.0 - intensity
                    } else {
                        intensity
                    };
                    [
                        transfer.color_srgb[0],
                        transfer.color_srgb[1],
                        transfer.color_srgb[2],
                        (intensity * transfer.opacity * 255.0) as u8,
                    ]
                })
                .collect();
            let transfer = palace_core::gpu::PortableTransferFunction::new(lo, hi, lut)
                .ok_or("scene transfer is invalid")?;
            channels.push(
                palace_core::gpu::PortableDvrSceneChannel::new(volume, transfer)
                    .with_scalar_encoding(palace_scalar_encoding(layer.scalar_type))
                    .with_scene_to_source(scene_to_source_rows(layer.transform)?)
                    .ok_or("scene channel has invalid rigid placement")?,
            );
        }
        layers.push(
            palace_core::gpu::PortableDvrSceneLayer::new(channels)
                .ok_or("scene channels exceed bound")?,
        );
    }
    let scene_minimum = scene
        .layers
        .iter()
        .fold([f32::INFINITY; 3], |minimum, layer| {
            let (origin, _) = layer_world_box(
                layer.transform,
                layer.voxel_origin_xyz,
                layer.dimensions_xyz,
            );
            std::array::from_fn(|axis| minimum[axis].min(origin[axis]))
        });
    let scene_maximum = scene
        .layers
        .iter()
        .fold([f32::NEG_INFINITY; 3], |maximum, layer| {
            let (_, end) = layer_world_box(
                layer.transform,
                layer.voxel_origin_xyz,
                layer.dimensions_xyz,
            );
            std::array::from_fn(|axis| maximum[axis].max(end[axis]))
        });
    // A framed camera necessarily has pixels that miss the admitted scene.  Such a ray is
    // admitted as a degenerate `near == far` interval, which carries no samples and renders as a
    // transparent pixel with `+infinity` depth on both the core oracle and the WGPU shader.
    // Rejecting the packet instead would push almost every realistic camera back onto the native
    // renderer because one pixel missed.
    let rays = input
        .rays
        .iter()
        .map(|ray| {
            let origin = ray.origin_world.map(|v| v as f32);
            let direction = ray.direction_world.map(|v| v as f32);
            let ray = palace_core::gpu::PortableRayInterval::new(origin, direction, 0.0, f32::MAX)
                .ok_or("scene world ray is invalid")?;
            ray.clipped_to_aabb(scene_minimum, scene_maximum)
                .or_else(|| palace_core::gpu::PortableRayInterval::new(origin, direction, 0.0, 0.0))
                .ok_or("scene world ray is not representable as a transparent interval")
        })
        .collect::<Result<Vec<_>, _>>()?;
    let step = scene
        .layers
        .iter()
        .flat_map(|layer| layer.transform.scale)
        .map(|v| v.abs() as f32 * 0.5)
        .filter(|v| v.is_finite() && *v > 0.0)
        .fold(f32::INFINITY, f32::min);
    palace_core::gpu::PortableDvrSceneFrameInput::new(
        input.draw.extent_pixels[0],
        input.draw.extent_pixels[1],
        layers,
        rays,
        step,
        portable_opacity_reference(std::array::from_fn(|axis| {
            (scene_maximum[axis] - scene_minimum[axis]).abs()
        }))?,
    )
    .ok_or_else(|| "scene DVR packet is not admitted".into())
}

/// Palace now owns both passes of an ordered scene frame: the volume raymarch and the
/// depth-tested projected-annotation composite over its own first-opacity attachment. An
/// annotation-bearing packet is no longer a reason to leave the portable route. The native scene
/// renderer remains the fallback for a packet Palace cannot admit, a host without an eligible
/// adapter, or a projected record Palace rejects.
pub fn render_native_portable_scene_camera_draw_for_session(
    request: NativePortableDrawRequest,
    session: &LocalSession,
) -> Result<BinaryFrameAttachments, String> {
    render_native_portable_scene_camera_draw_for_session_with_extensions(
        request,
        session,
        newvolim_render::RenderExtensions::builtin(),
    )
}

/// Render a portable scene using the same extension authority installed by its host.
pub fn render_native_portable_scene_camera_draw_for_session_with_extensions(
    request: NativePortableDrawRequest,
    session: &LocalSession,
    extensions: &newvolim_render::RenderExtensions,
) -> Result<BinaryFrameAttachments, String> {
    // One frame decision for display and pick alike (`scene_route_frame`): renderer-driven
    // demand first — the scene pass decides which chunks it needs, so the webview-supplied chunk
    // region is not consulted — then the region-based Palace scene, then the native recorder.
    let markers = render_overlay::MarkerSet::default();
    let (plan, mut receipt) = planned_scene_route_frame_with_extensions(
        session, request, &markers, false, true, extensions,
    )?;
    let attachments = composite_scene_overlays(
        session,
        request,
        receipt.attachments,
        &markers,
        receipt.renderer != RouteRenderer::Native,
        receipt.physical_surfaces_are_integrated,
    )?;
    let composition = plan.composition_for(&receipt.backend_composition);
    newvolim_render::planner::finish_composition(&composition, &mut receipt.backend_composition)
        .map_err(|error| format!("composition receipt failed: {error:?}"))?;
    BinaryFrameAttachments::portable_frame_attachments(attachments)
}

/// Composite this session's projected annotations over a Palace-rendered scene frame.
///
/// The returned frame keeps the volume's first-opacity attachment untouched, so the picker and
/// any later pass still test against the surface the raymarch produced. An empty annotation set
/// is a no-op, which is why this is on the common path rather than behind a branch.
pub fn composite_palace_scene_annotations(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    frame: palace_core::gpu::PortableFrameAttachments,
) -> Result<palace_core::gpu::PortableFrameAttachments, String> {
    composite_palace_scene_annotations_inner(session, request, frame, false)
}

fn composite_palace_scene_annotations_inner(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    frame: palace_core::gpu::PortableFrameAttachments,
    physical_surfaces_are_integrated: bool,
) -> Result<palace_core::gpu::PortableFrameAttachments, String> {
    let mesh = session.portable_world_mesh();
    if session.annotation_primitives().spans().is_empty() && mesh.is_none() {
        return Ok(frame);
    }
    let empty_packet =
        (mesh.is_some() && session.portable_world_annotations().is_none()).then(|| {
            palace_core::gpu::world_annotation::WorldAnnotationPacket::new(
                1,
                std::sync::Arc::from([]),
            )
            .expect("empty world packet is valid")
        });
    if let Some(packet) = session
        .portable_world_annotations()
        .or(empty_packet.as_ref())
    {
        if frame.annotation_revision == Some(packet.cache_id()) {
            return Ok(frame);
        }
        #[cfg(feature = "gpu-runtime")]
        {
            if let Some(recorder) = session.portable_recorder() {
                return recorder.record_world_annotation_composite(
                    &frame,
                    packet,
                    portable_world_camera(session, request)?,
                    physical_surfaces_are_integrated,
                    mesh,
                );
            }
        }
    }
    let size = desktop_frame_size(request.width, request.height, 1)?;
    let controls = CameraControls {
        focus_xyz: request.focus_xyz,
        orientation: request.orientation,
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
    }
    .validate()
    .map_err(|error| error.to_string())?;
    let root = session
        .dataset_root()
        .ok_or_else(|| "open a local OME-Zarr dataset before compositing annotations".to_owned())?;
    let mut primitives =
        palace_annotation_primitives_for_route(session, &root, size, controls, false)?;
    if physical_surfaces_are_integrated {
        primitives.retain(|primitive| {
            primitive.kind() != palace_core::gpu::ProjectedPrimitiveKind::Triangle
                || primitive.annotation_id() <= (1_u32 << 31)
        });
    }
    // Hidden image volumes use an empty frame rather than the native world-graph pass.
    // Large graph polylines can exceed the static GPU packet even when their raster work is
    // small. Keep every segment and composite them with one global private-depth buffer.
    if primitives.len() > palace_core::gpu::PortableAnnotationCompositeInput::MAX_PRIMITIVES {
        return palace_core::gpu::PortableAnnotationCompositeInput::composite_sparse_cpu(
            frame, primitives, 32_000_000,
        )
        .ok_or_else(|| {
            "projected annotation overlay exceeds the sparse CPU work budget".to_owned()
        });
    }
    let input = palace_core::gpu::PortableAnnotationCompositeInput::new(frame, primitives)
        .ok_or_else(|| "projected annotation packet exceeds the portable bound".to_owned())?;
    if input.primitives().is_empty() {
        return Ok(input.frame().clone());
    }
    if let Some(composited) = palace_annotation_composite_on_adapter(session, &input) {
        return Ok(composited);
    }
    input.composite_cpu().ok_or_else(|| {
        "portable annotation composite oracle rejected its admitted input".to_owned()
    })
}

/// Composite the 3D overlays over a finished frame of any route. Detection markers and trails are
/// ordered in a private depth buffer and remain deliberately visible. Selected masks use the
/// volume's paired depth and accumulated alpha: masks in front composite over it, while embedded
/// masks are attenuated by its remaining transparency. The returned first-opacity attachment
/// remains the volume's own and is available to the separate vector-annotation picker.
pub fn composite_scene_overlays(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    mut frame: palace_core::gpu::PortableFrameAttachments,
    markers: &render_overlay::MarkerSet,
    annotations: bool,
    physical_surfaces_are_integrated: bool,
) -> Result<palace_core::gpu::PortableFrameAttachments, String> {
    if markers.points.is_empty() && markers.segments.is_empty() && markers.masks.is_empty() {
        return if annotations {
            composite_palace_scene_annotations_inner(
                session,
                request,
                frame,
                physical_surfaces_are_integrated,
            )
        } else {
            Ok(frame)
        };
    }
    if frame.scene_overlay_revision.is_some() {
        return if annotations {
            composite_palace_scene_annotations_inner(
                session,
                request,
                frame,
                physical_surfaces_are_integrated,
            )
        } else {
            Ok(frame)
        };
    }
    let controls = overlay_camera_controls(request)?;
    let camera = session_marker_camera(session, controls)?;
    #[cfg(feature = "gpu-runtime")]
    if let Some(recorder) = session.portable_recorder() {
        if frame.annotation_revision.is_none() {
            let overlay =
                prepare_palace_scene_overlay(request.width, request.height, &camera, markers)?;
            let mesh = annotations.then(|| session.portable_world_mesh()).flatten();
            let empty_vectors = (mesh.is_some() && session.portable_world_annotations().is_none())
                .then(|| {
                    palace_core::gpu::world_annotation::WorldAnnotationPacket::new(
                        1,
                        std::sync::Arc::from([]),
                    )
                    .expect("empty world packet is valid")
                });
            let vectors = if annotations {
                session
                    .portable_world_annotations()
                    .or(empty_vectors.as_ref())
                    .map(|p| {
                        Ok::<_, String>((
                            p,
                            portable_world_camera(session, request)?,
                            physical_surfaces_are_integrated,
                        ))
                    })
                    .transpose()?
            } else {
                None
            };
            let frame = recorder.composite_scene_overlays_and_world(
                &frame,
                Some(&overlay),
                vectors,
                mesh,
            )?;
            return if annotations {
                composite_palace_scene_annotations_inner(
                    session,
                    request,
                    frame,
                    physical_surfaces_are_integrated,
                )
            } else {
                Ok(frame)
            };
        }
    }
    if frame.annotation_revision.is_some() {
        return Err("detection overlays must precede vector annotations".into());
    }
    render_overlay::overlay_marker_set_with_volume_depth(
        &mut frame.rgba,
        &frame.first_opacity_distance,
        frame.width,
        frame.height,
        &camera,
        markers,
    )?;
    if annotations {
        frame = composite_palace_scene_annotations_inner(
            session,
            request,
            frame,
            physical_surfaces_are_integrated,
        )?;
    }
    Ok(frame)
}

/// Whether a finished volume frame needs a physical depth attachment for visible overlays.
/// This is evaluated before native Palace readback so an image-only scene does not copy an f32
/// surface to the CPU only to discover that no consumer exists.
pub fn scene_overlays_need_depth(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    markers: &render_overlay::MarkerSet,
) -> Result<bool, String> {
    if !(markers.points.is_empty() && markers.segments.is_empty() && markers.masks.is_empty()) {
        return Ok(true);
    }
    let root = session
        .dataset_root()
        .ok_or_else(|| "open a local OME-Zarr dataset before projecting annotations".to_owned())?;
    Ok(!palace_annotation_primitives(
        session,
        &root,
        FrameSize::new(request.width, request.height).map_err(|error| error.to_string())?,
        CameraControls {
            focus_xyz: request.focus_xyz,
            orientation: request.orientation,
            orbit_delta: [request.orbit_x, request.orbit_y],
            zoom: request.zoom,
        },
    )?
    .is_empty())
}

/// Acquire a local adapter and composite, returning `None` for every host-capability or recording
/// failure so the caller can fall back to the core oracle.
pub fn palace_annotation_composite_on_adapter(
    session: &LocalSession,
    input: &palace_core::gpu::PortableAnnotationCompositeInput,
) -> Option<palace_core::gpu::PortableFrameAttachments> {
    #[cfg(feature = "gpu-runtime")]
    {
        return session
            .portable_recorder()?
            .record_annotation_composite(input)
            .ok();
    }
    #[cfg(not(feature = "gpu-runtime"))]
    {
        let _ = (session, input);
        None
    }
}
