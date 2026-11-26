//! Per-image overlay application operations.
use super::identity_store::SessionIdentityStore;
use super::requests::SessionRequestAuthority;
use super::resources::{RenderContext, RenderContextAuthority};
use super::shell_controller::SessionShellController;
use crate::app::core::browser_error::js_error;
use crate::app::core::request_authority::{RequestAuthority, RequestTicket};
use crate::app::core::workspace_request::WorkspaceRequestIdentity;
use crate::app::features::annotations::placement::effective_placement;
use crate::app::services::http_client::{get_route_abortable, post_route_bytes_abortable};
use crate::app::services::placement_store::InstanceOverlayKey;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{
    FeatureManifest, ImageInstanceOverlays, ObjectOverlayRequest, SelectedLabel3dRequest,
};
use std::sync::Arc;

#[derive(Clone, Debug, Eq, PartialEq)]
struct InstanceManifestKey {
    origin: String,
    connection_generation: u64,
    dataset: String,
    instance_id: String,
    source_revision: String,
}

pub(in crate::app) enum InstanceManifestCommand {
    DisclosureChanged(bool),
    Retire,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct InstanceManifestController {
    contexts: RenderContextAuthority,
    identity: SessionIdentityStore,
    session_requests: SessionRequestAuthority,
    shell: SessionShellController,
    instance_id: StoredValue<String>,
    manifest: RwSignal<Option<FeatureManifest>>,
    held_key: StoredValue<Option<InstanceManifestKey>>,
    requested_key: StoredValue<Option<InstanceManifestKey>>,
    requests: RequestAuthority<InstanceManifestKey>,
}

impl InstanceManifestController {
    pub(in crate::app) fn new(
        contexts: RenderContextAuthority,
        identity: SessionIdentityStore,
        session_requests: SessionRequestAuthority,
        shell: SessionShellController,
        instance_id: String,
    ) -> Self {
        Self {
            contexts,
            identity,
            session_requests,
            shell,
            instance_id: StoredValue::new(instance_id),
            manifest: RwSignal::new(None),
            held_key: StoredValue::new(None),
            requested_key: StoredValue::new(None),
            requests: RequestAuthority::new(),
        }
    }

    pub(in crate::app) fn manifest(self) -> ReadSignal<Option<FeatureManifest>> {
        self.manifest.read_only()
    }

    pub(in crate::app) fn dispatch(self, command: InstanceManifestCommand) {
        match command {
            InstanceManifestCommand::DisclosureChanged(true) => self.synchronize(),
            InstanceManifestCommand::DisclosureChanged(false) | InstanceManifestCommand::Retire => {
                self.retire()
            }
        }
    }

    fn synchronize(self) {
        let context = self.contexts.capture();
        let Some(source) = context
            .workspace()
            .layers
            .get_untracked()
            .into_iter()
            .find(|layer| layer.instance_id == self.instance_id.get_value())
        else {
            self.retire();
            self.held_key.set_value(None);
            self.manifest.set(None);
            return;
        };
        let key = InstanceManifestKey {
            origin: self.identity.origin().get_untracked(),
            connection_generation: self.session_requests.connection_generation(),
            dataset: source.dataset_id,
            instance_id: source.instance_id,
            source_revision: source.source_revision,
        };
        if self.held_key.get_value().as_ref() == Some(&key)
            || self.requested_key.get_value().as_ref() == Some(&key)
        {
            return;
        }
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::DatasetFeatures,
        >(
            &key.origin,
            &newvolim_api_contracts::endpoints::DatasetPath {
                dataset: key.dataset.clone(),
            },
            &newvolim_protocol::NoParameters {},
        );
        let ticket = match self.requests.issue(key.clone()) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.shell.fail(js_error(error));
                return;
            }
        };
        self.requested_key.set_value(Some(key.clone()));
        spawn_local(async move {
            let result = match target {
                Ok(target) => get_route_abortable(&target, ticket.signal()).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts(&key, &ticket) {
                return;
            }
            self.requests.finish(&ticket);
            self.requested_key.set_value(None);
            match result {
                Ok(manifest) => {
                    self.held_key.set_value(Some(key));
                    self.manifest.set(Some(manifest));
                }
                Err(error) => self.shell.fail(error.to_string()),
            }
        });
    }

    fn accepts(
        self,
        key: &InstanceManifestKey,
        ticket: &RequestTicket<InstanceManifestKey>,
    ) -> bool {
        self.session_requests
            .accepts_connection(key.connection_generation)
            && self.identity.origin().get_untracked() == key.origin
            && self.requests.accepts(ticket)
    }

