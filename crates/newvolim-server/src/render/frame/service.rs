use std::{path::Path, time::Instant};

use newvolim_portable::{
    render::{
        error::PortableRenderFailureKind,
        model::{NativePortableDrawRequest, RouteRenderer},
        overlays::{empty_scene_frame, palace_annotation_primitives_for_route_into},
        payload::{
            composite_scene_overlays, execute_portable_render_plan_with_extensions,
            scene_render_plan_with_extensions,
        },
    },
    session::LocalSession,
};
use newvolim_protocol::VolumeRenderIntent;
use newvolim_render::overlay::MarkerSet;
use newvolim_render::planner::{
    finish_composition, CompositionSemantic, ExecutedComposition, OverlayOwner, RenderBackend,
    RenderPlan,
};
#[cfg(feature = "renderer-native")]
use palace_frame::{render_local_zarr_with_camera_attachments, ProgressiveFramePolicy};
use palace_frame::{CameraControls, FrameSize};

#[cfg(feature = "renderer-native")]
use crate::render::encoding::{
    encode_palace_volume_transport, palace_native_markers, palace_native_masks,
    palace_native_scalar_request, PreparedNativeVolume,
};
use crate::render::frame::model::{
    FrameRenderFailure, FrameRenderFailureKind, PreparedScientificScene,
};
use crate::render::{
    completion::RenderStageRelease,
    encoding::{encode_portable_volume_transport, FrameConvergence, RenderBackendIdentity},
    encoding::{VolumeImageCodec, VolumeRenderFrame},
    native::service::PalaceNativeService,
    telemetry::{PortablePhaseTelemetry, RenderCacheTelemetry},
};

#[cfg(feature = "renderer-native")]
const PALACE_INTERACTIVE_BUDGET: std::time::Duration = std::time::Duration::from_millis(5);
#[cfg(feature = "renderer-native")]
const PALACE_SETTLED_BUDGET: std::time::Duration = std::time::Duration::from_millis(50);

#[cfg(test)]
pub(crate) fn render_volume_frame(
    session: Option<&LocalSession>,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
    markers: &MarkerSet,
    palace_native: Option<&PalaceNativeService>,
    render_intent: VolumeRenderIntent,
    wants_depth: bool,
    image_codec: VolumeImageCodec,
    stage: &mut RenderStageRelease,
) -> Result<VolumeRenderFrame, FrameRenderFailure> {
    render_volume_frame_with_prepared_native(
        session,
        root,
        size,
        controls,
        markers,
        palace_native,
        render_intent,
        wants_depth,
        image_codec,
        stage,
        None,
        None,
        None,
        newvolim_render::RenderExtensions::builtin(),
    )
}

pub(crate) fn render_prepared_volume_frame(
    prepared: &PreparedScientificScene,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
    palace_native: Option<&PalaceNativeService>,
    render_intent: VolumeRenderIntent,
    wants_depth: bool,
    image_codec: VolumeImageCodec,
    stage: &mut RenderStageRelease,
) -> Result<VolumeRenderFrame, FrameRenderFailure> {
    render_volume_frame_with_prepared_native(
        prepared.session.as_ref(),
        root,
        size,
        controls,
        &prepared.markers,
        palace_native,
        render_intent,
        wants_depth,
        image_codec,
        stage,
        #[cfg(feature = "renderer-native")]
        prepared.native_volume.clone(),
        #[cfg(not(feature = "renderer-native"))]
        None,
        prepared.render_plan(wants_depth),
        #[cfg(feature = "renderer-native")]
        Some(&prepared.native_masks),
        #[cfg(not(feature = "renderer-native"))]
        None,
        prepared.extensions.as_ref(),
    )
}

