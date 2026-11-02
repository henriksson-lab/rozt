use super::Session;
use crate::api::{ImageInstanceOverlays, ObjectOverlayRequest, SelectedLabel3dRequest};
use crate::app::core::request_authority::RequestAuthority;
use crate::app::features::annotations::instance_overlays::{
    InstanceManifestKey, InstanceOverlayKey,
};
use crate::app::features::annotations::placement::effective_placement;
use crate::app::services::http_client::{get_route_abortable, post_route_bytes};
use leptos::prelude::*;
use leptos::task::spawn_local;
use std::sync::Arc;
use wasm_bindgen::prelude::*;
impl Session {
    pub(in crate::app) fn instance_overlay_requests(self) -> Vec<ImageInstanceOverlays> {
        let states = self.resources.placement().overlay_states().get_untracked();
        self.resources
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
                            t: self.resources.workspace().timepoint.get_untracked(),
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
                            t: Some(self.resources.workspace().timepoint.get_untracked()),
                            categorical: false,
                            trails: None,
                        })
                        .collect(),
                })
            })
            .collect()
    }
    pub(in crate::app) fn instance_overlay_key(self) -> InstanceOverlayKey {
        InstanceOverlayKey(self.instance_overlay_requests())
    }
    pub(in crate::app) fn refresh_instance_overlays(self) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let requests = self.instance_overlay_requests();
        if requests.is_empty() {
            self.resources.placement().apply(
                crate::app::services::placement_store::PlacementCommand::DisplayMarkersCleared,
            );
            return;
        }
        let key = InstanceOverlayKey(requests.clone());
        if self
            .resources
            .placement()
            .display_markers()
            .get_untracked()
            .is_some_and(|(held, _)| held == key)
        {
            return;
        }
        self.resources
            .placement()
            .apply(crate::app::services::placement_store::PlacementCommand::DisplayMarkersCleared);
        let target = crate::api::core::route_target::<
            newvolim_api_contracts::endpoints::DisplayInstanceOverlays,
        >(
            &self.origin.get_untracked(),
            &newvolim_api_contracts::endpoints::DatasetPath {
                dataset: identity.route_name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => post_route_bytes(&target, &requests).await,
                Err(error) => Err(error.into()),
            }
            .and_then(|b| newvolim_residency::points::MarkerSet::decode(&b).map_err(Into::into));
            if !self.workspace_requests.accepts_metadata(&identity)
                || self.instance_overlay_key() != key
            {
                return;
            }
            match result {
                Ok(markers) => {
                    self.resources.placement().apply(
                        crate::app::services::placement_store::PlacementCommand::DisplayMarkersLoaded {
                            key,
                            markers: Arc::new(markers),
                        },
                    );
                    self.request_volume();
                }
                Err(e) => self.fail(e.to_string()),
            }
        });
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
