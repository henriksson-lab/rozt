use super::{
    super::{requests::WorkspaceRequestController, shell_controller::SessionShellController},
    interaction_policy::FrameTimingSample,
};
use crate::app::core::{browser_error::js_error, render_identity::VolumePresentationKey};
use crate::app::services::{
    measurement_store::{MeasurementCommand, MeasurementDomainStore},
    render_store::{
        CachedVolumeFrame, RenderCommand, RenderStore, VolumeFrameDisposition,
        VolumeFramePresentation, VolumeInteractionTelemetry, VolumeRequestStart,
        VolumeTransportKey, VolumeTransportMessageKind, VolumeTransportObservation,
        VolumeTransportTelemetry,
    },
};
use leptos::{prelude::*, task::spawn_local};
use std::{rc::Rc, sync::Arc};
use wasm_bindgen::prelude::*;

#[derive(Clone)]
pub(super) struct BinaryPresentationPort {
    current_key: Rc<dyn Fn() -> Option<VolumePresentationKey>>,
    completed: Rc<dyn Fn()>,
    canvas_pending: Rc<dyn Fn()>,
}

impl BinaryPresentationPort {
    pub(super) fn new(
        current_key: impl Fn() -> Option<VolumePresentationKey> + 'static,
        completed: impl Fn() + 'static,
        canvas_pending: impl Fn() + 'static,
    ) -> Self {
        Self {
            current_key: Rc::new(current_key),
            completed: Rc::new(completed),
            canvas_pending: Rc::new(canvas_pending),
        }
    }
}

pub(super) struct BinaryPresentationRequest {
    pub(super) color: Arc<[u8]>,
    pub(super) codec: newvolim_protocol::FrameCodec,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) presentation_key: VolumePresentationKey,
    pub(super) markers: Option<(u64, u64)>,
    pub(super) request_start: Option<VolumeRequestStart>,
    pub(super) received_ms: f64,
    pub(super) server_ms: f64,
    pub(super) progress: newvolim_protocol::FrameProgress,
    pub(super) transport_bytes: u64,
    /// A retained frame belongs to the current presentation key, not to a live request owner.
    /// It may be replayed while a remounted tab is still publishing its request authority.
    pub(super) retained_replay: bool,
}

/// Owns encoded-frame decode, monotonic canvas presentation, cache installation and presentation
/// telemetry. The renderer store remains the generation authority; this owner never holds Session.
pub(super) struct BinaryFramePresenter;

