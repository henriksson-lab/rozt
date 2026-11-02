//! Render request and presentation orchestration for the active session.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use super::Session;
use crate::app::core::browser_error::js_error;
use crate::app::core::camera::Camera;
use crate::app::core::render_identity::{
    VolumeChannelProfileKey, VolumeLayerProfileId, VolumePresentationKey, VolumeProfileKey,
    VolumeRenderingMode,
};
use crate::app::core::render_policy::{
    interaction_settle_delay_ms, scaled_preview_size, INTERACTION_SCALE_RANGE,
    INTERACTION_TARGET_MS, MIN_VOLUME_ZOOM,
};
use crate::app::core::workspace_request::WorkspaceRequestIdentity;
use crate::app::features::annotations::placement::effective_placement;
use crate::app::features::measurements::object_ui_state::selected_object_id;
use crate::app::services::browser_clipboard::{
    read_view_position_text, write_browser_clipboard, write_legacy_browser_clipboard,
    ClipboardViewPosition,
};
use crate::app::services::browser_geometry::physical_size;
use crate::app::services::browser_gpu::{
    dispatch_on_gpu, install_shader, projected_annotations_from_words, scene_webgpu_present,
};
use crate::app::services::chunk_transport::fetch_chunks;
use crate::app::services::http_client::{
    delete_route, get_route, get_route_bytes, post_route, put_route,
};
use crate::app::services::measurement_store::ObjectMarkerCacheKey;
use crate::app::services::render_store::{
    should_present_server_volume_frame, unrenderable_text, CachedVolumeFrame,
    VolumeFramePresentation, VolumeInteractionProfile, VolumeInteractionTelemetry,
    VolumeRequestStart, CHUNK_CACHE_WORDS,
};
use crate::app::services::socket::Socket;
use crate::dataset_workspace::DatasetCommand;
use crate::lifecycle::{is_unrenderable_message, RequestToken};
use crate::measurement_gate::ObjectDisplayMode;
use crate::plane_mapping::normalized_focus_xyz;
use crate::scene_requests::{SceneMutation, SceneMutationTicket};
use crate::transport::render::frames_socket_url;
use crate::ui_capabilities::PaneCapability as PanePreset;
use crate::workspace_presentation::{PaneContent, PaneId, PaneLayout, Renderer, ViewMode};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{BinaryVolumeFrame, OrthogonalPlane as Plane};
use newvolim_protocol::{
    ChannelEdit, FrameSocketControlReply as SocketReply, GateClause, GateDefinition,
    ImageChannelDisplayState, ImageInstanceDisplayState, ImageInstanceDisplayStateRequest,
    LayerChannelSummary, LayerVisibility, MovieLayerState, ObjectOverlayRequest, RangeGate,
    SamMaskCandidate, SamPreviewResponse, SceneSettings, SelectedLabel3dRequest, TileDisplayRecipe,
};
use wasm_bindgen::prelude::*;

#[allow(clippy::too_many_arguments)]
fn scene_plan_target(
    origin: &str,
    dataset: &str,
    width: u32,
    height: u32,
    zoom: f32,
    orientation: [f32; 4],
    focus_xyz: Option<[f32; 3]>,
    excluded_channels: &[(u64, usize)],
    isosurfaces: &[(u64, usize, f32)],
    levels: Option<&[u32]>,
    recipe: &TileDisplayRecipe,
    authorities: &[newvolim_protocol::LayerSourceAuthority],
    timepoint: u32,
) -> Result<
    (
        crate::transport::core::RouteTarget<newvolim_api_contracts::endpoints::PortablePlan>,
        newvolim_protocol::ScenePlanRequest,
    ),
    String,
> {
    let target =
        crate::transport::core::route_target::<newvolim_api_contracts::endpoints::PortablePlan>(
            origin,
            &newvolim_api_contracts::endpoints::DatasetPath {
                dataset: dataset.to_owned(),
            },
            &newvolim_protocol::NoParameters {},
        )?;
    let body = newvolim_protocol::ScenePlanRequest::new(newvolim_protocol::ScenePlanParameters {
        authorities: authorities.to_vec(),
        recipe: Some(recipe.clone()),
        width,
        height,
        timepoint: Some(timepoint),
        orbit_x: 0,
        orbit_y: 0,
        zoom,
        orientation: Some(orientation),
        focus_xyz,
        levels: levels.map(<[u32]>::to_vec),
        excluded_channels: (!excluded_channels.is_empty()).then(|| excluded_channels.to_vec()),
        isosurfaces: (!isosurfaces.is_empty()).then(|| isosurfaces.to_vec()),
    })?;
    Ok((target, body))
}

#[allow(clippy::too_many_arguments)]
fn annotation_projection_target(
    origin: &str,
    dataset: &str,
    width: u32,
    height: u32,
    zoom: f32,
    orientation: [f32; 4],
    focus_xyz: Option<[f32; 3]>,
    recipe: &TileDisplayRecipe,
    layers: &[MovieLayerState],
) -> Result<
    crate::transport::core::RouteTarget<newvolim_api_contracts::endpoints::AnnotationsProjection>,
    String,
> {
    crate::transport::core::route_target::<newvolim_api_contracts::endpoints::AnnotationsProjection>(
        origin,
        &newvolim_api_contracts::endpoints::DatasetPath {
            dataset: dataset.to_owned(),
        },
        &newvolim_protocol::AnnotationSceneQuery {
            annotation_visibility: Some(newvolim_protocol::QueryValueV1(layers.to_vec())),
            recipe: Some(newvolim_protocol::QueryValueV1(recipe.clone())),
            width,
            height,
            orbit_x: 0,
            orbit_y: 0,
            zoom,
            orientation: Some(newvolim_protocol::QueryValueV1(orientation)),
            focus_xyz: focus_xyz.map(newvolim_protocol::QueryValueV1),
        },
    )
}

