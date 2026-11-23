//! Annotation and image-layer loading operations.
use super::Session;
use crate::app::services::feature_store::ObjectCommand;
use crate::app::services::http_client::get_route;
use crate::dataset_workspace::DatasetCommand;
use crate::overlay_colors::assign_distinct_colors;
use crate::ui_capabilities::PaneCapability as PanePreset;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::PerPlane;
impl Session {
    pub(in crate::app) fn refresh_layers(self) {
        let Some(dataset) = self.identity.dataset().get() else {
            return;
        };
        let Some(mut request_identity) = self.workspace_requests.identity() else {
            return;
        };
        let origin = self.identity.origin().get();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::DatasetImageDescriptor,
            >(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: dataset.clone(),
                },
                &empty,
            );
            match match target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            } {
                Ok(descriptor) => {
                    let mut upgraded_provisional = false;
                    if !self.workspace_requests.accepts_metadata(&request_identity) {
                        return;
                    }
                    if !request_identity
                        .tab_id
                        .authority
                        .matches_descriptor(&descriptor)
                    {
                        if let Some(exact_authority) = request_identity
                            .tab_id
                            .authority
                            .exact_authority_from_descriptor(&descriptor)
                        {
                            // The catalogue publishes an empty-fingerprint authority while its
                            // background metadata scan continues. Rotate to a fresh exact owner;
                            // that atomically cancels this provisional request scope. The response
                            // itself proves the exact authority, so apply it once to the new owner
                            // instead of fetching the same descriptor a second time.
                            let pending_shared =
                                self.resources.presentation().pending_shared_view();
                            if !self.activate_dataset_authority(exact_authority) {
                                return;
                            }
                            // This descriptor proves the same dataset's exact publication.
                            // Carry only its own pending restore across the authority upgrade.
                            self.resources.presentation().apply(
                                crate::app::services::presentation_store::PresentationCommand::SharedViewStaged(pending_shared),
                            );
                            self.prepare_active_dataset(dataset.clone(), false);
                            let Some(exact_identity) = self.workspace_requests.identity() else {
                                return;
                            };
                            if !exact_identity
                                .tab_id
                                .authority
                                .matches_descriptor(&descriptor)
                            {
                                self.fail(
                                    "The exact dataset authority did not match its descriptor",
                                );
                                return;
                            }
                            request_identity = exact_identity;
                            upgraded_provisional = true;
                        } else {
                            self.fail("The dataset publication changed while it was opening; refresh the dataset catalogue");
                            self.rescan_datasets(false);
                            return;
                        }
                    }
                    let annotations = self.resources.annotations();
                    let layers = descriptor.layers.clone();
                    self.constrain_layout_to_shape(descriptor.voxel_shape_xyz);
                    self.resources.workspace().geometry_loaded(
                        Some(descriptor.voxel_shape_xyz),
                        descriptor.voxel_spacing_xyz,
                        descriptor.spatial_units_xyz.clone(),
                        descriptor.pyramid_shapes_xyz.clone(),
                    );
                    self.resources
                        .workspace()
                        .time_axis_loaded(descriptor.timepoint_count);
                    if !self.resources.runtime().navigation_seeded() {
                        let center = descriptor
                            .voxel_shape_xyz
                            .map(|extent| (f64::from(extent.saturating_sub(1))) * 0.5);
                        self.resources.workspace().commands().dispatch(
                            DatasetCommand::NavigationMoved {
                                focus: center,
                                crosshair: center.map(|value| value.floor() as u32),
                            },
                        );
                        self.resources
                            .workspace()
                            .zoom_restored(PerPlane::from_fn(|_| 1.0));
                        self.resources
                            .runtime()
                            .apply(crate::app::services::dataset_tab_session::DatasetRuntimeCommand::NavigationSeeded);
                        let z = self.resources.workspace().crosshair.get_untracked()[2];
                        self.resources.segmentation().apply(
                            crate::app::services::segmentation_store::SegmentationCommand::PropagationRangeStart(
                                z.saturating_sub(16),
                            ),
                        );
                        self.resources.segmentation().apply(
                            crate::app::services::segmentation_store::SegmentationCommand::PropagationRangeEnd(
                                z.saturating_add(16)
                                    .min(descriptor.voxel_shape_xyz[2].saturating_sub(1)),
                            ),
                        );
                        if descriptor.voxel_shape_xyz[2] > 1 {
                            self.resources.presentation().apply(
                                crate::app::services::presentation_store::PresentationCommand::PaneLayoutSelected(
                                    PanePreset::VolumeReview,
                                ),
                            );
                        }
                        let layout_identity = request_identity.clone();
                        request_animation_frame(move || {
                            if !self.workspace_requests.accepts(&layout_identity) {
                                return;
                            }
                            self.mark_layout_changed();
                            self.resources.runtime().apply(
                                crate::app::services::dataset_tab_session::DatasetRuntimeCommand::LayoutReadinessChanged(true),
                            );
                            self.request_volume();
                        });
                    }
                    self.cache_image_descriptor(descriptor);
                    self.resources.workspace().slice_windows_restored(
                        layers
                            .iter()
                            .flat_map(|layer| {
                                layer.channels.iter().map(move |channel| {
                                    (
                                        (layer.layer_id, channel.source_index),
                                        [channel.window_start, channel.window_end],
                                    )
                                })
                            })
                            .collect(),
                    );
                    let channel_colors = layers
                        .iter()
                        .flat_map(|layer| layer.channels.iter())
                        .map(|channel| channel.color_srgb)
                        .collect::<Vec<_>>();
                    self.resources.workspace().image_layers_loaded(layers);
                    self.apply_pending_image_view();

                    // Feature and channel metadata are fetched concurrently. If features won the
                    // race, repeat their automatic assignment now that channel colours are known.
                    let object_names = self
                        .resources
                        .measurements()
                        .object_layers()
                        .get_untracked()
                        .into_iter()
                        .map(|layer| layer.summary.name)
                        .collect::<Vec<_>>();
                    let object_colors = assign_distinct_colors(
                        object_names.iter().map(String::as_str),
                        channel_colors.iter().copied(),
                    );
                    for object in self
                        .resources
                        .measurements()
                        .object_layers()
                        .get_untracked()
                    {
                        self.dispatch_object(ObjectCommand::SetColor {
                            layer: object.id().clone(),
                            value: object_colors[&object.summary.name],
                        });
                    }

                    let annotation_layers = annotations.layers.get_untracked();
                    let annotation_keys = annotation_layers
                        .iter()
                        .map(|layer| format!("{}:{}", layer.id, layer.name))
                        .collect::<Vec<_>>();
                    let annotation_colors = assign_distinct_colors(
                        annotation_keys.iter().map(String::as_str),
                        channel_colors
                            .into_iter()
                            .chain(object_colors.values().copied()),
                    );
                    for (layer, key) in annotation_layers.iter().zip(&annotation_keys) {
                        annotations.change_style_color(layer.id, annotation_colors[key]);
                    }
                    if let Some(id) = annotations.layer.get_untracked() {
                        if let Some(style) = annotations.styles().get(&id) {
                            annotations.change_class_color(style.class_color);
                        }
                    }
                    self.try_apply_pending_shared_view();
                    if upgraded_provisional {
                        self.bootstrap_exact_dataset_services(dataset, false);
                    }
                }
                Err(message) => {
                    if self.workspace_requests.accepts_metadata(&request_identity) {
                        // Failed metadata cannot commit a staged snapshot. Release its
                        // scheduling authority so later direct 3D actions remain usable.
                        self.resources.presentation().apply(
                            crate::app::services::presentation_store::PresentationCommand::SharedViewStaged(None),
                        );
                        self.pending_image_view.set_value(None);
                        self.fail(message.to_string());
                    }
                }
            }
        });
    }
}