    fn retire(self) {
        self.requests.retire();
        self.requested_key.set_value(None);
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct InstanceOverlayRenderKey {
    workspace: WorkspaceRequestIdentity,
    request_json: String,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct InstanceOverlayRenderController {
    contexts: RenderContextAuthority,
    workspace_requests: super::requests::WorkspaceRequestController,
    shell: SessionShellController,
    requests: RequestAuthority<InstanceOverlayRenderKey>,
    requested_key: StoredValue<Option<InstanceOverlayRenderKey>, LocalStorage>,
}

impl InstanceOverlayRenderController {
    pub(in crate::app) fn new(
        contexts: RenderContextAuthority,
        workspace_requests: super::requests::WorkspaceRequestController,
        shell: SessionShellController,
    ) -> Self {
        Self {
            contexts,
            workspace_requests,
            shell,
            requests: RequestAuthority::new(),
            requested_key: StoredValue::new_local(None),
        }
    }

    pub(in crate::app) fn refresh(self, request_volume: Callback<()>) {
        let context = self.contexts.capture();
        let Some(identity) = self.workspace_requests.identity() else {
            self.retire();
            return;
        };
        let overlays = instance_overlay_requests(&context);
        if overlays.is_empty() {
            self.retire();
            context.placement().apply(
                crate::app::services::placement_store::PlacementCommand::DisplayMarkersCleared,
            );
            return;
        }
        let overlay_key = InstanceOverlayKey(overlays.clone());
        if context
            .placement()
            .display_markers()
            .get_untracked()
            .is_some_and(|(held, _)| held == overlay_key)
        {
            self.retire();
            return;
        }
        let request_json = match serde_json::to_string(&overlays) {
            Ok(request) => request,
            Err(error) => {
                self.shell
                    .fail(format!("Could not identify source overlays: {error}"));
                return;
            }
        };
        let request_key = InstanceOverlayRenderKey {
            workspace: identity.clone(),
            request_json,
        };
        if self.requested_key.get_value().as_ref() == Some(&request_key) {
            return;
        }
        let ticket = match self.requests.issue(request_key.clone()) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.shell.fail(js_error(error));
                return;
            }
        };
        self.requested_key.set_value(Some(request_key.clone()));
        context
            .placement()
            .apply(crate::app::services::placement_store::PlacementCommand::DisplayMarkersCleared);
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::DisplayInstanceOverlays,
        >(
            &identity.origin,
            &newvolim_api_contracts::endpoints::DatasetPath {
                dataset: identity.route_name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => post_route_bytes_abortable(&target, &overlays, ticket.signal()).await,
                Err(error) => Err(error.into()),
            }
            .and_then(|bytes| {
                newvolim_residency::points::MarkerSet::decode(&bytes).map_err(Into::into)
            });
            if !self.requests.accepts(&ticket)
                || !self.workspace_requests.accepts_metadata(&identity)
                || InstanceOverlayKey(instance_overlay_requests(&context)) != overlay_key
            {
                return;
            }
            self.requests.finish(&ticket);
            self.requested_key.set_value(None);
            match result {
                Ok(markers) => {
                    context.placement().apply(
                        crate::app::services::placement_store::PlacementCommand::DisplayMarkersLoaded {
                            key: overlay_key,
                            markers: Arc::new(markers),
                        },
                    );
                    request_volume.run(());
                }
                Err(error) => self.shell.fail(error.to_string()),
            }
        });
    }

    pub(in crate::app) fn retire(self) {
        self.requests.retire();
        self.requested_key.set_value(None);
    }
}