fn render_volume_frame_with_prepared_native(
    session: Option<&LocalSession>,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
    markers: &MarkerSet,
    palace_native: Option<&PalaceNativeService>,
    render_intent: VolumeRenderIntent,
    wants_depth: bool,
    image_codec: VolumeImageCodec,
    stage: &mut RenderStageRelease,
    #[cfg(feature = "renderer-native")] prepared_native: Option<PreparedNativeVolume>,
    #[cfg(not(feature = "renderer-native"))] _prepared_native: Option<()>,
    prepared_plan: Option<&RenderPlan>,
    #[cfg(feature = "renderer-native")] prepared_masks: Option<&[palace_frame::NativeMaskVolume]>,
    #[cfg(not(feature = "renderer-native"))] _prepared_masks: Option<&[()]>,
    extensions: &newvolim_render::RenderExtensions,
) -> Result<VolumeRenderFrame, FrameRenderFailure> {
    if let Some(session) = session {
        #[cfg(feature = "renderer-native")]
        let native_request = prepared_native.or_else(|| palace_native_scalar_request(session));
        #[cfg(feature = "renderer-native")]
        // The native Palace scene API currently has no retained indexed-mesh input. Admitting it
        // would silently render the volume without MeshAsset annotations because those are
        // intentionally absent from the sparse projected-primitive lane. The portable Palace
        // path owns the fused retained mesh compositor, so mesh presence is a hard capability
        // boundary rather than a best-effort overlay fallback.
        let native_available = palace_native.is_some()
            && native_request.is_some()
            && session.portable_world_mesh().is_none();
        #[cfg(not(feature = "renderer-native"))]
        let native_available = false;
        let rebuilt_plan;
        let render_plan = if let Some(plan) = prepared_plan {
            plan
        } else {
            let _plan_allocation_phase =
                crate::render::allocation_probe::AllocationPhaseGuard::enter(
                    crate::render::allocation_probe::AllocationPhase::Plan,
                );
            rebuilt_plan = scene_render_plan_with_extensions(
                session,
                markers,
                wants_depth,
                true,
                native_available,
                extensions,
            );
            &rebuilt_plan
        };
        let semantics = render_plan.intent;
        #[cfg(not(feature = "overlay-scientific"))]
        if semantics.projected_annotations
            || semantics.world_annotations
            || semantics.marker_points
            || semantics.marker_segments
            || semantics.mask_volumes
        {
            return Err(
                "scientific overlay compositor is not installed in this server build".into(),
            );
        }
        let request = NativePortableDrawRequest {
            orientation: controls.orientation,
            focus_xyz: controls.focus_xyz,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: size.width,
            height: size.height,
            orbit_x: controls.orbit_delta[0],
            orbit_y: controls.orbit_delta[1],
            zoom: controls.zoom,
        };
        // Every image layer hidden: overlays over an empty frame of the same camera geometry.
        if let Some(empty_plan) = render_plan.attempt(RenderBackend::EmptyScene) {
            let mut executed_composition = ExecutedComposition::default();
            let composition = empty_plan.composition_for(&executed_composition);
            let attachments = composite_scene_overlays(
                session,
                request,
                empty_scene_frame(request)?,
                markers,
                true,
                false,
            )?;
            finish_composition(&composition, &mut executed_composition)
                .map_err(|error| format!("empty-scene composition contract failed: {error:?}"))?;
            stage.release();
            let (png, pfm) =
                encode_portable_volume_transport(&attachments, wants_depth, image_codec)?;
            return Ok(VolumeRenderFrame {
                png,
                mime_type: image_codec.mime_type(),
                codec: image_codec,
                ray_distance_pfm: pfm,
                backend: RenderBackendIdentity::PortableEmpty,
                convergence: FrameConvergence::Final,
                native_timings: None,
                portable_gpu_ms: 0.0,
                attachment_ms: 0.0,
                overlay_ms: 0.0,
                encode_ms: 0.0,
                annotation_projection_ms: 0.0,
                cache: Default::default(),
                portable_phases: Default::default(),
            });
        }
        // Prefer Palace's mature native Vulkan runtime when it can represent the scene exactly.
        // The capability check is deliberately narrow. One to four scalar volumes with matched
        // source pyramids may carry independent proper-rigid placements and are integrated in one
        // Palace ray march; a lone scalar may instead be an isosurface. Unsupported geometry
        // stays on the portable ordered-scene renderer rather than silently losing a layer.
        // Keep embedded trace graphs on the native path. Palace composites their projected
        // ribbon triangles against the volume's first-opacity depth attachment on the GPU.
        // The portable renderer can integrate those triangles as ray events, but making that
        // exact translucent ordering the default turned every graph-bearing dataset into a
        // multi-second CPU preparation path even when the graph was modest.
        #[cfg(feature = "renderer-native")]
        let native_admitted = session
            .portable_world_mesh()
            .is_none()
            .then(|| render_plan.attempt(RenderBackend::PalaceNativeScene))
            .flatten();
        #[cfg(feature = "renderer-native")]
        if let (Some(service), Some(native), Some(plan)) =
            (palace_native, native_request, native_admitted)
        {
            let overlay_allocation_phase =
                crate::render::allocation_probe::AllocationPhaseGuard::enter(
                    crate::render::allocation_probe::AllocationPhase::OverlayPrepare,
                );
            let overlay_free = semantics.overlay_free();
            let annotation_projection_started = Instant::now();
            let annotations = if overlay_free {
                Vec::new()
            } else {
                service.with_annotation_projection_scratch(|scratch| {
                    let mut annotations = service.take_annotation_packets()?;
                    palace_annotation_primitives_for_route_into(
                        session,
                        root,
                        size,
                        controls,
                        true,
                        scratch,
                        &mut annotations,
                    )?;
                    Ok(annotations)
                })?
            };
            let world_annotations = if overlay_free {
                None
            } else {
                session.world_graph_annotations().cloned()
            };
            let projected_on_gpu = !annotations.is_empty();
            let world_on_gpu = world_annotations.is_some();
            let annotation_projection_ms =
                annotation_projection_started.elapsed().as_secs_f64() * 1_000.0;
            let marker_camera = if overlay_free {
                None
            } else {
                Some(newvolim_portable::render::overlays::session_marker_camera(
                    session, controls,
                )?)
            };
            let mixed_depth_overlays = !markers.masks.is_empty()
                && (!markers.points.is_empty() || !markers.segments.is_empty());
            let native_masks = if overlay_free || mixed_depth_overlays {
                Vec::new()
            } else {
                prepared_masks.map_or_else(
                    || palace_native_masks(markers).unwrap_or_default(),
                    <[palace_frame::NativeMaskVolume]>::to_vec,
                )
            };
            let masks_on_gpu = native_masks.len() == markers.masks.len();
            // Points and masks each stay on the GPU independently. Their mixed three-fragment
            // path remains on the exact CPU compositor until Palace and the CPU ray caster share
            // one deterministic depth-order key at near-coincident surfaces. Trails likewise
            // retain the CPU fallback for translucent overlap ordering.
            let native_markers = if overlay_free {
                Some(Vec::new())
            } else if markers.masks.is_empty() {
                palace_native_markers(
                    markers,
                    marker_camera
                        .as_ref()
                        .expect("non-empty overlay intent has a marker camera"),
                    size,
                )
            } else {
                None
            };
            let points_on_gpu = native_markers.is_some();
            let native_markers = native_markers.unwrap_or_default();
            let overlay_camera = if native_masks.is_empty() && world_annotations.is_none() {
                None
            } else {
                let camera = marker_camera
                    .as_ref()
                    .expect("depth overlays have a marker camera");
                Some(palace_frame::CameraRayBasis {
                    origin: camera.origin,
                    forward: camera.forward,
                    right: camera.right,
                    up: camera.up,
                    focal_scale: camera.focal_scale,
                })
            };
            let markers_need_depth = !markers.segments.is_empty()
                || (!points_on_gpu && !markers.points.is_empty())
                || (!masks_on_gpu && !markers.masks.is_empty());
            let read_depth = markers_need_depth || wants_depth;
            let frame_duration = match render_intent {
                VolumeRenderIntent::Interactive => PALACE_INTERACTIVE_BUDGET,
                VolumeRenderIntent::Settled | VolumeRenderIntent::Final => PALACE_SETTLED_BUDGET,
            };
            drop(overlay_allocation_phase);
            let palace_worker_started = Instant::now();
            // For the decline message: each channel's window, opacity and displacement presence.
            let native_summary: Vec<([f32; 2], f32, f32, bool)> = native
                .transfers
                .iter()
                .map(|(_, transfer)| {
                    (transfer.window, transfer.opacity, transfer.opacity_reference_scale, transfer.displacement.is_some())
                })
                .collect();
            let native_result = {
                let _allocation_phase =
                    crate::render::allocation_probe::AllocationPhaseGuard::enter(
                        crate::render::allocation_probe::AllocationPhase::Renderer,
                    );
                service.render(
                    native.root,
                    size,
                    controls,
                    native.transfers,
                    annotations,
                    world_annotations,
                    native_masks,
                    native_markers,
                    overlay_camera,
                    ProgressiveFramePolicy {
                        frame_duration,
                        read_depth,
                        preview_only: render_intent == VolumeRenderIntent::Interactive,
                    },
                )
            };
            let palace_worker_ms = palace_worker_started.elapsed().as_secs_f64() * 1_000.0;
            match native_result {
                Ok(native) => {
                    let mut executed_composition = ExecutedComposition::default();
                    if projected_on_gpu {
                        executed_composition.consumed(
                            CompositionSemantic::ProjectedAnnotations,
                            OverlayOwner::Backend,
                        );
                    }
                    if world_on_gpu {
                        executed_composition
                            .consumed(CompositionSemantic::WorldAnnotations, OverlayOwner::Backend);
                    }
                    if points_on_gpu && semantics.marker_points {
                        executed_composition
                            .consumed(CompositionSemantic::MarkerPoints, OverlayOwner::Backend);
                    }
                    if masks_on_gpu && semantics.mask_volumes {
                        executed_composition
                            .consumed(CompositionSemantic::MaskVolumes, OverlayOwner::Backend);
                    }
                    let composition = plan.composition_for(&executed_composition);
                    // Palace has returned CPU-resident attachments and its dedicated Vulkan
                    // worker is free. Permit the next camera now; overlays and encoding below
                    // run concurrently on this blocking worker.
                    stage.release();
                    let native_timings = native.timings;
                    let convergence = if native.is_final() {
                        FrameConvergence::Final
                    } else {
                        FrameConvergence::Preview
                    };
                    let attachment_started = Instant::now();
                    let presentation_allocation_phase =
                        crate::render::allocation_probe::AllocationPhaseGuard::enter(
                            crate::render::allocation_probe::AllocationPhase::Presentation,
                        );
                    if let Some(native) = native.attachments.portable_frame_attachments() {
                        let attachment_ms = attachment_started.elapsed().as_secs_f64() * 1_000.0;
                        let overlay_started = Instant::now();
                        let mut cpu_markers = markers.clone();
                        if masks_on_gpu {
                            cpu_markers.masks.clear();
                        }
                        if points_on_gpu {
                            cpu_markers.points.clear();
                        }
                        let composite_annotations = !executed_composition
                            .is_consumed(CompositionSemantic::ProjectedAnnotations)
                            || !executed_composition
                                .is_consumed(CompositionSemantic::WorldAnnotations);
                        let attachments = composite_scene_overlays(
                            session,
                            request,
                            native,
                            &cpu_markers,
                            composite_annotations,
                            false,
                        )?;
                        finish_composition(&composition, &mut executed_composition).map_err(
                            |error| format!("native composition contract failed: {error:?}"),
                        )?;
                        let overlay_ms = overlay_started.elapsed().as_secs_f64() * 1_000.0;
                        drop(presentation_allocation_phase);
                        let encode_started = Instant::now();
                        let _encode_allocation_phase =
                            crate::render::allocation_probe::AllocationPhaseGuard::enter(
                                crate::render::allocation_probe::AllocationPhase::Encode,
                            );
                        let (png, pfm) = encode_portable_volume_transport(
                            &attachments,
                            wants_depth,
                            image_codec,
                        )?;
                        let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
                        return Ok(VolumeRenderFrame {
                            png,
                            mime_type: image_codec.mime_type(),
                            codec: image_codec,
                            ray_distance_pfm: pfm,
                            backend: RenderBackendIdentity::PalaceVulkan,
                            convergence,
                            native_timings: Some(native_timings),
                            portable_gpu_ms: palace_worker_ms,
                            attachment_ms,
                            overlay_ms,
                            encode_ms,
                            annotation_projection_ms,
                            cache: Default::default(),
                            portable_phases: Default::default(),
                        });
                    }
                    if !read_depth {
                        finish_composition(&composition, &mut executed_composition).map_err(
                            |error| {
                                format!("native backend omitted required composition: {error:?}")
                            },
                        )?;
                        let attachment_ms = attachment_started.elapsed().as_secs_f64() * 1_000.0;
                        drop(presentation_allocation_phase);
                        let encode_started = Instant::now();
                        let _encode_allocation_phase =
                            crate::render::allocation_probe::AllocationPhaseGuard::enter(
                                crate::render::allocation_probe::AllocationPhase::Encode,
                            );
                        let (png, pfm) = encode_palace_volume_transport(
                            &native.attachments,
                            false,
                            image_codec,
                        )?;
                        let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
                        return Ok(VolumeRenderFrame {
                            png,
                            mime_type: image_codec.mime_type(),
                            codec: image_codec,
                            ray_distance_pfm: pfm,
                            backend: RenderBackendIdentity::PalaceVulkan,
                            convergence,
                            native_timings: Some(native_timings),
                            portable_gpu_ms: palace_worker_ms,
                            attachment_ms,
                            overlay_ms: 0.0,
                            encode_ms,
                            annotation_projection_ms,
                            cache: Default::default(),
                            portable_phases: Default::default(),
                        });
                    }
                    drop(presentation_allocation_phase);
                    eprintln!(
                        "Palace native route returned no depth attachment for {}",
                        root.display()
                    );
                }
                Err(error) if native_summary.len() <= 4 => eprintln!(
                    "Palace native route declined {} after capability admission: {error} \
                     (channels: window, opacity, opacity reference scale, displaced: {native_summary:?})",
                    root.display()
                ),
                Err(error) => eprintln!(
                    "Palace native route declined {} after capability admission: {error} \
                     ({} channels, {} displaced)",
                    root.display(),
                    native_summary.len(),
                    native_summary.iter().filter(|channel| channel.3).count()
                ),
            }
        }
        #[cfg(not(feature = "renderer-portable"))]
        return Err(
            "portable server renderer is not installed in this server build and the native route did not admit the scene"
                .into(),
        );
        #[cfg(feature = "renderer-portable")]
        {
            let chunks_before = session.chunk_cache_stats();
            let pages_before = session.page_cache_stats();
            let portable_gpu_before = session.portable_gpu_total_ms();
            let portable_phases_before = session.portable_host_phase_totals();
            let portable_started = Instant::now();
            let portable_result = {
                let _allocation_phase =
                    crate::render::allocation_probe::AllocationPhaseGuard::enter(
                        crate::render::allocation_probe::AllocationPhase::Renderer,
                    );
                execute_portable_render_plan_with_extensions(
                    session,
                    request,
                    markers,
                    &render_plan,
                    extensions,
                )
            };
            match portable_result {
                Ok((plan, executed_frame)) => {
                    if executed_frame.execution.backend != plan.backend {
                        return Err(format!(
                            "renderer receipt backend {} differs from admitted {}",
                            executed_frame.execution.backend.name(),
                            plan.backend.name()
                        )
                        .into());
                    }
                    let route = executed_frame.renderer;
                    let mut executed_composition = executed_frame.backend_composition;
                    let composition = plan.composition_for(&executed_composition);
                    let route_ms = portable_started.elapsed().as_secs_f64() * 1_000.0;
                    let portable_gpu_ms =
                        (session.portable_gpu_total_ms() - portable_gpu_before).max(0.0);
                    let portable_phases_after = session.portable_host_phase_totals();
                    let portable_phases = PortablePhaseTelemetry {
                        pack_ms: (portable_phases_after.pack_ms - portable_phases_before.pack_ms)
                            .max(0.0),
                        prepare_ms: (portable_phases_after.prepare_ms
                            - portable_phases_before.prepare_ms)
                            .max(0.0),
                        submit_wait_ms: (portable_phases_after.submit_wait_ms
                            - portable_phases_before.submit_wait_ms)
                            .max(0.0),
                        decode_ms: (portable_phases_after.decode_ms
                            - portable_phases_before.decode_ms)
                            .max(0.0),
                        passes: portable_phases_after
                            .passes
                            .saturating_sub(portable_phases_before.passes),
                    };
                    let chunks_after = session.chunk_cache_stats();
                    let pages_after = session.page_cache_stats();
                    let cache = RenderCacheTelemetry {
                        chunk_hits: chunks_after.0.saturating_sub(chunks_before.0),
                        chunk_misses: chunks_after.1.saturating_sub(chunks_before.1),
                        page_hits: pages_after.0.saturating_sub(pages_before.0),
                        page_misses: pages_after.1.saturating_sub(pages_before.1),
                    };
                    let backend = match route {
                        RouteRenderer::Demand => RenderBackendIdentity::PortableDemand,
                        RouteRenderer::Palace => RenderBackendIdentity::PortablePalace,
                        RouteRenderer::Native => RenderBackendIdentity::PortableNative,
                    };
                    let overlay_started = Instant::now();
                    let presentation_allocation_phase =
                        crate::render::allocation_probe::AllocationPhaseGuard::enter(
                            crate::render::allocation_probe::AllocationPhase::Presentation,
                        );
                    let composite_annotations = !executed_composition
                        .is_consumed(CompositionSemantic::ProjectedAnnotations)
                        || !executed_composition.is_consumed(CompositionSemantic::WorldAnnotations);
                    let attachments = composite_scene_overlays(
                        session,
                        request,
                        executed_frame.attachments,
                        markers,
                        composite_annotations,
                        executed_frame.physical_surfaces_are_integrated,
                    )?;
                    finish_composition(&composition, &mut executed_composition).map_err(
                        |error| format!("portable composition contract failed: {error:?}"),
                    )?;
                    stage.release();
                    let overlay_ms = overlay_started.elapsed().as_secs_f64() * 1_000.0;
                    drop(presentation_allocation_phase);
                    let encode_started = Instant::now();
                    let _encode_allocation_phase =
                        crate::render::allocation_probe::AllocationPhaseGuard::enter(
                            crate::render::allocation_probe::AllocationPhase::Encode,
                        );
                    let (png, pfm) =
                        encode_portable_volume_transport(&attachments, wants_depth, image_codec)?;
                    let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
                    return Ok(VolumeRenderFrame {
                        png,
                        mime_type: image_codec.mime_type(),
                        codec: image_codec,
                        ray_distance_pfm: pfm,
                        backend,
                        convergence: FrameConvergence::Final,
                        native_timings: None,
                        portable_gpu_ms,
                        attachment_ms: route_ms,
                        overlay_ms,
                        encode_ms,
                        annotation_projection_ms: 0.0,
                        cache,
                        portable_phases,
                    });
                }
                // The store's chunks defeat every route, Vulkan included: report it, do not try.
                Err(portable_error)
                    if portable_error.kind() == PortableRenderFailureKind::Unrenderable
                        || newvolim_portable::comparison_slice::needs_common_frame(session) =>
                {
                    return Err(FrameRenderFailure::new(
                        FrameRenderFailureKind::Unrenderable,
                        portable_error.to_string(),
                    ));
                }
                Err(portable_error) => {
                    // A root-only Vulkan retry cannot preserve the selected source channel, LUT,
                    // transfer function, transforms or overlays. Returning the route failure is
                    // preferable to a plausible-looking but scientifically different frame.
                    return Err(format!(
                        "{portable_error} (no semantics-preserving fallback was admitted)"
                    )
                    .into());
                }
            }
        }
    }
    #[cfg(not(feature = "renderer-native"))]
    {
        let _ = (
            palace_native,
            root,
            size,
            controls,
            wants_depth,
            image_codec,
            stage,
        );
        Err("native Palace renderer is not installed in this server build".into())
    }
    #[cfg(feature = "renderer-native")]
    {
        let attachments = render_palace_native(palace_native, root, size, controls)?;
        stage.release();
        let (png, pfm) = encode_palace_volume_transport(&attachments, wants_depth, image_codec)?;
        Ok(VolumeRenderFrame {
            png,
            mime_type: image_codec.mime_type(),
            codec: image_codec,
            ray_distance_pfm: pfm,
            backend: RenderBackendIdentity::VulkanFallback,
            convergence: FrameConvergence::Final,
            native_timings: None,
            portable_gpu_ms: 0.0,
            attachment_ms: 0.0,
            overlay_ms: 0.0,
            encode_ms: 0.0,
            annotation_projection_ms: 0.0,
            cache: Default::default(),
            portable_phases: Default::default(),
        })
    }
}

#[cfg(feature = "renderer-native")]
fn render_palace_native(
    service: Option<&PalaceNativeService>,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
) -> Result<palace_png::FrameAttachments, String> {
    match service {
        Some(service) => service
            .render(
                std::sync::Arc::new(root.to_path_buf()),
                size,
                controls,
                std::sync::Arc::from([]),
                Vec::new(),
                None,
                Vec::new(),
                Vec::new(),
                None,
                ProgressiveFramePolicy::default(),
            )
            .map(|result| result.attachments),
        None => render_local_zarr_with_camera_attachments(root, size, controls)
            .map_err(|error| error.to_string()),
    }
}
