//! Render request and presentation orchestration for the active session.
mod binary_admission;
mod binary_presentation;
mod browser_execution;
mod browser_failure;
mod clipboard_controller;
mod frame_socket_controller;
mod interaction_policy;
mod scene_mutation_transport;
mod scene_request;
mod settings_controller;

use binary_admission::BinaryFrameAdmission;
use binary_presentation::{
    server_frame_status, BinaryFramePresenter, BinaryPresentationPort, BinaryPresentationRequest,
};
use browser_execution::BrowserFrameExecution;
use browser_failure::{BrowserRenderFailure, BrowserRenderFailureKind};
use clipboard_controller::{ClipboardWrite, ViewClipboardController};
use frame_socket_controller::{FrameSocketController, FrameSocketPresentationPort};
use interaction_policy::VolumeInteractionPolicy;
use scene_mutation_transport::SceneMutationTransport;
use settings_controller::{SceneSettingsController, SceneSettingsPresentationPort};
use std::collections::HashSet;
use std::sync::Arc;

use super::Session;
use crate::app::core::camera::Camera;
use crate::app::core::render_identity::{
    VolumeChannelProfileKey, VolumeLayerProfileId, VolumePresentationKey, VolumeProfileKey,
    VolumeRenderingMode,
};
use crate::app::core::render_policy::{
    interaction_settle_delay_ms, scaled_preview_size, MIN_VOLUME_ZOOM, VOLUME_FRAME_ENVELOPE_BYTES,
};
use crate::app::features::annotations::placement::effective_placement;
use crate::app::features::measurements::object_ui_state::selected_object_id;
use crate::app::services::browser_clipboard::ClipboardViewPosition;
use crate::app::services::browser_geometry::physical_size;
use crate::app::services::render_store::{
    should_present_server_volume_frame, RenderCommand, VolumeFrameDisposition, VolumeRequestStart,
    VolumeTransportKey, VolumeTransportMessageKind, VolumeTransportObservation,
};
use crate::dataset_workspace::DatasetCommand;
use crate::measurement_gate::ObjectDisplayMode;
use crate::plane_mapping::normalized_focus_xyz;
use crate::scene_requests::{SceneMutation, SceneMutationTicket};
use crate::ui_capabilities::PaneCapability as PanePreset;
use crate::workspace_presentation::{PaneContent, PaneId, PaneLayout, Renderer, ViewMode};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{BinaryVolumeFrame, OrthogonalPlane as Plane};
use newvolim_protocol::{
    FrameSocketControlReply as SocketReply, GateClause, GateDefinition, ImageChannelDisplayState,
    ImageInstanceDisplayState, ImageInstanceDisplayStateRequest, ObjectOverlayRequest, RangeGate,
    SamMaskCandidate, SamPreviewResponse, SelectedLabel3dRequest,
};
use wasm_bindgen::prelude::*;

impl Session {
    pub(in crate::app) fn refresh_settings(self) {
        SceneSettingsController::refresh(
            self.workspace_requests,
            self.resources.render_contexts(),
            self.shell,
        );
    }
    /// Re-query every visible timed object layer for the current timepoint, in the XY, XZ and
    /// YZ panes, and the 3D markers.
    pub(in crate::app) fn reload_timed_objects(self) {
        let timed = self
            .resources
            .measurements()
            .object_layers()
            .get_untracked()
            .into_iter()
            .filter(|layer| layer.visible && layer.summary.timepoints.is_some())
            .map(|layer| layer.summary.name)
            .collect::<Vec<_>>();
        if timed.is_empty() {
            return;
        }
        for (plane, bounds) in self
            .resources
            .measurements()
            .last_plane_object_bounds()
            .iter()
        {
            if let Some(bounds) = *bounds {
                for name in &timed {
                    self.load_object_layer(name.clone(), bounds, 0, plane);
                }
            }
        }
    }