impl BinaryFramePresenter {
    pub(super) fn present(
        request: BinaryPresentationRequest,
        requests: WorkspaceRequestController,
        render: RenderStore,
        measurements: MeasurementDomainStore,
        shell: SessionShellController,
        port: BinaryPresentationPort,
    ) {
        let identity = requests.identity();
        if identity.is_none() && !request.retained_replay {
            return;
        }
        let generation = render.presentation().begin_decode();
        let socket_authority = request.request_start.as_ref().map(|_| {
            (
                render.transport().generation(),
                render.transport().wire_scene_revision(),
            )
        });
        let frame = CachedVolumeFrame {
            color: request.color,
            codec: request.codec,
            width: request.width,
            height: request.height,
            presentation_key: request.presentation_key,
            markers: request.markers,
            progress: request.progress,
        };
        spawn_local(async move {
            let encoded = js_sys::Uint8Array::from(frame.color.as_ref());
            let parts = js_sys::Array::new();
            parts.push(&encoded.buffer());
            let options = web_sys::BlobPropertyBag::new();
            options.set_type(frame.codec.mime_type());
            let decode_started_ms = js_sys::Date::now();
            let result = async {
                let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &options)
                    .map_err(js_error)?;
                let bitmap = wasm_bindgen_futures::JsFuture::from(
                    window()
                        .create_image_bitmap_with_blob(&blob)
                        .map_err(js_error)?,
                )
                .await
                .map_err(js_error)?
                .dyn_into::<web_sys::ImageBitmap>()
                .map_err(js_error)?;
                if bitmap.width() != frame.width || bitmap.height() != frame.height {
                    let actual = (bitmap.width(), bitmap.height());
                    bitmap.close();
                    return Err(format!(
                        "decoded volume frame is {}×{} but its envelope declares {}×{}",
                        actual.0, actual.1, frame.width, frame.height
                    ));
                }
                let decoded_ms = js_sys::Date::now();
                if identity
                    .as_ref()
                    .is_some_and(|identity| !requests.accepts(identity))
                    || socket_authority.is_some_and(|authority| {
                        authority
                            != (
                                render.transport().generation(),
                                render.transport().wire_scene_revision(),
                            )
                    })
                    || !(port.current_key)().as_ref().is_some_and(|key| {
                        if request.retained_replay {
                            key.scene.same_source(&frame.presentation_key.scene)
                        } else {
                            key.same_scene(&frame.presentation_key)
                        }
                    })
                    || request
                        .request_start
                        .as_ref()
                        .is_some_and(|start| start.owner_token.cancelled())
                {
                    bitmap.close();
                    return Ok::<VolumeFramePresentation, String>(
                        VolumeFramePresentation::Superseded,
                    );
                }
                // Decode completion is monotonic, not latest-start-wins: a newer decode
                // starting must not starve a completed useful frame during continuous motion.
                if !render.presentation().accept_decode(generation) {
                    bitmap.close();
                    return Ok(VolumeFramePresentation::Superseded);
                }
                let Some(canvas) = render.nodes().volume_server_canvas().get_untracked() else {
                    bitmap.close();
                    return Ok(VolumeFramePresentation::CanvasPending);
                };
                if !canvas.is_connected()
                    || canvas.client_width() <= 1
                    || canvas.client_height() <= 1
                {
                    bitmap.close();
                    return Ok(VolumeFramePresentation::CanvasPending);
                }
                let context = canvas
                    .get_context("2d")
                    .map_err(js_error)?
                    .ok_or("server volume canvas has no 2D context")?
                    .dyn_into::<web_sys::CanvasRenderingContext2d>()
                    .map_err(|error| js_error(error.into()))?;
                if canvas.width() != frame.width {
                    canvas.set_width(frame.width);
                }
                if canvas.height() != frame.height {
                    canvas.set_height(frame.height);
                }
                let draw_started_ms = js_sys::Date::now();
                // Each attachment is a complete RGBA frame, not another translucent layer.
                // Preserve the canvas allocation while replacing transparent pixels as well.
                context
                    .set_global_composite_operation("copy")
                    .map_err(js_error)?;
                context
                    .draw_image_with_image_bitmap(&bitmap, 0.0, 0.0)
                    .map_err(js_error)?;
                bitmap.close();
                if canvas.get_attribute("data-volume-presented").as_deref() != Some("true") {
                    canvas
                        .set_attribute("data-volume-presented", "true")
                        .map_err(js_error)?;
                }
                Ok(VolumeFramePresentation::Drawn {
                    decode_ms: (decoded_ms - decode_started_ms).max(0.0),
                    draw_ms: (js_sys::Date::now() - draw_started_ms).max(0.0),
                })
            }
            .await;
            match result {
                Ok(VolumeFramePresentation::Drawn { decode_ms, draw_ms }) => {
                    if request.transport_bytes > 0 {
                        render.apply(RenderCommand::FrameTransportObserved(
                            VolumeTransportObservation {
                                key: VolumeTransportKey {
                                    kind: VolumeTransportMessageKind::VolumeFrame,
                                    codec: frame.codec,
                                    progress: request.progress,
                                    disposition: VolumeFrameDisposition::Presented,
                                },
                                bytes: request.transport_bytes,
                                received_ms: request.received_ms,
                            },
                        ));
                    }
                    render.apply(RenderCommand::PresentedKeyChanged(Some(
                        frame.presentation_key.clone(),
                    )));
                    measurements.apply(MeasurementCommand::ObjectMarkerStatsUpdated(frame.markers));
                    render.apply(RenderCommand::CachedFrameChanged(Some(frame.clone())));
                    if identity
                        .as_ref()
                        .is_some_and(|identity| !requests.accepts(identity))
                    {
                        return;
                    }
                    shell.clear_error();
                    let presented_ms = js_sys::Date::now();
                    let present_fps = render
                        .interaction()
                        .last_presented_ms()
                        .map(|previous| 1_000.0 / (presented_ms - previous).max(1.0));
                    render.apply(RenderCommand::FramePresentedAt(presented_ms));
                    let (visible_ms, delivery_ms) = request
                        .request_start
                        .as_ref()
                        .map(|start| {
                            (
                                (presented_ms - start.input_started_ms).max(0.0),
                                (request.received_ms - start.started_ms - request.server_ms)
                                    .max(0.0),
                            )
                        })
                        .unwrap_or((decode_ms + draw_ms, 0.0));
                    let fps = present_fps
                        .map(|fps| format!("; presented {fps:.0} fps"))
                        .unwrap_or_default();
                    let superseded = render.interaction().superseded_frames();
                    let superseded = (superseded > 0)
                        .then(|| format!("; {superseded} superseded"))
                        .unwrap_or_default();
                    shell.update_status(|status| {
                        *status = format!(
                            "{status}; visible {visible_ms:.0} ms (delivery {delivery_ms:.0}, decode {decode_ms:.1}, draw {draw_ms:.1}){fps}{superseded}"
                        );
                    });
                }
                Ok(VolumeFramePresentation::Superseded) => {
                    render.apply(RenderCommand::SupersededFrameObserved);
                    if request.transport_bytes > 0 {
                        render.apply(RenderCommand::FrameTransportObserved(
                            VolumeTransportObservation {
                                key: VolumeTransportKey {
                                    kind: VolumeTransportMessageKind::VolumeFrame,
                                    codec: frame.codec,
                                    progress: request.progress,
                                    disposition: VolumeFrameDisposition::Superseded,
                                },
                                bytes: request.transport_bytes,
                                received_ms: request.received_ms,
                            },
                        ));
                    }
                }
                Ok(VolumeFramePresentation::CanvasPending) => {
                    if request.transport_bytes > 0 {
                        render.apply(RenderCommand::FrameTransportObserved(
                            VolumeTransportObservation {
                                key: VolumeTransportKey {
                                    kind: VolumeTransportMessageKind::VolumeFrame,
                                    codec: frame.codec,
                                    progress: request.progress,
                                    disposition: VolumeFrameDisposition::Cached,
                                },
                                bytes: request.transport_bytes,
                                received_ms: request.received_ms,
                            },
                        ));
                    }
                    render.apply(RenderCommand::CachedFrameChanged(Some(frame)));
                    // Canvas mounting and image decode are independent. A remount can decode one
                    // frame before layout gives the new canvas a usable extent; retaining it is
                    // necessary but insufficient because no scientific signal is obliged to
                    // change afterwards. The application port schedules bounded-by-page-lifetime
                    // replay until the presentation target is usable.
                    (port.canvas_pending)();
                }
                Err(error)
                    if identity
                        .as_ref()
                        .is_some_and(|identity| requests.accepts(identity))
                        || request.retained_replay =>
                {
                    if request.transport_bytes > 0 {
                        render.apply(RenderCommand::FrameTransportObserved(
                            VolumeTransportObservation {
                                key: VolumeTransportKey {
                                    kind: VolumeTransportMessageKind::VolumeFrame,
                                    codec: frame.codec,
                                    progress: request.progress,
                                    disposition: VolumeFrameDisposition::Discarded,
                                },
                                bytes: request.transport_bytes,
                                received_ms: request.received_ms,
                            },
                        ));
                    }
                    shell.fail(format!("server frame presentation failed: {error}"))
                }
                Err(_) => {
                    if request.transport_bytes > 0 {
                        render.apply(RenderCommand::FrameTransportObserved(
                            VolumeTransportObservation {
                                key: VolumeTransportKey {
                                    kind: VolumeTransportMessageKind::VolumeFrame,
                                    codec: frame.codec,
                                    progress: request.progress,
                                    disposition: VolumeFrameDisposition::Superseded,
                                },
                                bytes: request.transport_bytes,
                                received_ms: request.received_ms,
                            },
                        ));
                    }
                }
            }
            if (identity
                .as_ref()
                .is_some_and(|identity| requests.accepts(identity))
                || request.retained_replay)
                && render.finish_frame_decode(request.request_start.as_ref(), request.progress)
            {
                (port.completed)();
            }
        });
    }
}