fn instance_overlay_requests(context: &RenderContext) -> Vec<ImageInstanceOverlays> {
    let states = context.placement().overlay_states().get_untracked();
    context
        .workspace()
        .layers
        .get_untracked()
        .into_iter()
        .filter_map(|image| {
            let s = states.get(&image.instance_id)?;
            if !image.visible || (s.labels.is_empty() && s.objects.is_empty()) {
                return None;
            }
            let color = image
                .channels
                .first()
                .map(|c| c.color_srgb)
                .unwrap_or([255; 3]);
            let shape = image
                .storage
                .as_ref()
                .map(|s| s.level0_shape_zyx)
                .unwrap_or([1; 3]);
            let placement = effective_placement(&image);
            Some(ImageInstanceOverlays {
                instance_id: image.instance_id,
                source_revision: image.source_revision,
                placement,
                labels: s
                    .labels
                    .iter()
                    .map(|name| SelectedLabel3dRequest {
                        name: name.clone(),
                        all: true,
                        selections: Vec::new(),
                        color_domain: None,
                        shaded: true,
                        opacity: s.opacity,
                        surface_only: false,
                        exclude_volume_boundary: false,
                        t: context.workspace().timepoint.get_untracked(),
                        segment_map_revision: None,
                    })
                    .collect(),
                objects: s
                    .objects
                    .iter()
                    .map(|name| ObjectOverlayRequest {
                        name: name.clone(),
                        color,
                        opacity: s.opacity,
                        bounds: [
                            -1.,
                            shape[2] as f64 + 1.,
                            -1.,
                            shape[1] as f64 + 1.,
                            -1.,
                            shape[0] as f64 + 1.,
                        ],
                        toggled_only: false,
                        selected_id: None,
                        gate: None,
                        color_by: None,
                        color_range: None,
                        size_by: None,
                        radius_pixels: Some(4.),
                        t: Some(context.workspace().timepoint.get_untracked()),
                        categorical: false,
                        trails: None,
                    })
                    .collect(),
            })
        })
        .collect()
}

impl super::Session {
    /// One batched presence request for datasets whose source labels/objects are unknown.
    /// Datasets the server cannot resolve are recorded as having neither. If the request
    /// fails (for example an older server without the route) the datasets are recorded as
    /// possibly having both, so the per-image section stays reachable as before.
    pub(in crate::app) fn request_source_feature_presence(self, datasets: Vec<String>) {
        use newvolim_api_contracts::endpoints::{
            DatasetFeaturePresence, SourceFeaturePresence, SourceFeaturePresenceRequest,
        };
        if datasets.is_empty() {
            return;
        }
        let origin = self.identity.origin().get_untracked();
        let target = crate::transport::core::route_target::<DatasetFeaturePresence>(
            &origin,
            &newvolim_protocol::NoParameters {},
            &newvolim_protocol::NoParameters {},
        );
        let placement = self.resources.placement();
        let identity = self.identity;
        spawn_local(async move {
            let request = SourceFeaturePresenceRequest {
                datasets: datasets.clone(),
            };
            let result = match target {
                Ok(target) => crate::app::services::http_client::post_route(&target, &request)
                    .await
                    .map_err(|error| error.to_string()),
                Err(error) => Err(error),
            };
            if identity.origin().get_untracked() != origin {
                return;
            }
            let fallback = SourceFeaturePresence {
                labels: result.is_err(),
                objects: result.is_err(),
            };
            let mut found = datasets
                .into_iter()
                .map(|dataset| (dataset, fallback))
                .collect::<std::collections::HashMap<_, _>>();
            if let Ok(response) = result {
                found.extend(response.datasets);
            }
            placement.apply(
                crate::app::services::placement_store::PlacementCommand::SourceFeaturePresenceLoaded(found),
            );
        });
    }

    pub(in crate::app) fn instance_overlay_requests(self) -> Vec<ImageInstanceOverlays> {
        instance_overlay_requests(&self.resources.render_contexts().capture())
    }
    pub(in crate::app) fn instance_overlay_key(self) -> InstanceOverlayKey {
        InstanceOverlayKey(self.instance_overlay_requests())
    }
    pub(in crate::app) fn refresh_instance_overlays(self) {
        let render = self.resources.render();
        self.instance_overlay_render
            .refresh(Callback::new(move |_| {
                render.apply(
                    crate::app::services::render_store::RenderCommand::VolumeRefreshRequested,
                )
            }));
    }
    pub(in crate::app) fn set_instance_overlay(
        self,
        instance: &str,
        name: String,
        label: bool,
        enabled: bool,
    ) {
        let mut state = self
            .resources
            .placement()
            .overlay_states()
            .get_untracked()
            .get(instance)
            .cloned()
            .unwrap_or_default();
        let list = if label {
            &mut state.labels
        } else {
            &mut state.objects
        };
        list.retain(|v| v != &name);
        if enabled {
            list.push(name);
        }
        self.resources.placement().apply(
            crate::app::services::placement_store::PlacementCommand::OverlaySelectionChanged {
                source: instance.to_owned(),
                selection: Some(state),
            },
        );
        self.resources.placement().apply(
            crate::app::services::placement_store::PlacementCommand::OverlayRevisionAdvanced,
        );
        self.request_volume();
    }
}