    pub(in crate::app) fn queue_settings(self) {
        let presentation = SceneSettingsPresentationPort::new(
            move || self.update_busy(),
            move || {
                self.request_volume();
                self.refresh_line_profile();
            },
        );
        SceneSettingsController::queue(
            self.workspace_requests,
            self.resources.render_contexts(),
            self.shell,
            presentation,
        );
    }
    pub(in crate::app) fn open_socket(self) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let port = FrameSocketPresentationPort::new(
            move |reply| self.handle_reply(reply),
            move |frame| self.handle_binary_volume_frame(frame),
            move || {
                self.open_socket();
                self.request_volume();
            },
            move || self.update_busy(),
        );
        let origin = identity.origin.clone();
        if let Err(message) = FrameSocketController::open(
            &origin,
            identity,
            self.workspace_requests,
            self.resources.render(),
            self.shell,
            port,
        ) {
            self.fail(message);
        }
    }
    /// Latency learned for one renderer/scene class must not make an unrelated class inherit its
    /// resolution. In particular, an isosurface and a translucent multi-channel volume have very
    /// different ray costs even when they share the same dataset and camera.
    pub(in crate::app) fn volume_interaction_profile_key(self) -> VolumeProfileKey {
        let scene = self.current_scientific_scene();
        let channels = scene
            .channels
            .into_iter()
            .filter(|channel| channel.enabled && channel.volume_enabled)
            .map(|channel| VolumeChannelProfileKey {
                dataset_id: newvolim_protocol::CanonicalDatasetId::new(channel.dataset_id)
                    .expect("scientific scene channels carry canonical dataset IDs"),
                layer: VolumeLayerProfileId(channel.layer_key),
                source_index: channel.source_index_fallback,
                rendering_mode: VolumeRenderingMode::from_wire(&channel.rendering_mode),
                isosurface: channel.isosurface_value.map(f32::to_bits),
                opacity: channel.opacity.to_bits(),
            })
            .collect::<Vec<_>>();
        self.render_lifecycle.interaction_profile_key(
            channels,
            self.selected_label_overlay_requests().len(),
            self.object_overlay_requests().len(),
            self.instance_overlay_requests().len(),
        )
    }

    /// The 3D object overlays: every visible object layer over the whole dataset extent (the
    /// server decimates above the marker budget), with the layer's colour, size and filters.
    pub(in crate::app) fn object_overlay_requests(self) -> Vec<ObjectOverlayRequest> {
        let shape = self
            .resources
            .workspace()
            .voxel_shape
            .get_untracked()
            .unwrap_or([1; 3]);
        // Objects may sit on the outer voxel faces (or slightly beyond, for physical tables);
        // a margin keeps them in.
        let extent = [
            -1.0,
            shape[0] as f64 + 1.0,
            -1.0,
            shape[1] as f64 + 1.0,
            -1.0,
            shape[2] as f64 + 1.0,
        ];
        let pixel_ratio = window().device_pixel_ratio().max(0.5) as f32;
        let editor = self.resources.measurements().gate_editor().get_untracked();
        let layers = self
            .resources
            .measurements()
            .object_layers()
            .get_untracked();
        let isolated = layers.iter().find_map(|layer| {
            (layer.visible && layer.isolate_selected_3d)
                .then(|| selected_object_id(layer).map(|id| (layer.summary.name.clone(), id)))
                .flatten()
        });
        layers
            .into_iter()
            .filter(|layer| layer.visible)
            .filter(|layer| {
                isolated
                    .as_ref()
                    .is_none_or(|(name, _)| layer.summary.name == *name)
            })
            .map(|layer| {
                let selected_id = isolated
                    .as_ref()
                    .filter(|(name, _)| *name == layer.summary.name)
                    .map(|(_, id)| *id);
                let mut gate = GateDefinition::default();
                for (index, range) in layer.filters.iter().enumerate() {
                    if let (Some([min, max]), Some(column)) =
                        (range, layer.summary.columns.get(index))
                    {
                        gate.all.push(GateClause::Range {
                            range: RangeGate {
                                column: column.name.clone(),
                                min: *min,
                                max: *max,
                            },
                        });
                    }
                }
                if layer.display_mode == ObjectDisplayMode::Gated {
                    if let Some(current) = editor
                        .as_ref()
                        .filter(|editor| editor.object_name == layer.summary.name)
                    {
                        gate.all.extend(current.gate.all.clone());
                    }
                }
                gate.all.extend(layer.gene_category_clause());
                gate.all.extend(layer.marker_category_clause());
                ObjectOverlayRequest {
                    t: layer
                        .summary
                        .timepoints
                        .map(|_| self.resources.workspace().timepoint.get_untracked()),
                    name: layer.summary.name.clone(),
                    color: layer.color,
                    opacity: layer.opacity.clamp(0.0, 1.0) as f32,
                    bounds: extent,
                    size_by: layer.size_by.and_then(|index| u32::try_from(index).ok()),
                    radius_pixels: Some(layer.size as f32 * 0.5 * pixel_ratio),
                    toggled_only: layer.display_mode == ObjectDisplayMode::Toggled,
                    selected_id,
                    gate: (!gate.all.is_empty()).then_some(gate),
                    categorical: layer.categorical && layer.color_by.is_some(),
                    trails: selected_id
                        .is_none()
                        .then(|| {
                            layer.summary.timepoints.and_then(|_| {
                                self.tracking_actions()
                                    .trail_overlay(&layer.summary.name, pixel_ratio)
                            })
                        })
                        .flatten(),
                    color_by: layer.color_by.and_then(|index| u32::try_from(index).ok()),
                    color_range: layer.color_by.and_then(|column| {
                        layer
                            .summary
                            .columns
                            .get(column)
                            .and_then(|metadata| metadata.range)
                    }),
                }
            })
            .flat_map(|request| self.tracking_actions().restrict_overlay(request))
            .collect()
    }

    pub(in crate::app) fn selected_label_overlay_requests(self) -> Vec<SelectedLabel3dRequest> {
        let mut requests = Vec::new();
        for layer in self.resources.features().label_layers().get_untracked() {
            if layer.selected_3d.visible() {
                let selections = layer
                    .selections()
                    .filter(|selected| selected.id != 0)
                    .map(|selected| newvolim_protocol::SelectedLabel3dSelection {
                        id: selected.id,
                        entity: selected.display_entity.clone(),
                        color: layer.selected_3d_color,
                        identity_generation: Session::selection_generation(&layer, selected),
                    })
                    .collect::<Vec<_>>();
                if !selections.is_empty() {
                    requests.push(SelectedLabel3dRequest {
                        name: layer.summary.name.clone(),
                        all: false,
                        selections,
                        color_domain: layer.color_domain.clone(),
                        shaded: layer.selected_3d.shaded(),
                        opacity: 220.0 / 255.0,
                        surface_only: layer.selected_3d.surface_only(),
                        exclude_volume_boundary: layer.selected_3d.excludes_boundary(),
                        t: self.resources.workspace().timepoint.get_untracked(),
                        segment_map_revision: layer
                            .segment_map
                            .as_ref()
                            .map(|status| status.revision),
                    });
                }
            }
            // The selected subset precedes the complete layer so equal-depth voxels retain the
            // selection style while the complete layer fills every other identity.
            if layer.all_3d.visible() {
                requests.push(SelectedLabel3dRequest {
                    name: layer.summary.name.clone(),
                    all: true,
                    selections: Vec::new(),
                    color_domain: layer.color_domain.clone(),
                    shaded: layer.all_3d.shaded(),
                    opacity: layer.opacity as f32,
                    surface_only: layer.all_3d.surface_only(),
                    exclude_volume_boundary: layer.all_3d.excludes_boundary(),
                    t: self.resources.workspace().timepoint.get_untracked(),
                    segment_map_revision: layer.segment_map.as_ref().map(|status| status.revision),
                });
            }
        }
        requests
    }

    pub(in crate::app) fn render_in_browser(self, dataset: String) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let render = self.resources.render();
        if self
            .resources
            .render()
            .transport()
            .browser_request()
            .is_some_and(|(token, key)| {
                self.resources
                    .render()
                    .transport()
                    .lifecycle()
                    .accepts(token, &key)
            })
        {
            self.resources
                .render()
                .apply(crate::app::services::render_store::RenderCommand::BrowserInvalidated);
            return;
        }
        let Some(canvas) = self
            .resources
            .render()
            .nodes()
            .volume_canvas()
            .get_untracked()
        else {
            return;
        };
        let (width, height) = self
            .resources
            .render()
            .nodes()
            .volume_pane()
            .get_untracked()
            .map(|pane| {
                let size = physical_size(&pane);
                if self.resources.render().presentation().preview() {
                    scaled_preview_size(
                        size,
                        self.resources.render().interaction().interactive_scale(),
                    )
                } else {
                    size
                }
            })
            .unwrap_or((256, 256));
        let camera = self.resources.presentation().camera().get_untracked();
        let image_volume_visible = self
            .resources
            .presentation()
            .image_volume_visible()
            .get_untracked();
        let focus_xyz = self
            .resources
            .workspace()
            .voxel_shape
            .get_untracked()
            .map(|shape| normalized_focus_xyz(self.render_lifecycle.effective_focus(), shape));
        let origin = self.identity.origin().get_untracked();
        let presentation_key = self
            .render_lifecycle
            .presentation_key(self.current_scientific_scene());
        let lifecycle_token = render
            .transport()
            .request(presentation_key.clone(), "webgpu");
        render.apply(
            crate::app::services::render_store::RenderCommand::BrowserRequestStarted(
                lifecycle_token,
                presentation_key.clone(),
            ),
        );
        self.update_busy();
        let execution = (|| {
            let workspace = self.resources.workspace();
            let workspace_identity = workspace
                .identity
                .get_untracked()
                .ok_or("browser volume has no active workspace identity")?;
            let tab = self.resources.current_tab();
            let render_client = tab
                .render_client
                .ok_or("dataset tab has no render client identity")?;
            let layers = workspace.layers.get_untracked();
            let scene_layers = self.current_scientific_scene().layers;
            let instance_key = self.instance_overlay_key();
            let instance_markers = self
                .resources
                .placement()
                .display_markers()
                .get_untracked()
                .filter(|(key, _)| *key == instance_key)
                .map(|(_, markers)| markers);
            let measurements = self.resources.measurements();
            Ok::<_, String>(BrowserFrameExecution {
                workspace_requests: self.workspace_requests,
                render,
                measurements,
                shell: self.shell,
                render_stream: newvolim_protocol::RenderStreamId::workspace_volume(
                    workspace_identity.token,
                ),
                render_client,
                tab: tab.id,
                layers,
                timepoint: workspace.timepoint.get_untracked(),
                excluded_channels: workspace
                    .volume_channel_exclusions
                    .get_untracked()
                    .into_iter()
                    .collect(),
                isosurfaces: workspace
                    .volume_channel_isosurfaces
                    .get_untracked()
                    .into_iter()
                    .map(|((layer, channel), value)| (layer, channel, value))
                    .collect(),
                scene_layers,
                object_overlays: self.object_overlay_requests(),
                selected_labels: self.selected_label_overlay_requests(),
                instance_markers,
                presentation_revision: measurements.object_presentation_revision().get_untracked(),
                current_key: std::rc::Rc::new(move || {
                    self.render_lifecycle
                        .presentation_key(self.current_scientific_scene())
                }),
            })
        })();
        spawn_local(async move {
            let canvas: web_sys::HtmlCanvasElement = canvas.clone();
            let outcome = match execution {
                Ok(execution) => {
                    execution
                        .execute(
                            &origin,
                            &dataset,
                            &canvas,
                            width,
                            height,
                            camera,
                            focus_xyz,
                            image_volume_visible,
                            lifecycle_token,
                            presentation_key.clone(),
                            identity.clone(),
                        )
                        .await
                }
                Err(error) => Err(BrowserRenderFailure::execution(error)),
            };
            let owned = render
                .transport()
                .lifecycle()
                .accepts(lifecycle_token, &presentation_key);
            if !owned {
                return;
            }
            render.apply(crate::app::services::render_store::RenderCommand::BrowserRequestFinished);
            if !self.workspace_requests.accepts(&identity) {
                return;
            }
            match outcome {
                Ok(summary) => {
                    render.apply(
                        crate::app::services::render_store::RenderCommand::BrowserRequestPresented(
                            presentation_key.clone(),
                        ),
                    );
                    render.apply(
                        crate::app::services::render_store::RenderCommand::LifecyclePresenting(
                            lifecycle_token,
                            presentation_key.clone(),
                        ),
                    );
                    self.update_busy();
                    self.shell.clear_error();
                    self.shell.status(summary);
                    if render.invalidation().browser_dirty() {
                        self.request_volume();
                    }
                }
                Err(error) if error.kind() == BrowserRenderFailureKind::Unrenderable => {
                    let message = error.message().to_owned();
                    render.apply(
                        crate::app::services::render_store::RenderCommand::BrowserRequestFailed {
                            unrenderable: true,
                            message: message.clone(),
                        },
                    );
                    render.apply(
                        crate::app::services::render_store::RenderCommand::LifecycleFailed(
                            lifecycle_token,
                            presentation_key.clone(),
                            message.clone(),
                        ),
                    );
                    self.update_busy();
                    // The server's frames would fail the same way: show why, do not fall back.
                    self.resources.runtime().apply(
                        crate::app::services::dataset_tab_session::DatasetRuntimeCommand::VolumeAvailabilityChanged(Some(
                            message,
                        )),
                    );
                }
                Err(error) => {
                    let message = error.to_string();
                    self.resources.render().apply(
                        crate::app::services::render_store::RenderCommand::BrowserRequestFailed {
                            unrenderable: false,
                            message: message.clone(),
                        },
                    );
                    self.resources.render().apply(
                        crate::app::services::render_store::RenderCommand::LifecycleFailed(
                            lifecycle_token,
                            presentation_key.clone(),
                            message.clone(),
                        ),
                    );
                    self.update_busy();
                    // No WebGPU, or a failed pass: say so and go back to server frames rather
                    // than leave the 3D pane empty.
                    web_sys::console::error_1(&JsValue::from_str(&message));
                    self.shell.notice(Some(format!(
                        "WebGPU render failed: {message}. Showing server frames."
                    )));
                    self.resources.presentation().apply(
                        crate::app::services::presentation_store::PresentationCommand::RendererSelected(Renderer::Server),
                    );
                    self.request_volume();
                }
            }
        });
    }

    /// Repaint a retained image after remount, requesting new work only if its final camera,
    /// scene or extent differs. Decode ordering preserves monotonic presentation.
    pub(in crate::app) fn repaint_cached_volume_frame(self) {
        // A live server image/decode owns the next presentation only while this mounted canvas
        // already contains useful pixels. A refinement may remain active while the dataset page
        // unmounts; refusing cache replay on the new blank canvas then deadlocks with
        // `request_volume`, which correctly sees an exact reusable final frame and sends nothing.
        // Decode ordering still lets a later live frame supersede this replay monotonically.
        let mounted_frame_is_visible = self
            .resources
            .render()
            .nodes()
            .volume_server_canvas()
            .get_untracked()
            .is_some_and(|canvas| {
                canvas.is_connected()
                    && canvas.get_attribute("data-volume-presented").as_deref() == Some("true")
            });
        if self.active_volume_request_id().is_some() && mounted_frame_is_visible {
            return;
        }
        // Browser rendering owns a different canvas and redraw lifecycle. A server frame may
        // remain cached after changing renderer, but must never be painted over that canvas.
        if self.resources.presentation().renderer().get_untracked() != Renderer::Server {
            return;
        }
        let Some(frame) = self.resources.render().presentation().cached_frame() else {
            return;
        };
        self.present_binary_volume_frame(
            frame.color.clone(),
            frame.codec,
            frame.width,
            frame.height,
            frame.presentation_key.clone(),
            frame.markers,
            None,
            js_sys::Date::now(),
            0.0,
            frame.progress,
            0,
            true,
        );
        // Exact final cached extents are a no-op; previews or resized targets still need work.
        self.request_volume();
    }

    pub(in crate::app) fn present_binary_volume_frame(
        self,
        color: Arc<[u8]>,
        codec: newvolim_protocol::FrameCodec,
        width: u32,
        height: u32,
        presentation_key: VolumePresentationKey,
        markers: Option<(u64, u64)>,
        request_start: Option<VolumeRequestStart>,
        received_ms: f64,
        server_ms: f64,
        progress: newvolim_protocol::FrameProgress,
        transport_bytes: u64,
        retained_replay: bool,
    ) {
        BinaryFramePresenter::present(
            BinaryPresentationRequest {
                color,
                codec,
                width,
                height,
                presentation_key,
                markers,
                request_start,
                received_ms,
                server_ms,
                progress,
                transport_bytes,
                retained_replay,
            },
            self.workspace_requests,
            self.resources.render(),
            self.resources.measurements(),
            self.shell,
            BinaryPresentationPort::new(
                move || {
                    (self.resources.presentation().renderer().get_untracked() == Renderer::Server)
                        .then(|| {
                            self.render_lifecycle
                                .presentation_key(self.current_scientific_scene())
                        })
                },
                move || {
                    self.update_busy();
                    if self.resources.render().invalidation().volume_dirty() {
                        self.request_volume();
                    }
                },
                move || {
                    request_animation_frame(move || {
                        if self.route.page.get_untracked()
                            == crate::workspace_route::WorkspacePage::Dataset
                            && self.identity.dataset().get_untracked().is_some()
                        {
                            self.repaint_cached_volume_frame();
                        }
                    });
                },
            ),
        );
    }

    pub(in crate::app) fn handle_binary_volume_frame(self, mut frame: BinaryVolumeFrame) {
        let received_ms = js_sys::Date::now();
        let transport_bytes = (frame.color.len()
            + frame.depth.as_ref().map_or(0, Vec::len)
            + VOLUME_FRAME_ENVELOPE_BYTES
            + newvolim_protocol::VOLUME_HEADER_BYTES) as u64;
        let Some(admission) = BinaryFrameAdmission::admit(self.resources.render(), &frame) else {
            self.resources
                .render()
                .apply(RenderCommand::FrameTransportObserved(
                    VolumeTransportObservation {
                        key: VolumeTransportKey {
                            kind: VolumeTransportMessageKind::VolumeFrame,
                            codec: frame.codec,
                            progress: frame.progress,
                            disposition: VolumeFrameDisposition::Superseded,
                        },
                        bytes: transport_bytes,
                        received_ms,
                    },
                ));
            return;
        };
        let request_start = admission.request_start;
        let latest_request = admission.latest_request;
        let preview_profile = (frame.progress == newvolim_protocol::FrameProgress::Preview)
            .then(|| self.volume_interaction_profile_key());
        let sample = VolumeInteractionPolicy::observe(
            self.resources.render(),
            &frame,
            request_start.as_ref(),
            received_ms,
            preview_profile,
            self.resources
                .presentation()
                .lossy_interactive_volume()
                .get_untracked(),
        );
        let (render_ms, refinement_ms, queue_ms, server_ms) = (
            sample.render_ms,
            sample.refinement_ms,
            sample.queue_ms,
            sample.server_ms,
        );
        let server_refining =
            latest_request && frame.progress == newvolim_protocol::FrameProgress::Refining;
        if frame.progress == newvolim_protocol::FrameProgress::Final {
            if let Some(start) = request_start.as_ref().filter(|start| !start.interactive) {
                let wall_ms = (received_ms - start.started_ms).max(server_ms).max(0.1);
                self.resources.render().apply(
                    crate::app::services::render_store::RenderCommand::SettledProfileSampled {
                        key: start.profile_key.clone(),
                        wall_ms,
                    },
                );
            }
        }
        if latest_request {
            if let Some(start) = request_start.as_ref() {
                let transition = if server_refining {
                    crate::app::services::render_store::RenderCommand::LifecycleRefining(
                        start.lifecycle_token,
                        start.presentation_key.clone(),
                    )
                } else {
                    crate::app::services::render_store::RenderCommand::LifecyclePresenting(
                        start.lifecycle_token,
                        start.presentation_key.clone(),
                    )
                };
                self.resources.render().apply(transition);
            }
        }
        let presentation_key = self
            .render_lifecycle
            .presentation_key(self.current_scientific_scene());
        let Some(frame_key) = request_start
            .as_ref()
            .map(|start| start.presentation_key.clone())
        else {
            self.update_busy();
            return;
        };
        if !frame_key.same_scene(&presentation_key) {
            self.update_busy();
            if latest_request {
                self.resources
                    .render()
                    .apply(RenderCommand::RequestTrackingFinished);
                self.resources
                    .render()
                    .apply(RenderCommand::VolumeInvalidated);
                self.request_volume();
            }
            return;
        }
        // A background scene/focus update can retire the last requested key without a newer
        // camera already in flight. Recover once at completion of the newest request, never
        // once per obsolete response during an ongoing drag.
        if latest_request && frame_key != presentation_key {
            self.resources
                .render()
                .apply(RenderCommand::VolumeInvalidated);
        }
        // A camera frame remains useful while a newer camera is pending. Keep its actual
        // key so it can never masquerade as completion of the newest camera request.
        let presentation_key = frame_key;
        let markers = frame.objects_shown.zip(frame.objects_total);
        let first_frame_for_key = self
            .resources
            .render()
            .presentation()
            .presented_key()
            .get_untracked()
            .as_ref()
            != Some(&presentation_key);
        let server_total_ms = (render_ms + refinement_ms + queue_ms).max(0.0);
        // An interactive frame which was already on the GPU can arrive after a newer camera was
        // submitted. The server deliberately publishes that completed frame to keep continuous
        // motion alive, and the request-id guard above guarantees it cannot move backwards. Do
        // not let this older frame mark the current presentation key and suppress the newer
        // preview: that caused an abrupt frame-rate cliff exactly when input first exceeded the
        // renderer's service rate. Rate-limited refinement checkpoints of the newest request are shown.
        if should_present_server_volume_frame(frame.progress, first_frame_for_key, latest_request) {
            let status = server_frame_status(
                &frame,
                &sample,
                markers,
                self.resources.render().interaction().telemetry(),
                &self.resources.render().interaction().transport(),
            );
            self.present_binary_volume_frame(
                Arc::from(std::mem::take(&mut frame.color)),
                frame.codec,
                frame.width,
                frame.height,
                presentation_key,
                markers,
                request_start,
                received_ms,
                server_total_ms,
                frame.progress,
                transport_bytes,
                false,
            );
            self.shell.status(status);
        } else {
            self.resources
                .render()
                .apply(RenderCommand::FrameTransportObserved(
                    VolumeTransportObservation {
                        key: VolumeTransportKey {
                            kind: VolumeTransportMessageKind::VolumeFrame,
                            codec: frame.codec,
                            progress: frame.progress,
                            disposition: VolumeFrameDisposition::Discarded,
                        },
                        bytes: transport_bytes,
                        received_ms,
                    },
                ));
        }
        self.update_busy();
    }

    pub(in crate::app) fn handle_reply(self, reply: SocketReply) {
        match reply {
            SocketReply::Channels { layers, .. } => {
                self.resources.workspace().image_layers_loaded(layers)
            }
            SocketReply::Error {
                request_id,
                status,
                message,
                code,
            } => {
                let start = self
                    .resources
                    .render()
                    .transport()
                    .request_start()
                    .filter(|start| {
                        request_id == Some(start.request_id)
                            && self.active_volume_request_id() == Some(start.request_id)
                    });
                if code.as_deref() == Some("superseded") {
                    self.resources
                        .render()
                        .apply(RenderCommand::SupersededFrameObserved);
                    if start.is_none() {
                        return;
                    }
                    // A rejected current request cannot deliver the frame which retires it.
                    // Restore the intended source stack instead of retaining a permanently
                    // busy lifecycle or resending stale numeric layer IDs indefinitely.
                    if self
                        .resources
                        .render()
                        .transport()
                        .source_recovery_attempts()
                        < 2
                    {
                        let snapshot = self.current_viewer_snapshot();
                        self.resources
                            .render()
                            .apply(RenderCommand::VolumeSourcesRejected);
                        self.update_busy();
                        if !self.movie_requests.comparison_pending() {
                            self.reconcile_viewer_snapshot_images(snapshot);
                        }
                        return;
                    }
                }
                let volume = start.is_some();
                if volume {
                    let start = start.as_ref().expect("volume request was matched");
                    self.resources.render().apply(
                        crate::app::services::render_store::RenderCommand::LifecycleFailed(
                            start.lifecycle_token,
                            start.presentation_key.clone(),
                            message.clone(),
                        ),
                    );
                    self.resources.render().apply(
                        crate::app::services::render_store::RenderCommand::RequestTrackingFinished,
                    );
                }
                self.update_busy();
                if code.as_deref() == Some("unrenderable") && volume {
                    self.resources.runtime().apply(
                        crate::app::services::dataset_tab_session::DatasetRuntimeCommand::VolumeAvailabilityChanged(Some(
                            message.clone(),
                        )),
                    );
                    self.fail(message.to_string());
                } else {
                    self.fail(format!("server {status}: {message}"));
                }
            }
        }
    }

    pub(in crate::app) fn show_cached_sam_propagation_slice(self, z: u32) {
        let Some(status) = self.resources.segmentation().propagation().get_untracked() else {
            return;
        };
        let Some((_, _, mask)) = self
            .resources
            .segmentation()
            .propagation_masks()
            .get_untracked()
            .into_iter()
            .find(|(revision, loaded, _)| *revision == status.revision && *loaded == z)
        else {
            return;
        };
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::PreviewChanged(Some(
                SamPreviewResponse {
                    prompt_revision: status.prompt_revision,
                    image_recipe_revision: self
                        .resources
                        .runtime()
                        .tile_generation()
                        .get_untracked(),
                    candidates: vec![SamMaskCandidate {
                        candidate: 0,
                        score: 1.0,
                        mask: Some(mask),
                        boundary: Vec::new(),
                    }],
                    selected_candidate: 0,
                    predictor: "blockflow-sam2.1-video".into(),
                },
            )),
        );
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::CandidateSelected(0),
        );
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::PropagationPreviewSelected(Some(z)),
        );
    }

    pub(in crate::app) fn copy_view_position(self, plane: Option<Plane>) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let position = if let Some(plane) = plane {
            ClipboardViewPosition::TwoD {
                plane,
                focus: self.resources.workspace().pane_camera_untracked(plane),
                zoom: *self
                    .resources
                    .workspace()
                    .zoom_2d
                    .get_untracked()
                    .get(plane),
                timepoint: self.resources.workspace().timepoint.get_untracked(),
            }
        } else {
            let camera = self.resources.presentation().camera().get_untracked();
            ClipboardViewPosition::ThreeD {
                focus: self.render_lifecycle.effective_focus(),
                zoom: camera.zoom,
                orientation: camera.orientation,
                roll_degrees: camera.roll_degrees,
                timepoint: self.resources.workspace().timepoint.get_untracked(),
            }
        };
        spawn_local(async move {
            if !self.workspace_requests.accepts(&identity) {
                return;
            }
            match ViewClipboardController::write(&position).await {
                Ok(method) => {
                    self.shell.status("View position copied");
                    self.shell.clear_error();
                    if matches!(method, ClipboardWrite::Legacy) {
                        if let Some(window) = web_sys::window() {
                            let _ =
                                window.alert_with_message("View position copied to the clipboard.");
                        }
                    }
                }
                Err(message) => {
                    self.fail(format!("Could not copy view position: {message}"));
                    if let Some(window) = web_sys::window() {
                        let _ = window.alert_with_message(
                            "The browser refused clipboard access. Use HTTPS or allow clipboard access and try again.",
                        );
                    }
                }
            }
        });
    }

    pub(in crate::app) fn paste_view_position(self, target_plane: Option<Plane>) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let workspace = self.resources.workspace();
        let presentation = self.resources.presentation();
        spawn_local(async move {
            let Some(position) = (match ViewClipboardController::read().await {
                Ok(position) => position,
                Err(message) => {
                    if self.workspace_requests.accepts(&identity) {
                        self.fail(message);
                    }
                    return;
                }
            }) else {
                return;
            };
            if !self.workspace_requests.accepts(&identity) {
                return;
            }
            match (target_plane, position) {
                (
                    Some(target_plane),
                    ClipboardViewPosition::TwoD {
                        focus,
                        zoom,
                        timepoint,
                        ..
                    },
                ) if focus.iter().all(|value| value.is_finite())
                    && zoom.is_finite()
                    && zoom > 0.0 =>
                {
                    self.set_timepoint(timepoint);
                    workspace
                        .commands()
                        .dispatch(DatasetCommand::PlaneZoomChanged {
                            plane: target_plane,
                            zoom: zoom.max(0.01),
                        });
                    self.set_focus(focus);
                }
                (
                    None,
                    ClipboardViewPosition::ThreeD {
                        focus,
                        zoom,
                        orientation,
                        roll_degrees,
                        timepoint,
                    },
                ) if focus.iter().all(|value| value.is_finite())
                    && zoom.is_finite()
                    && zoom > 0.0
                    && orientation.iter().all(|value| value.is_finite())
                    && roll_degrees.is_finite() =>
                {
                    let norm = orientation
                        .iter()
                        .map(|value| value * value)
                        .sum::<f32>()
                        .sqrt();
                    if norm <= f32::EPSILON {
                        self.fail("Invalid 3D rotation in ROZT view JSON");
                        return;
                    }
                    self.set_timepoint(timepoint);
                    presentation.apply(crate::app::services::presentation_store::PresentationCommand::VolumeFocusChanged(focus));
                    presentation.apply(crate::app::services::presentation_store::PresentationCommand::VolumeCenterLockChanged(
                        false,
                    ));
                    presentation.apply(crate::app::services::presentation_store::PresentationCommand::CameraChanged(Camera {
                        orientation: orientation.map(|value| value / norm),
                        zoom: zoom.max(MIN_VOLUME_ZOOM),
                        roll_degrees: roll_degrees.clamp(-180.0, 180.0),
                    }));
                    self.request_volume();
                }
                (Some(_), ClipboardViewPosition::ThreeD { .. }) => {
                    self.fail("The pasted JSON contains a 3D view position");
                    return;
                }
                (None, ClipboardViewPosition::TwoD { .. }) => {
                    self.fail("The pasted JSON contains a 2D view position");
                    return;
                }
                _ => {
                    self.fail("The pasted view position contains invalid numbers");
                    return;
                }
            }
            self.shell.clear_error();
            self.shell.status("View position pasted");
        });
    }

    pub(in crate::app) fn request_interactive_volume(self) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let render = self.resources.render();
        let generation = render.begin_interactive_preview(js_sys::Date::now());
        // Do not serialize camera updates behind replies. Over a remote connection that inserted
        // one complete network round trip between every frame even though the renderer itself can
        // sustain interactive rates. Pointer events are coalesced per browser paint; the socket
        // and global render queue then discard superseded poses and retain the newest one.
        if !render.presentation().interactive_raf_pending() {
            render.apply(
                crate::app::services::render_store::RenderCommand::InteractiveFrameScheduled,
            );
            let frame_identity = identity.clone();
            request_animation_frame(move || {
                render.apply(
                    crate::app::services::render_store::RenderCommand::InteractiveFrameDispatched,
                );
                if self.workspace_requests.accepts(&frame_identity) {
                    self.request_volume();
                }
            });
        }
        let profile_key = self.volume_interaction_profile_key();
        let settle_ms = self
            .resources
            .render()
            .interaction()
            .profiles()
            .get(&profile_key)
            .and_then(|profile| profile.settled_ms);
        let settle_ms = interaction_settle_delay_ms(settle_ms);
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(settle_ms).await;
            if render.presentation().preview_generation() == generation
                && self.workspace_requests.accepts(&identity)
            {
                render.apply(
                    crate::app::services::render_store::RenderCommand::InteractivePreviewFinished,
                );
                self.request_volume();
            }
        });
    }

    pub(in crate::app) fn relayout(self) {
        request_animation_frame(move || {
            self.shell.layout_changed();
            self.request_volume();
        });
    }

    pub(in crate::app) fn pane_layout(self) -> PaneLayout {
        let preset = self.resources.presentation().pane_preset().get();
        if matches!(
            preset,
            PanePreset::TwoDGate
                | PanePreset::TwoDProfile
                | PanePreset::TwoDLineage
                | PanePreset::TwoDSeries
                | PanePreset::VolumeMovie
                | PanePreset::TwoDMovie
        ) || self.resources.presentation().view_mode().get() == ViewMode::Grid
        {
            let mut layout = preset.layout(
                self.resources.presentation().analysis_split_ratio().get(),
                self.resources.presentation().grid_split_ratio().get(),
            );
            if preset == PanePreset::VolumeReview
                && self.resources.presentation().view_mode().get() == ViewMode::Grid
            {
                crate::workspace_presentation::apply_slot_contents(
                    &mut layout,
                    self.resources.presentation().slot_contents().get(),
                );
            }
            return layout;
        }
        let content = match self.resources.presentation().view_mode().get() {
            ViewMode::Grid => unreachable!(),
            ViewMode::Xy => PaneContent::Slice(Plane::Xy),
            ViewMode::Xz => PaneContent::Slice(Plane::Xz),
            ViewMode::Yz => PaneContent::Slice(Plane::Yz),
            ViewMode::Volume => PaneContent::Volume3D,
        };
        PaneLayout::Leaf {
            id: PaneId(0),
            content,
        }
    }

    pub(in crate::app) fn set_pane_preset(self, preset: PanePreset) {
        self.resources.presentation().apply(
            crate::app::services::presentation_store::PresentationCommand::PaneLayoutSelected(
                preset,
            ),
        );
        match preset {
            PanePreset::VolumeReview | PanePreset::VolumeGate => {
                self.resources.presentation().apply(
                    crate::app::services::presentation_store::PresentationCommand::ViewSelected(
                        ViewMode::Grid,
                    ),
                )
            }
            PanePreset::VolumeMovie => self.resources.presentation().apply(
                crate::app::services::presentation_store::PresentationCommand::ViewSelected(
                    ViewMode::Volume,
                ),
            ),
            PanePreset::TwoDReview
            | PanePreset::TwoDGate
            | PanePreset::TwoDProfile
            | PanePreset::TwoDLineage
            | PanePreset::TwoDSeries => self.resources.presentation().apply(
                crate::app::services::presentation_store::PresentationCommand::ViewSelected(
                    ViewMode::Xy,
                ),
            ),
            PanePreset::TwoDMovie => self.resources.presentation().apply(
                crate::app::services::presentation_store::PresentationCommand::ViewSelected(
                    ViewMode::Xy,
                ),
            ),
        }
        self.relayout();
    }

    pub(in crate::app) fn queue_scene_mutation(self, mutation: SceneMutation) {
        let Some(ticket) = self
            .resources
            .render()
            .invalidation()
            .enqueue_scene_mutation(mutation)
        else {
            self.update_busy();
            return;
        };
        self.execute_scene_mutation(ticket);
    }

    fn execute_scene_mutation(self, ticket: SceneMutationTicket) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let render = self.resources.render();
        let workspace = self.resources.workspace();
        let runtime = self.resources.runtime();
        let placement = self.resources.placement();
        self.execute_scene_mutation_for_owner(
            identity, render, workspace, runtime, placement, ticket,
        );
    }

    fn execute_scene_mutation_for_owner(
        self,
        identity: crate::app::core::workspace_request::WorkspaceRequestIdentity,
        render: crate::app::services::render_store::RenderStore,
        workspace: crate::app::services::dataset_workspace::DatasetWorkspace,
        runtime: crate::app::services::dataset_tab_session::DatasetRuntimeStore,
        placement_store: crate::app::services::placement_store::PlacementDomainStore,
        ticket: SceneMutationTicket,
    ) {
        self.update_busy();
        spawn_local(async move {
            let result = SceneMutationTransport::send(
                &identity.origin,
                &identity.route_name,
                &ticket.mutation,
            )
            .await;
            // The originating coordinator must observe every terminal result. Whether its tab is
            // currently visible controls presentation only, never state-machine cleanup.
            let Some(completion) = render
                .invalidation()
                .complete_scene_mutation(ticket.revision)
            else {
                return;
            };
            let active = self.workspace_requests.accepts(&identity);
            match result {
                Ok(layers) => {
                    if let SceneMutation::Placement {
                        remember_previous: Some((key, placement)),
                        ..
                    } = &ticket.mutation
                    {
                        placement_store.apply(crate::app::services::placement_store::PlacementCommand::RememberPlacement {
                            key: key.clone(),
                            placement: *placement,
                        });
                        placement_store.apply(crate::app::services::placement_store::PlacementCommand::RedoCleared {
                            key: key.clone(),
                        });
                        if let SceneMutation::Placement { layer, .. } = &ticket.mutation {
                            if let Some(moved) = layers.iter().find(|candidate| candidate.layer_id == *layer) {
                                crate::app::services::app_history::record(
                                    crate::app::services::app_history::HistoryFeature::Placement {
                                        key: key.clone(),
                                        instance_id: moved.instance_id.clone(),
                                    },
                                    format!("Place {}", moved.name),
                                );
                            }
                        }
                    }
                    if completion.publish_response {
                        let held = layers
                            .iter()
                            .flat_map(|layer| {
                                layer
                                    .channels
                                    .iter()
                                    .map(move |channel| (layer.layer_id, channel.source_index))
                            })
                            .collect::<HashSet<_>>();
                        workspace.slice_windows_retained(&held);
                        workspace.image_layers_loaded(layers);
                        runtime.apply(
                            crate::app::services::dataset_tab_session::DatasetRuntimeCommand::VolumeAvailabilityChanged(None),
                        );
                        runtime.apply(crate::app::services::dataset_tab_session::DatasetRuntimeCommand::TilesInvalidated);
                        if active {
                            self.refresh_peer_annotations();
                            self.shell.status(ticket.mutation.success_status());
                        }
                    }
                    if active {
                        self.shell.clear_error();
                    }
                }
                Err(message) if active => {
                    self.fail(message);
                    // The server may have applied the failed-to-decode response. Recover after
                    // all already-ordered later edits have drained rather than racing them.
                    if completion.next.is_none() {
                        self.refresh_layers();
                    }
                }
                Err(_) => {}
            }
            self.update_busy();
            if let Some(next) = completion.next {
                self.execute_scene_mutation_for_owner(
                    identity,
                    render,
                    workspace,
                    runtime,
                    placement_store,
                    next,
                );
                return;
            }
            if render.invalidation().channel_tile_dirty() {
                render.apply(
                    crate::app::services::render_store::RenderCommand::ChannelTilesSynchronized,
                );
                runtime.apply(crate::app::services::dataset_tab_session::DatasetRuntimeCommand::TilesInvalidated);
                if active {
                    self.sam_actions().queue_sam_work_area_save();
                }
            }
            if active {
                self.request_volume();
            }
        });
    }

    /// Commit a complete image recipe after restoring a bookmark/shared view. Sending one
    /// identity-keyed transaction avoids transient fifth-channel failures and prevents the
    /// browser's cards from getting ahead of the session used by tiles and server frames.
    pub(in crate::app) fn sync_image_display_state(self) {
        let request = ImageInstanceDisplayStateRequest {
            instances: self
                .resources
                .workspace()
                .layers
                .get_untracked()
                .into_iter()
                .map(|layer| {
                    let pose = effective_placement(&layer);
                    ImageInstanceDisplayState {
                        instance_id: layer.instance_id,
                        visible: layer.visible,
                        translation_xyz: layer.transform.translation,
                        channels: layer
                            .channels
                            .into_iter()
                            .map(|channel| ImageChannelDisplayState {
                                source_index: channel.source_index,
                                enabled: channel.enabled,
                                color_srgb: channel.color_srgb,
                                window: [channel.window_start, channel.window_end],
                                opacity: channel.opacity,
                                inverted: channel.inverted,
                            })
                            .collect(),
                        placement: Some(pose),
                    }
                })
                .collect(),
        };
        self.shell.status("Applying image display state…");
        self.queue_scene_mutation(SceneMutation::CompleteState(request));
    }
}