pub(super) fn server_frame_status(
    frame: &newvolim_protocol::BinaryVolumeFrame,
    timing: &FrameTimingSample,
    markers: Option<(u64, u64)>,
    interaction: Option<VolumeInteractionTelemetry>,
    aggregate: &VolumeTransportTelemetry,
) -> String {
    let timings = frame.timings;
    let transport_bytes = frame.color.len()
        + frame.depth.as_ref().map_or(0, Vec::len)
        + newvolim_protocol::VOLUME_HEADER_BYTES;
    let codec = match frame.codec {
        newvolim_protocol::FrameCodec::Png => "PNG",
        newvolim_protocol::FrameCodec::LosslessWebp => "lossless WebP",
        newvolim_protocol::FrameCodec::LossyWebp => "lossy WebP",
    };
    let interaction = interaction
        .map(|value| {
            let codec = match value.codec {
                newvolim_protocol::FrameCodec::Png => "PNG",
                newvolim_protocol::FrameCodec::LosslessWebp => "lossless WebP",
                newvolim_protocol::FrameCodec::LossyWebp => "lossy WebP",
            };
            format!(
                "; interaction {:.0} ms ({:.0} fps) at {:.0}% · server {:.0} ms, delivery {:.0} ms, encode {:.0} ms, {:.1} Mbps, {:.2} MB {codec}",
                value.wall_ms,
                1_000.0 / value.wall_ms.max(1.0),
                value.scale * 100.0,
                value.server_ms,
                value.delivery_ms,
                value.encode_ms,
                value.throughput_mbps,
                value.wire_bytes as f64 / 1_000_000.0,
            )
        })
        .unwrap_or_default();
    let cache = frame.cache;
    let aggregate = (aggregate.total_bytes > 0)
        .then(|| {
            format!(
                "; session transport {:.1} MB at {:.1} Mbps",
                aggregate.total_bytes as f64 / 1_000_000.0,
                aggregate.effective_mbps()
            )
        })
        .unwrap_or_default();
    format!(
        "Server volume {} via {} ({}) in {:.0} ms{}{}{}{}{}{}{}{}",
        match frame.progress {
            newvolim_protocol::FrameProgress::Preview => "preview",
            newvolim_protocol::FrameProgress::Refining => "preview; refining",
            newvolim_protocol::FrameProgress::Final => "final",
        },
        frame.renderer.as_str(),
        codec,
        timing.render_ms + timing.refinement_ms,
        markers
            .map(|(shown, total)| if shown < total {
                format!("; {shown} of {total} detections (sampled)")
            } else {
                format!("; {shown} detections")
            })
            .unwrap_or_default(),
        (frame.portable_passes > 0)
            .then(|| format!(
                "; portable {} pass{}: pack {:.0} ms, prepare {:.0} ms, submit/wait {:.0} ms, decode {:.0} ms",
                frame.portable_passes,
                if frame.portable_passes == 1 { "" } else { "es" },
                timings.portable_pack_ms,
                timings.portable_prepare_ms,
                timings.portable_submit_wait_ms,
                timings.portable_decode_ms,
            ))
            .unwrap_or_default(),
        (timing.queue_ms >= 1.0)
            .then(|| format!("; queued {:.0} ms", timing.queue_ms))
            .unwrap_or_default(),
        (timings.gpu_ms
            + timings.resolve_ms
            + timings.source_ms
            + timings.frame_graph_ms
            + timings.annotation_projection_ms
            + timings.route_ms
            + timings.overlay_ms
            + timings.encode_ms
            >= 1.0)
            .then(|| format!(
                "; prepare {:.0} ms, annotation projection {:.0} ms, GPU {:.0} ms, source {:.0} ms, graph {:.0} ms, route {:.0} ms, resolve/readback {:.0} ms, overlays {:.0} ms, encode {:.0} ms",
                timings.scene_prepare_ms,
                timings.annotation_projection_ms,
                timings.gpu_ms,
                timings.source_ms,
                timings.frame_graph_ms,
                timings.route_ms,
                timings.resolve_ms,
                timings.overlay_ms,
                timings.encode_ms,
            ))
            .unwrap_or_default(),
        (cache.chunk_hits + cache.chunk_misses + cache.page_hits + cache.page_misses > 0)
            .then(|| format!(
                "; cache chunks {} hit/{} miss, pages {} hit/{} miss",
                cache.chunk_hits, cache.chunk_misses, cache.page_hits, cache.page_misses,
            ))
            .unwrap_or_default(),
        (frame.refinement_passes > 0)
            .then(|| format!(
                "; {} hidden GPU refinement pass{} in {:.0} ms + {:.0} ms presentation; {:.1} MB wire",
                frame.refinement_passes,
                if frame.refinement_passes == 1 { "" } else { "es" },
                timing.refinement_ms,
                timing.render_ms,
                transport_bytes as f64 / 1_000_000.0,
            ))
            .unwrap_or_default(),
        interaction,
        aggregate,
    )
}