impl Session {
    pub(in crate::app) fn refresh_settings(self) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let commands = self.resources.workspace().commands();
        let runtime = self.resources.runtime();
        spawn_local(async move {
            let result = async {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::GetSceneSettings,
                >(
                    &identity.origin,
                    &newvolim_api_contracts::endpoints::DatasetPath {
                        dataset: identity.route_name.clone(),
                    },
                    &newvolim_protocol::NoParameters {},
                )?;
                get_route(&target).await
            }
            .await;
            match result {
                Ok(settings) if self.workspace_requests.accepts(&identity) => {
                    runtime.apply(crate::app::services::dataset_tab_session::DatasetRuntimeCommand::DepthScaleChanged(
                        settings.depth_scale,
                    ));
                    commands
                        .clone()
                        .dispatch(DatasetCommand::TimepointSelected(settings.timepoint));
                    commands.dispatch(DatasetCommand::TimeAxisLoaded(settings.timepoint_count));
                    runtime.apply(
                        crate::app::services::dataset_tab_session::DatasetRuntimeCommand::TimeSelectionPolicyChanged(
                            settings.time_selection_policy,
                        ),
                    );
                }
                Ok(_) => {}
                Err(message) if self.workspace_requests.accepts(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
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

    pub(in crate::app) fn current_settings(self) -> SceneSettings {
        SceneSettings {
            depth_scale: self.resources.runtime().depth_scale().get_untracked(),
            timepoint: self.resources.workspace().timepoint.get_untracked(),
            timepoint_count: self.resources.workspace().timepoint_count.get_untracked(),
            time_selection_policy: self
                .resources
                .runtime()
                .time_selection_policy()
                .get_untracked(),
        }
    }

    pub(in crate::app) fn queue_settings(self) {
        let settings = self.current_settings();
        let render = self.resources.render();
        if render.invalidation().settings_inflight() {
            render
                .apply(crate::app::services::render_store::RenderCommand::SettingsQueued(settings));
            return;
        }
        self.post_settings(settings);
    }

    pub(in crate::app) fn post_settings(self, wanted: SceneSettings) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let workspace = self.resources.workspace();
        let runtime = self.resources.runtime();
        let render = self.resources.render();
        self.post_settings_for_owner(identity, workspace, runtime, render, wanted);
    }

    fn post_settings_for_owner(
        self,
        identity: crate::app::core::workspace_request::WorkspaceRequestIdentity,
        workspace: crate::app::services::dataset_workspace::DatasetWorkspace,
        runtime: crate::app::services::dataset_tab_session::DatasetRuntimeStore,
        render: crate::app::services::render_store::RenderStore,
        wanted: SceneSettings,
    ) {
        render.apply(crate::app::services::render_store::RenderCommand::SettingsWriteStarted);
        self.update_busy();
        spawn_local(async move {
            let result = async {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::SetSceneSettings,
                >(
                    &identity.origin,
                    &newvolim_api_contracts::endpoints::DatasetPath {
                        dataset: identity.route_name.clone(),
                    },
                    &newvolim_protocol::NoParameters {},
                )?;
                post_route(&target, &wanted).await
            }
            .await;
            let active = self.workspace_requests.accepts(&identity);
            match result {
                Ok(settings) => {
                    if render.invalidation().settings_dirty().is_none() {
                        runtime.apply(crate::app::services::dataset_tab_session::DatasetRuntimeCommand::DepthScaleChanged(
                            settings.depth_scale,
                        ));
                        workspace
                            .commands()
                            .clone()
                            .dispatch(DatasetCommand::TimepointSelected(settings.timepoint));
                        workspace
                            .commands()
                            .dispatch(DatasetCommand::TimeAxisLoaded(settings.timepoint_count));
                        runtime.apply(
                            crate::app::services::dataset_tab_session::DatasetRuntimeCommand::TimeSelectionPolicyChanged(
                                settings.time_selection_policy,
                            ),
                        );
                    }
                    if active {
                        self.shell.clear_error();
                    }
                }
                Err(message) if active => self.fail(message.to_string()),
                Err(_) => {}
            }
            // Terminal bookkeeping belongs to the owner which started the write. Tab switches
            // may suppress presentation, but can never strand that owner's state machine.
            render.apply(crate::app::services::render_store::RenderCommand::SettingsWriteFinished);
            self.update_busy();
            if let Some(next) = render.invalidation().settings_dirty() {
                render
                    .apply(crate::app::services::render_store::RenderCommand::SettingsQueueDrained);
                self.post_settings_for_owner(identity, workspace, runtime, render, next);
            } else if active {
                render.apply(crate::app::services::render_store::RenderCommand::OrthoSynchronized);
                self.request_volume();
                self.refresh_line_profile();
            }
        });
    }

    pub(in crate::app) fn open_socket(self) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let render = self.resources.render();
        let generation = render.transport().begin_session();
        // The server's immutable scene map belongs to one WebSocket connection. Never carry the
        // client's "installed" memo across a replacement socket, even when the dataset and scene
        // happen to be byte-for-byte identical.
        render.apply(crate::app::services::render_store::RenderCommand::SocketSceneCleared);
        let url = frames_socket_url(&self.origin.get());
        let ws = match web_sys::WebSocket::new(&url) {
            Ok(ws) => ws,
            Err(error) => return self.fail(format!("frame socket {url}: {error:?}")),
        };
        ws.set_binary_type(web_sys::BinaryType::Arraybuffer);
        let socket = Rc::new(RefCell::new(Socket {
            ws: ws.clone(),
            open: false,
            queued_binary: Vec::new(),
            _closures: Vec::new(),
        }));
        let mut closures = Vec::new();

        let on_open = {
            let socket = socket.clone();
            let identity = identity.clone();
            Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
                if render.transport().generation() != generation
                    || !self.workspace_requests.accepts(&identity)
                {
                    return;
                }
                socket.borrow_mut().open = true;
                let queued_binary = std::mem::take(&mut socket.borrow_mut().queued_binary);
                for bytes in queued_binary {
                    let _ = socket.borrow().ws.send_with_u8_array(&bytes);
                }
            })
        };
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        closures.push(on_open);

        let message_identity = identity.clone();
        let on_message = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
            if render.transport().generation() != generation
                || !self.workspace_requests.accepts(&message_identity)
            {
                return;
            }
            let Ok(event) = event.dyn_into::<web_sys::MessageEvent>() else {
                return;
            };
            let data = event.data();
            if let Some(text) = data.as_string() {
                match crate::transport::core::decode_websocket_text::<
                    newvolim_api_contracts::endpoints::FrameSocket,
                >(&text)
                {
                    Ok(reply) => self.handle_reply(reply),
                    Err(error) => self.fail(format!("frame socket sent invalid JSON: {error}")),
                }
            } else if let Ok(buffer) = data.dyn_into::<js_sys::ArrayBuffer>() {
                let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
                match crate::transport::core::decode_websocket_binary::<
                    newvolim_api_contracts::endpoints::FrameSocket,
                >(&bytes)
                {
                    Ok(frame) => self.handle_binary_volume_frame(frame),
                    Err(error) => {
                        self.fail(format!("frame socket sent invalid binary data: {error}"))
                    }
                }
            }
        });
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        closures.push(on_message);

        let close_identity = identity.clone();
        let on_close = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            if render.transport().generation() != generation {
                return;
            }
            render.apply(crate::app::services::render_store::RenderCommand::SocketDetached);
            render.apply(crate::app::services::render_store::RenderCommand::SocketSceneCleared);
            render.apply(crate::app::services::render_store::RenderCommand::LifecycleReset);
            render.apply(crate::app::services::render_store::RenderCommand::BrowserRequestFinished);
            render
                .apply(crate::app::services::render_store::RenderCommand::RequestTrackingFinished);
            render.apply(
                crate::app::services::render_store::RenderCommand::PresentedRequestAdvanced(0),
            );
            if !self.workspace_requests.accepts(&close_identity) {
                return;
            }
            self.update_busy();
            if self.dataset.get_untracked().is_none() {
                return;
            }
            self.shell.status("Frame socket closed; reconnecting…");
            let reconnect_identity = close_identity.clone();
            spawn_local(async move {
                gloo_timers::future::TimeoutFuture::new(750).await;
                if render.transport().generation() == generation
                    && self.workspace_requests.accepts(&reconnect_identity)
                {
                    self.open_socket();
                    self.request_volume();
                }
            });
        });
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        closures.push(on_close);

        let error_identity = identity;
        let on_error = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            if render.transport().generation() == generation
                && self.workspace_requests.accepts(&error_identity)
            {
                self.shell.status("Frame socket error; reconnecting…");
            }
        });
        ws.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        closures.push(on_error);

        socket.borrow_mut()._closures = closures;
        render.apply(crate::app::services::render_store::RenderCommand::SocketAttached(socket));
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
                ObjectOverlayRequest {
                    t: layer
                        .summary
                        .timepoints
                        .map(|_| self.resources.workspace().timepoint.get_untracked()),
                    name: layer.summary.name.clone(),
                    color: layer.color,
                    opacity: layer.opacity.clamp(0.0, 1.0) as f32,
                    bounds: extent,
                    size_by: layer.size_by,
                    radius_pixels: Some(layer.size as f32 * 0.5 * pixel_ratio),
                    toggled_only: layer.display_mode == ObjectDisplayMode::Toggled,
                    selected_id,
                    gate: (!gate.all.is_empty()).then_some(gate),
                    categorical: layer.categorical && layer.color_by.is_some(),
                    trails: selected_id
                        .is_none()
                        .then(|| {
                            layer
                                .summary
                                .timepoints
                                .and_then(|_| self.trail_overlay(&layer.summary.name, pixel_ratio))
                        })
                        .flatten(),
                    color_by: layer.color_by,
                    color_range: layer.color_by.and_then(|column| {
                        layer
                            .summary
                            .columns
                            .get(column)
                            .and_then(|metadata| metadata.range)
                    }),
                }
            })
            .flat_map(|request| self.restrict_tracking_overlay(request))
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
        let origin = self.origin.get_untracked();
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
        spawn_local(async move {
            let canvas: web_sys::HtmlCanvasElement = canvas.clone();
            let outcome = self
                .browser_frame(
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
                .await;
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
                Err(message) if is_unrenderable_message(&message) => {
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
                            unrenderable_text(&message),
                        )),
                    );
                }
                Err(message) => {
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

    /// One frame by client-side residency: the plan and its locally expanded rays, then dispatch,
    /// read the misses, fetch only those chunks, and dispatch again until nothing is missed;
    /// a level whose working set exceeds the pages is replaced by a coarser one. The chunk
    /// cache survives into the next frame.
    pub(in crate::app) async fn browser_frame(
        self,
        origin: &str,
        dataset: &str,
        canvas: &web_sys::HtmlCanvasElement,
        width: u32,
        height: u32,
        camera: Camera,
        focus_xyz: Option<[f32; 3]>,
        image_volume_visible: bool,
        lifecycle_token: RequestToken,
        expected_key: VolumePresentationKey,
        identity: WorkspaceRequestIdentity,
    ) -> Result<String, String> {
        use newvolim_residency::{ChunkCache, ClientResidency, ScenePlan, StepOutcome};
        let render_stream = newvolim_protocol::RenderStreamId::workspace_volume(
            self.resources
                .workspace()
                .identity
                .get_untracked()
                .ok_or("browser volume has no active workspace identity")?
                .token,
        );
        let layers = self.resources.workspace().layers.get_untracked();
        let timepoint = self.resources.workspace().timepoint.get_untracked();
        let render_client = self
            .resources
            .current_tab()
            .render_client
            .ok_or("dataset tab has no render client identity")?;
        let authorities = crate::transport::render::layer_source_authorities(&layers, timepoint)?;
        let image_recipe = TileDisplayRecipe::from_layers(&layers, &HashMap::new());
        install_shader()?;
        let excluded_channels = self
            .resources
            .workspace()
            .volume_channel_exclusions
            .get_untracked()
            .into_iter()
            .collect::<Vec<_>>();
        let isosurfaces = self
            .resources
            .workspace()
            .volume_channel_isosurfaces
            .get_untracked()
            .into_iter()
            .map(|((layer, channel), value)| (layer, channel, value))
            .collect::<Vec<_>>();
        let (plan_target, plan_body) = scene_plan_target(
            origin,
            dataset,
            width,
            height,
            camera.zoom,
            camera.orientation,
            focus_xyz,
            &excluded_channels,
            &isosurfaces,
            None,
            &image_recipe,
            &authorities,
            timepoint,
        )?;
        let plan: ScenePlan = post_route(&plan_target, &plan_body)
            .await
            .map_err(|error| error.to_string())?;
        if !self.workspace_requests.accepts(&identity) {
            return Err("browser volume owner was superseded".into());
        }
        // Every image layer hidden: the plan carries only the camera. Draw the overlays on an
        // empty frame of the same geometry.
        if !image_volume_visible || plan.layers.is_empty() {
            let (rgba, depths) = newvolim_residency::points::empty_frame(width, height);
            let drawn = self
                .composite_browser_overlays(
                    origin,
                    dataset,
                    canvas,
                    width,
                    height,
                    camera,
                    focus_xyz,
                    &plan,
                    rgba,
                    depths,
                    None,
                    lifecycle_token,
                    expected_key.clone(),
                    &identity,
                )
                .await?;
            if !self.workspace_requests.accepts(&identity) {
                return Err("browser volume owner was superseded".into());
            }
            return Ok(format!("Image volume hidden · overlays only{drawn}"));
        }
        let mut ray_words = newvolim_residency::ray_words_for_plan(&plan)?;
        let cache = self
            .resources
            .render()
            .chunk_cache()
            .unwrap_or_else(|| ChunkCache::new(CHUNK_CACHE_WORDS));
        let mut client = ClientResidency::new(plan, &ray_words, cache)?;
        // Filled imported surfaces belong in the ray march: volume in front attenuates them and
        // they attenuate volume behind. Other primitives remain screen overlays.
        let projection_target = annotation_projection_target(
            origin,
            dataset,
            width,
            height,
            camera.zoom,
            camera.orientation,
            focus_xyz,
            &image_recipe,
            &self.current_scientific_scene().layers,
        )?;
        let projection_words: Vec<u32> = get_route(&projection_target)
            .await
            .map_err(|error| error.to_string())?;
        if !self.workspace_requests.accepts(&identity) {
            return Err("browser volume owner was superseded".into());
        }
        let projected_primitives = projected_annotations_from_words(&projection_words)?;
        let (surface_primitives, overlay_primitives): (Vec<_>, Vec<_>) =
            projected_primitives.into_iter().partition(|primitive| {
                primitive.kind() == palace_core::gpu::ProjectedPrimitiveKind::Triangle
                    && primitive.annotation_id() > (1_u32 << 31)
            });
        let surface_events =
            palace_core::gpu::projected_triangle_surface_events(width, height, &surface_primitives)
                .ok_or("physical surfaces cannot be projected into this frame")?;
        client.set_surface_events(surface_events.clone())?;
        let (mut passes, mut fetched, mut coarsened) = (0_usize, 0_usize, 0_usize);
        let summary = loop {
            if passes > newvolim_residency::MAX_ITERATIONS + 8 {
                return Err("the residency loop did not converge".into());
            }
            let dispatch = client.dispatch()?;
            let (output, requests) = dispatch_on_gpu(&dispatch).await?;
            if !self.workspace_requests.accepts(&identity) {
                return Err("browser volume owner was superseded".into());
            }
            passes += 1;
            match client.absorb_requests(&requests)? {
                StepOutcome::Complete => {
                    let pixels = width as usize * height as usize;
                    let rgba: Vec<u8> = output
                        .iter()
                        .take(pixels)
                        .flat_map(|word| word.to_le_bytes())
                        .collect();
                    let depths: Vec<f32> = output
                        .get(pixels..pixels * 2)
                        .ok_or("scene output has no paired depth")?
                        .iter()
                        .map(|bits| f32::from_bits(*bits))
                        .collect();
                    let hits = depths.iter().filter(|depth| depth.is_finite()).count();
                    let plan = client.plan().clone();
                    let drawn = self
                        .composite_browser_overlays(
                            origin,
                            dataset,
                            canvas,
                            width,
                            height,
                            camera,
                            focus_xyz,
                            &plan,
                            rgba,
                            depths,
                            Some(overlay_primitives),
                            lifecycle_token,
                            expected_key.clone(),
                            &identity,
                        )
                        .await?;
                    if !self.workspace_requests.accepts(&identity) {
                        return Err("browser volume owner was superseded".into());
                    }
                    let cache = client.cache();
                    break format!(
                        "Browser residency: levels {:?}, {passes} passes, {fetched} chunks fetched{}, {hits} of {pixels} pixels hit; cache {} chunks, {} MiB{drawn}",
                        client.plan().levels,
                        if coarsened > 0 {
                            format!(", coarsened {coarsened}×")
                        } else {
                            String::new()
                        },
                        cache.len(),
                        cache.total_words() * 4 / (1024 * 1024)
                    );
                }
                StepOutcome::Planned => {
                    let missing = client.missing_chunks();
                    fetched += missing.len();
                    self.shell.status(format!(
                        "Browser residency: pass {passes}, fetching {} chunks…",
                        missing.len()
                    ));
                    fetch_chunks(
                        origin,
                        dataset,
                        &mut client,
                        &missing,
                        lifecycle_token.0,
                        render_client,
                        render_stream,
                    )
                    .await?;
                    if !self.workspace_requests.accepts(&identity) {
                        return Err("browser volume owner was superseded".into());
                    }
                }
                StepOutcome::ExceedsPortableBound { required_pages } => {
                    let plan = client.plan();
                    let coarser =
                        newvolim_residency::coarser_levels(&plan.levels, &plan.level_counts)
                            .ok_or_else(|| {
                                format!(
                                    "the coarsest levels {:?} still need {required_pages} pages",
                                    plan.levels
                                )
                            })?;
                    let (target, body) = scene_plan_target(
                        origin,
                        dataset,
                        width,
                        height,
                        camera.zoom,
                        camera.orientation,
                        focus_xyz,
                        &excluded_channels,
                        &isosurfaces,
                        Some(&coarser),
                        &image_recipe,
                        &authorities,
                        timepoint,
                    )?;
                    let plan: ScenePlan = post_route(&target, &body)
                        .await
                        .map_err(|error| error.to_string())?;
                    if !self.workspace_requests.accepts(&identity) {
                        return Err("browser volume owner was superseded".into());
                    }
                    ray_words = newvolim_residency::ray_words_for_plan(&plan)?;
                    client = ClientResidency::new(plan, &ray_words, client.into_cache())?;
                    client.set_surface_events(surface_events.clone())?;
                    coarsened += 1;
                }
            }
        };
        Ok(summary)
    }

    /// Finish a browser frame: draw 3D detection markers over the intensity result, ordered
    /// against each other in their own depth buffer, then composite vector annotations and
    /// present. Returns a status suffix naming the marker counts.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::app) async fn composite_browser_overlays(
        self,
        origin: &str,
        dataset: &str,
        canvas: &web_sys::HtmlCanvasElement,
        width: u32,
        height: u32,
        camera: Camera,
        focus_xyz: Option<[f32; 3]>,
        plan: &newvolim_residency::ScenePlan,
        mut rgba: Vec<u8>,
        depths: Vec<f32>,
        annotation_primitives: Option<Vec<palace_core::gpu::ProjectedAnnotationPrimitive>>,
        lifecycle_token: RequestToken,
        expected_key: VolumePresentationKey,
        identity: &WorkspaceRequestIdentity,
    ) -> Result<String, String> {
        let image_recipe = TileDisplayRecipe::from_layers(
            &self.resources.workspace().layers.get_untracked(),
            &HashMap::new(),
        );
        if let Some((key, markers)) = self.resources.placement().display_markers().get_untracked() {
            if key == self.instance_overlay_key() {
                let projection = newvolim_residency::points::ProjectionCamera::from(&plan.camera);
                newvolim_residency::points::overlay_marker_set_with_volume_depth(
                    &mut rgba,
                    &depths,
                    width,
                    height,
                    &projection,
                    &markers,
                )?;
            }
        }
        let overlays = self.object_overlay_requests();
        let selected_labels = self.selected_label_overlay_requests();
        let mut status = String::new();
        if overlays.is_empty() && selected_labels.is_empty() {
            self.resources.measurements().apply(
                crate::app::services::measurement_store::MeasurementCommand::ObjectMarkerStatsUpdated(None),
            );
        } else {
            let presentation_revision = self
                .resources
                .measurements()
                .object_presentation_revision()
                .get_untracked();
            let marker_key = ObjectMarkerCacheKey {
                tab: self.resources.current_tab().id,
                overlays: overlays.clone(),
                selected_labels: selected_labels.clone(),
                budget: newvolim_protocol::DEFAULT_3D_OBJECT_BUDGET,
                presentation_revision,
            };
            let marker_target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::ObjectsMarkers3d,
            >(
                origin,
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: dataset.to_owned(),
                },
                &newvolim_protocol::ObjectMarkersQuery {
                    render: Some("markers-v6".into()),
                    overlays: newvolim_protocol::QueryValueV1(overlays.clone()),
                    labels: (!selected_labels.is_empty())
                        .then(|| newvolim_protocol::QueryValueV1(selected_labels.clone())),
                    budget: Some(newvolim_protocol::DEFAULT_3D_OBJECT_BUDGET),
                    v: Some(presentation_revision),
                },
            )?;
            let cached = self
                .resources
                .measurements()
                .object_marker_cache()
                .filter(|(key, _)| *key == marker_key)
                .map(|(_, set)| set);
            let markers = match cached {
                Some(markers) => markers,
                None => {
                    let bytes = get_route_bytes(&marker_target)
                        .await
                        .map_err(|error| error.to_string())?;
                    if !self.workspace_requests.accepts(identity) {
                        return Err("browser overlay owner was superseded".into());
                    }
                    let markers =
                        std::sync::Arc::new(newvolim_residency::points::MarkerSet::decode(&bytes)?);
                    self.resources.measurements().apply(
                        crate::app::services::measurement_store::MeasurementCommand::ObjectMarkerCacheUpdated(Some((
                            marker_key,
                            markers.clone(),
                        ))),
                    );
                    markers
                }
            };
            let projection = newvolim_residency::points::ProjectionCamera::from(&plan.camera);
            let started = js_sys::Date::now();
            newvolim_residency::points::overlay_marker_set_with_volume_depth(
                &mut rgba,
                &depths,
                width,
                height,
                &projection,
                &markers,
            )?;
            let (shown, total) = (markers.shown(), markers.total());
            self.resources.measurements().apply(
                crate::app::services::measurement_store::MeasurementCommand::ObjectMarkerStatsUpdated(Some((shown, total))),
            );
            let masks = markers.masks.len();
            let contents = match (masks, total) {
                (0, _) => format!(
                    "{shown} markers{}",
                    if shown < total {
                        format!(" of {total} (sampled)")
                    } else {
                        String::new()
                    }
                ),
                (_, 0) => format!("{masks} label volume{}", if masks == 1 { "" } else { "s" }),
                _ => format!(
                    "{masks} label volume{} · {shown} markers{}",
                    if masks == 1 { "" } else { "s" },
                    if shown < total {
                        format!(" of {total} (sampled)")
                    } else {
                        String::new()
                    }
                ),
            };
            status = format!("; {contents} in {:.0} ms", js_sys::Date::now() - started);
        }
        // Physical imported surfaces are independent of QuPath layers, so request their
        // shared projection even when the browser has no editable ROI annotations.
        {
            let primitives = match annotation_primitives {
                Some(primitives) => primitives,
                None => {
                    let target = annotation_projection_target(
                        origin,
                        dataset,
                        width,
                        height,
                        camera.zoom,
                        camera.orientation,
                        focus_xyz,
                        &image_recipe,
                        &self.current_scientific_scene().layers,
                    )?;
                    let words: Vec<u32> = get_route(&target)
                        .await
                        .map_err(|error| error.to_string())?;
                    if !self.workspace_requests.accepts(identity) {
                        return Err("browser overlay owner was superseded".into());
                    }
                    projected_annotations_from_words(&words)?
                }
            };
            if !primitives.is_empty() {
                let frame =
                    palace_core::gpu::PortableFrameAttachments::new(width, height, rgba, depths)
                        .ok_or("scene colour and depth cannot form annotation attachments")?;
                rgba = palace_core::gpu::PortableAnnotationCompositeInput::new(frame, primitives)
                    .ok_or("annotation projection exceeds compositor capacity")?
                    .composite_cpu()
                    .ok_or("annotation compositor rejected the frame")?
                    .rgba;
            }
        }
        if self
            .render_lifecycle
            .presentation_key(self.current_scientific_scene())
            != expected_key
            || !self
                .resources
                .render()
                .transport()
                .lifecycle()
                .accepts(lifecycle_token, &expected_key)
        {
            return Ok("Discarded a superseded image/camera recipe".into());
        }
        if !self.workspace_requests.accepts(identity) {
            return Err("browser overlay owner was superseded".into());
        }
        scene_webgpu_present(
            canvas,
            js_sys::Uint8ClampedArray::from(&rgba[..]),
            width,
            height,
        )
        .await
        .map_err(js_error)?;
        Ok(status)
    }

    /// Repaint the last valid compressed server frame after a viewer canvas is remounted. A fresh
    /// request is still sent by the caller; decode generations ensure that whichever completes
    /// last cannot overwrite a newer accepted reply.
    pub(in crate::app) fn repaint_cached_volume_frame(self) {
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
        );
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
    ) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        // Bitmap decode crosses a browser await. Retain the originating owner stores so a tab
        // switch cannot redirect terminal bookkeeping into the newly active dataset.
        let render = self.resources.render();
        let measurements = self.resources.measurements();
        let generation = render.presentation().begin_decode();
        let frame = CachedVolumeFrame {
            color,
            codec,
            width,
            height,
            presentation_key,
            markers,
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
                if bitmap.width() != width || bitmap.height() != height {
                    let actual = (bitmap.width(), bitmap.height());
                    bitmap.close();
                    return Err(format!(
                        "decoded volume frame is {}×{} but its envelope declares {width}×{height}",
                        actual.0, actual.1
                    ));
                }
                let decoded_ms = js_sys::Date::now();
                if !self.workspace_requests.accepts(&identity)
                    || render.presentation().decode_generation() != generation
                    || self
                        .render_lifecycle
                        .presentation_key(self.current_scientific_scene())
                        != frame.presentation_key
                    || request_start.as_ref().is_some_and(|start| {
                        start.owner_token.cancelled()
                            || !render
                                .transport()
                                .lifecycle()
                                .accepts(start.lifecycle_token, &start.presentation_key)
                    })
                {
                    bitmap.close();
                    return Ok::<VolumeFramePresentation, String>(
                        VolumeFramePresentation::Superseded,
                    );
                }
                let Some(canvas) = render.nodes().volume_server_canvas().get_untracked() else {
                    // A fast first frame can beat the reactive pane mount (or arrive while a
                    // layout change remounts it). Keep the valid frame; VolumePane observes its
                    // own canvas mount and repaints it. Treating this as an error used to leave
                    // the pane blank until camera input happened to issue another request.
                    bitmap.close();
                    return Ok(VolumeFramePresentation::CanvasPending);
                };
                let context = canvas
                    .get_context("2d")
                    .map_err(js_error)?
                    .ok_or("server volume canvas has no 2D context")?
                    .dyn_into::<web_sys::CanvasRenderingContext2d>()
                    .map_err(|error| js_error(error.into()))?;
                // Resizing and drawing happen in one browser task after decode, so the previous
                // correct canvas remains visible throughout network transfer and image decode.
                canvas.set_width(width);
                canvas.set_height(height);
                let draw_started_ms = js_sys::Date::now();
                context
                    .draw_image_with_image_bitmap(&bitmap, 0.0, 0.0)
                    .map_err(js_error)?;
                bitmap.close();
                Ok(VolumeFramePresentation::Drawn {
                    decode_ms: (decoded_ms - decode_started_ms).max(0.0),
                    draw_ms: (js_sys::Date::now() - draw_started_ms).max(0.0),
                })
            }
            .await;
            match result {
                Ok(VolumeFramePresentation::Drawn { decode_ms, draw_ms }) => {
                    render.apply(
                        crate::app::services::render_store::RenderCommand::PresentedKeyChanged(
                            Some(frame.presentation_key.clone()),
                        ),
                    );
                    measurements.apply(crate::app::services::measurement_store::MeasurementCommand::ObjectMarkerStatsUpdated(
                        frame.markers,
                    ));
                    render.apply(
                        crate::app::services::render_store::RenderCommand::CachedFrameChanged(
                            Some(frame.clone()),
                        ),
                    );
                    if !self.workspace_requests.accepts(&identity) {
                        return;
                    }
                    self.shell.clear_error();
                    let presented_ms = js_sys::Date::now();
                    let present_fps = render
                        .interaction()
                        .last_presented_ms()
                        .map(|previous| 1_000.0 / (presented_ms - previous).max(1.0));
                    render.apply(
                        crate::app::services::render_store::RenderCommand::FramePresentedAt(
                            presented_ms,
                        ),
                    );
                    let (visible_ms, delivery_ms) = request_start
                        .as_ref()
                        .map(|start| {
                            (
                                (presented_ms - start.input_started_ms).max(0.0),
                                (received_ms - start.started_ms - server_ms).max(0.0),
                            )
                        })
                        .unwrap_or((decode_ms + draw_ms, 0.0));
                    let fps = present_fps
                        .map(|fps| format!("; presented {fps:.0} fps"))
                        .unwrap_or_default();
                    let dropped = render.interaction().superseded_frames();
                    let dropped = (dropped > 0)
                        .then(|| format!("; {dropped} superseded"))
                        .unwrap_or_default();
                    self.shell.update_status(|status| {
                        *status = format!(
                            "{status}; visible {visible_ms:.0} ms (delivery {delivery_ms:.0}, decode {decode_ms:.1}, draw {draw_ms:.1}){fps}{dropped}"
                        );
                    });
                }
                Ok(VolumeFramePresentation::Superseded) => render.apply(
                    crate::app::services::render_store::RenderCommand::SupersededFrameObserved,
                ),
                Ok(VolumeFramePresentation::CanvasPending) => {
                    render.apply(
                        crate::app::services::render_store::RenderCommand::CachedFrameChanged(
                            Some(frame),
                        ),
                    );
                }
                Err(error) if self.workspace_requests.accepts(&identity) => {
                    self.fail(format!("server frame presentation failed: {error}"))
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn handle_binary_volume_frame(self, frame: BinaryVolumeFrame) {
        let received_ms = js_sys::Date::now();
        let request_id = frame.request_id;
        let expected_scene = self
            .resources
            .render()
            .transport()
            .wire_scene()
            .map(|(revision, _)| revision);
        let request_start = self
            .resources
            .render()
            .transport()
            .request_start()
            .filter(|start| start.request_id == request_id);
        let latest_request = request_start.as_ref().is_some_and(|start| {
            !start.owner_token.cancelled()
                && self
                    .resources
                    .render()
                    .transport()
                    .lifecycle()
                    .accepts(start.lifecycle_token, &start.presentation_key)
        });
        if frame.view_generation != request_id
            || expected_scene != Some(frame.scene_revision)
            || request_id <= self.resources.render().transport().last_presented_request()
        {
            self.resources
                .render()
                .apply(crate::app::services::render_store::RenderCommand::SupersededFrameObserved);
            return;
        }
        self.resources.render().apply(
            crate::app::services::render_store::RenderCommand::PresentedRequestAdvanced(request_id),
        );
        let timings = frame.timings;
        let render_ms = f64::from(timings.render_ms);
        let refinement_ms = f64::from(timings.refinement_ms);
        let queue_ms = f64::from(timings.queue_ms);
        let server_ms = (render_ms + refinement_ms + queue_ms).max(0.0);
        // A rapid drag can supersede the request whose start record is retained by the UI. Those
        // older interactive frames are still the most important overload samples: ignoring them
        // left the preview scale at the high-quality slow-motion value precisely when the queue
        // crossed its service-rate limit. Matched replies include end-to-end delivery time;
        // monotonic superseded previews conservatively adapt from server time alone.
        let interaction_sample = request_start
            .as_ref()
            .filter(|start| start.interactive)
            .map(|start| {
                let wall_ms = (received_ms - start.started_ms).max(0.1);
                (
                    start.profile_key.clone(),
                    start.scale,
                    wall_ms,
                    (wall_ms - server_ms).max(0.0),
                )
            })
            .or_else(|| {
                (frame.progress == newvolim_protocol::FrameProgress::Preview).then(|| {
                    let profile_key = self.volume_interaction_profile_key();
                    let scale = self
                        .resources
                        .render()
                        .interaction()
                        .profiles()
                        .get(&profile_key)
                        .map_or(INTERACTION_SCALE_RANGE.0, |profile| profile.scale);
                    (profile_key, scale, server_ms.max(0.1), 0.0)
                })
            });
        if let Some((profile_key, sample_scale, wall_ms, delivery_ms)) = interaction_sample {
            let old_profile = self
                .resources
                .render()
                .interaction()
                .profiles()
                .get(&profile_key)
                .copied();
            let smoothed_wall = old_profile
                .and_then(|profile| profile.telemetry)
                .map(|old| old.wall_ms * 0.65 + wall_ms * 0.35)
                .unwrap_or(wall_ms);
            let adjustment = (INTERACTION_TARGET_MS / smoothed_wall)
                .sqrt()
                .clamp(0.75, 1.25);
            let scale = (sample_scale * adjustment)
                .clamp(INTERACTION_SCALE_RANGE.0, INTERACTION_SCALE_RANGE.1);
            let telemetry = VolumeInteractionTelemetry {
                wall_ms: smoothed_wall,
                server_ms,
                delivery_ms,
                scale: sample_scale,
            };
            self.resources.render().apply(
                crate::app::services::render_store::RenderCommand::InteractionProfileSampled {
                    key: profile_key,
                    profile: VolumeInteractionProfile {
                        scale,
                        telemetry: Some(telemetry),
                        settled_ms: old_profile.and_then(|profile| profile.settled_ms),
                    },
                    scale,
                    telemetry,
                },
            );
        }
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
            if !server_refining {
                self.resources.render().apply(
                    crate::app::services::render_store::RenderCommand::RequestTrackingFinished,
                );
            }
        }
        let presentation_key = self
            .render_lifecycle
            .presentation_key(self.current_scientific_scene());
        if request_start
            .as_ref()
            .is_none_or(|start| start.presentation_key != presentation_key)
        {
            self.update_busy();
            self.request_volume();
            return;
        }
        let markers = frame.objects_shown.zip(frame.objects_total);
        let first_frame_for_key = self
            .resources
            .render()
            .presentation()
            .presented_key()
            .get_untracked()
            .as_ref()
            != Some(&presentation_key);
        let transport_bytes = frame.color.len()
            + frame.depth.as_ref().map_or(0, Vec::len)
            + newvolim_protocol::VOLUME_HEADER_BYTES;
        let server_total_ms = (render_ms + refinement_ms + queue_ms).max(0.0);
        let codec_label = match frame.codec {
            newvolim_protocol::FrameCodec::Png => "PNG",
            newvolim_protocol::FrameCodec::LosslessWebp => "lossless WebP",
            newvolim_protocol::FrameCodec::LossyWebp => "lossy WebP",
        };
        // An interactive frame which was already on the GPU can arrive after a newer camera was
        // submitted. The server deliberately publishes that completed frame to keep continuous
        // motion alive, and the request-id guard above guarantees it cannot move backwards. Do
        // not let this older frame mark the current presentation key and suppress the newer
        // preview: that caused an abrupt frame-rate cliff exactly when input first exceeded the
        // renderer's service rate. Refinement checkpoints are still held after the first image.
        if should_present_server_volume_frame(frame.progress, first_frame_for_key) {
            self.present_binary_volume_frame(
                Arc::from(frame.color.clone()),
                frame.codec,
                frame.width,
                frame.height,
                presentation_key,
                markers,
                request_start,
                received_ms,
                server_total_ms,
            );
            let interaction = self.resources.render()
                .interaction().telemetry()
                .map(|value| {
                    format!(
                        "; interaction {:.0} ms ({:.0} fps) at {:.0}% · server {:.0} ms, delivery {:.0} ms",
                        value.wall_ms,
                        1_000.0 / value.wall_ms.max(1.0),
                        value.scale * 100.0,
                        value.server_ms,
                        value.delivery_ms,
                    )
                })
                .unwrap_or_default();
            let cache = frame.cache;
            self.shell.status(format!(
                "Server volume {} via {} ({}) in {:.0} ms{}{}{}{}{}{}{}",
                match frame.progress {
                    newvolim_protocol::FrameProgress::Preview => "preview",
                    newvolim_protocol::FrameProgress::Refining => "preview; refining",
                    newvolim_protocol::FrameProgress::Final => "final",
                },
                frame.renderer.as_str(),
                codec_label,
                render_ms + refinement_ms,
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
                (queue_ms >= 1.0)
                    .then(|| format!("; queued {queue_ms:.0} ms"))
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
                        "; {} hidden GPU refinement pass{} in {:.0} ms + {render_ms:.0} ms presentation; {:.1} MB wire",
                        frame.refinement_passes,
                        if frame.refinement_passes == 1 { "" } else { "es" },
                        refinement_ms,
                        transport_bytes as f64 / 1_000_000.0,
                    ))
                    .unwrap_or_default(),
                interaction,
            ));
        }
        self.update_busy();
        if latest_request && self.resources.render().invalidation().volume_dirty() {
            self.request_volume();
        }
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
                if code.as_deref() == Some("superseded") {
                    self.resources.render().apply(
                        crate::app::services::render_store::RenderCommand::SupersededFrameObserved,
                    );
                    return;
                }
                let start = self
                    .resources
                    .render()
                    .transport()
                    .request_start()
                    .filter(|start| {
                        request_id == Some(start.request_id)
                            && self.active_volume_request_id() == Some(start.request_id)
                    });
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
                focus: self.resources.workspace().focus.get_untracked(),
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
        let Ok(text) = serde_json::to_string(&position) else {
            self.fail("could not encode the view position");
            return;
        };
        spawn_local(async move {
            if write_browser_clipboard(&text).await.is_ok() {
                if self.workspace_requests.accepts(&identity) {
                    self.shell.status("View position copied");
                    self.shell.clear_error();
                }
                return;
            }
            if !self.workspace_requests.accepts(&identity) {
                return;
            }
            let Some(window) = web_sys::window() else {
                self.fail("browser window is unavailable");
                return;
            };
            match write_legacy_browser_clipboard(&text) {
                Ok(()) => {
                    self.shell.status("View position copied");
                    self.shell.clear_error();
                    let _ = window.alert_with_message("View position copied to the clipboard.");
                }
                Err(message) => {
                    self.fail(format!("Could not copy view position: {message}"));
                    let _ = window.alert_with_message(
                        "The browser refused clipboard access. Use HTTPS or allow clipboard access and try again.",
                    );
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
            let Some(text) = (match read_view_position_text().await {
                Ok(text) => text,
                Err(message) => {
                    if self.workspace_requests.accepts(&identity) {
                        self.fail(message.to_string());
                    }
                    return;
                }
            }) else {
                return;
            };
            if !self.workspace_requests.accepts(&identity) {
                return;
            }
            let position = match serde_json::from_str::<ClipboardViewPosition>(text.trim()) {
                Ok(position) => position,
                Err(error) => {
                    self.fail(format!("Invalid ROZT view JSON: {error}"));
                    return;
                }
            };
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
            return preset.layout(
                self.resources.presentation().analysis_split_ratio().get(),
                self.resources.presentation().grid_split_ratio().get(),
            );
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
            let result = self
                .send_scene_mutation(&identity.origin, &identity.route_name, &ticket.mutation)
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
                    self.queue_sam_work_area_save();
                }
            }
            if active {
                self.request_volume();
            }
        });
    }

    async fn send_scene_mutation(
        self,
        origin: &str,
        dataset: &str,
        mutation: &SceneMutation,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        let empty = newvolim_protocol::NoParameters {};
        let dataset_path = newvolim_api_contracts::endpoints::DatasetPath {
            dataset: dataset.to_owned(),
        };
        match mutation {
            SceneMutation::Channel(edit) => {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::DisplayChannelEdit,
                >(origin, &dataset_path, &empty)?;
                post_route(&target, edit)
                    .await
                    .map_err(|error| error.to_string())
            }
            SceneMutation::Visibility { layer, visible } => {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::DisplayLayerVisibility,
                >(
                    origin,
                    &newvolim_api_contracts::endpoints::DatasetLayerPath {
                        dataset: dataset.to_owned(),
                        layer: *layer,
                    },
                    &empty,
                )?;
                put_route(&target, &LayerVisibility { visible: *visible })
                    .await
                    .map_err(|error| error.to_string())
            }
            SceneMutation::Add(request) | SceneMutation::AddCompanion { request, .. } => {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::DisplayLayerAdd,
                >(origin, &dataset_path, &empty)?;
                let mut layers = post_route(&target, request)
                    .await
                    .map_err(|error| error.to_string())?;
                if matches!(
                    mutation,
                    SceneMutation::AddCompanion {
                        default_enabled: false,
                        ..
                    }
                ) {
                    let channels = layers
                        .iter()
                        .filter(|layer| layer.dataset_id == request.dataset_id)
                        .flat_map(|layer| {
                            layer
                                .channels
                                .iter()
                                .map(move |channel| (layer.layer_id, channel.clone()))
                        })
                        .collect::<Vec<_>>();
                    for (layer_id, channel) in channels {
                        let mut state = channel.to_input();
                        state.enabled = false;
                        let edit = ChannelEdit {
                            layer_id,
                            channel: channel.source_index,
                            state,
                        };
                        let target = crate::transport::core::route_target::<
                            newvolim_api_contracts::endpoints::DisplayChannelEdit,
                        >(origin, &dataset_path, &empty)?;
                        layers = post_route(&target, &edit)
                            .await
                            .map_err(|error| error.to_string())?;
                    }
                }
                Ok(layers)
            }
            SceneMutation::Remove { layer } => {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::DisplayLayerRemove,
                >(
                    origin,
                    &newvolim_api_contracts::endpoints::DatasetLayerPath {
                        dataset: dataset.to_owned(),
                        layer: *layer,
                    },
                    &empty,
                )?;
                delete_route(&target)
                    .await
                    .map_err(|error| error.to_string())
            }
            SceneMutation::Order { layer, edit } => {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::DisplayLayerOrder,
                >(
                    origin,
                    &newvolim_api_contracts::endpoints::DatasetLayerPath {
                        dataset: dataset.to_owned(),
                        layer: *layer,
                    },
                    &empty,
                )?;
                put_route(&target, edit)
                    .await
                    .map_err(|error| error.to_string())
            }
            SceneMutation::Placement { layer, edit, .. } => {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::DisplayLayerPlacement,
                >(
                    origin,
                    &newvolim_api_contracts::endpoints::DatasetLayerPath {
                        dataset: dataset.to_owned(),
                        layer: *layer,
                    },
                    &empty,
                )?;
                put_route(&target, edit)
                    .await
                    .map_err(|error| error.to_string())
            }
            SceneMutation::CompleteState(request) => {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::DisplayLayersState,
                >(origin, &dataset_path, &empty)?;
                put_route(&target, request)
                    .await
                    .map_err(|error| error.to_string())
            }
        }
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
