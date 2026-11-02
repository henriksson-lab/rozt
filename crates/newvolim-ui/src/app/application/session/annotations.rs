//! Annotation feature operations.
use super::Session;
use crate::api::{self as api, OrthogonalPlane as Plane};
use crate::api::{
    normalized_focus_xyz, AnnotationLayer, AnnotationLayerCreateRequest, AnnotationLayerKind,
    Axis3, LandmarkCoordinateSpace, LandmarkCoordinateSystem, LandmarkData, LandmarkPosition,
    LandmarkSurfacePickRequest, LandmarkSurfaceTarget,
};
use crate::app::features::annotations::placement::effective_placement;
use crate::app::http_client::{delete_route, get_route, post_route, put_route, put_route_binary};
use crate::app::services::annotation_store::{
    AnnotationCommand, AnnotationDomainStore, AnnotationViewStyle,
};
use crate::app::services::measurement_store::LineProfileView;
use crate::app::view::raw_plane_components::annotation_geometry;
use crate::overlay_colors::assign_distinct_colors;
use crate::ui_capabilities::{PaneCapability as PanePreset, ToolCapability as AnnotationTool};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_scene::qupath::{Annotation, Geometry, Plane as AnnotationPlane};
use std::collections::HashMap;

impl Session {
    pub(in crate::app) fn refresh_annotations(self) {
        let annotations_enabled =
            crate::ui_capabilities::compiled(crate::ui_capabilities::UiCapability::Overlay(
                crate::ui_capabilities::OverlayCapability::Annotations,
            ));
        let landmarks_enabled =
            crate::ui_capabilities::compiled(crate::ui_capabilities::UiCapability::Overlay(
                crate::ui_capabilities::OverlayCapability::Landmarks,
            ));
        if !annotations_enabled && !landmarks_enabled {
            return;
        }
        let Some(dataset) = self.annotation_dataset_id() else {
            return;
        };
        if annotations_enabled {
            self.refresh_peer_annotations();
        }
        let origin = self.origin.get_untracked();
        let annotation_dataset = dataset.clone();
        let annotations = self.resources.annotations();
        let Some(request_identity) = self.workspace_requests.identity() else {
            return;
        };
        let Some(resource_token) = self.resources.begin_request("annotations") else {
            return;
        };
        annotations.change_loading_state(true);
        annotations.change_loading_progress(None);
        self.update_busy();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = api::route_target::<newvolim_api_contracts::endpoints::AnnotationsLayers>(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: annotation_dataset.clone(),
                },
                &empty,
            );
            match match target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            } {
                Ok(mut layers) => {
                    if !self.workspace_requests.accepts_resource(
                        &request_identity,
                        "annotations",
                        resource_token,
                    ) || self.annotation_dataset_id().as_ref() != Some(&annotation_dataset)
                    {
                        return;
                    }
                    layers.retain(|layer| match layer.kind {
                        AnnotationLayerKind::Annotation => annotations_enabled,
                        AnnotationLayerKind::Landmark => landmarks_enabled,
                    });
                    // A tab switch retains unsaved annotation layers in memory. Fresh server
                    // metadata may update clean layers, but must never replace a dirty local
                    // layer merely because its tab was inactive while this request ran.
                    let mut dirty = annotations
                        .layers
                        .get_untracked()
                        .into_iter()
                        .filter(|layer| {
                            layer.dirty
                                && match layer.kind {
                                    AnnotationLayerKind::Annotation => annotations_enabled,
                                    AnnotationLayerKind::Landmark => landmarks_enabled,
                                }
                        })
                        .map(|layer| (layer.id, layer))
                        .collect::<HashMap<_, _>>();
                    for layer in &mut layers {
                        if let Some(local) = dirty.remove(&layer.id) {
                            if !layer.dirty {
                                *layer = local;
                            }
                        }
                    }
                    layers.extend(dirty.into_values());
                    for layer in &mut layers {
                        layer.visible = self.annotation_visible_for(
                            &annotations.instance.get_untracked(),
                            layer.id,
                            layer.visible,
                        );
                    }

                    let annotation_count = layers.iter().map(|layer| layer.annotations.len()).sum();
                    let has_annotations = layers
                        .iter()
                        .any(|layer| layer.visible && !layer.annotations.is_empty());
                    let active = annotations.layer.get_untracked();
                    if let Some(id) = active {
                        let current = self.current_annotation_style();
                        annotations.change_style(id, current);
                    }
                    let color_keys = layers
                        .iter()
                        .map(|layer| format!("{}:{}", layer.id, layer.name))
                        .collect::<Vec<_>>();
                    let defaults = assign_distinct_colors(
                        color_keys.iter().map(String::as_str),
                        self.reserved_overlay_colors(),
                    );
                    for (layer, key) in layers.iter().zip(&color_keys) {
                        annotations.ensure_style(
                            layer.id,
                            AnnotationViewStyle {
                                class_color: defaults[key],
                                ..AnnotationViewStyle::default()
                            },
                        );
                    }
                    self.select_annotation_layer_store(
                        annotations,
                        active
                            .filter(|id| {
                                layers.iter().any(|layer| {
                                    layer.id == *id
                                        && (layer.kind == AnnotationLayerKind::Landmark)
                                            == (annotations.editor_active.get_untracked() == 0)
                                })
                            })
                            .or_else(|| {
                                layers
                                    .iter()
                                    .find(|layer| {
                                        (layer.kind == AnnotationLayerKind::Landmark)
                                            == (annotations.editor_active.get_untracked() == 0)
                                    })
                                    .map(|layer| layer.id)
                            }),
                    );
                    annotations.load_layers(layers);
                    annotations.change_loading_progress(Some(annotation_count));
                    if has_annotations
                        && self
                            .resources
                            .workspace()
                            .voxel_shape
                            .get_untracked()
                            .is_some_and(|shape| shape[2] > 1)
                    {
                        self.request_volume();
                    }
                    request_animation_frame(move || {
                        request_animation_frame(move || {
                            if self.workspace_requests.accepts_resource(
                                &request_identity,
                                "annotations",
                                resource_token,
                            ) && self.annotation_dataset_id().as_ref()
                                == Some(&annotation_dataset)
                            {
                                annotations.change_loading_state(false);
                                annotations.change_loading_progress(None);
                                self.update_busy();
                            }
                        })
                    });
                }
                Err(message) => {
                    if self.workspace_requests.accepts_resource(
                        &request_identity,
                        "annotations",
                        resource_token,
                    ) && self.annotation_dataset_id().as_ref() == Some(&annotation_dataset)
                    {
                        annotations.change_loading_state(false);
                        annotations.change_loading_progress(None);
                        self.update_busy();
                        self.fail(message.to_string());
                    }
                }
            }
        });
        let origin = self.origin.get_untracked();
        let annotations = self.resources.annotations();
        let request_identity = self.workspace_requests.identity();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = api::route_target::<newvolim_api_contracts::endpoints::AnnotationsRoiTables>(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetPath { dataset },
                &empty,
            );
            if let Ok(tables) = match target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            } {
                if request_identity
                    .as_ref()
                    .is_some_and(|identity| self.workspace_requests.accepts(identity))
                {
                    annotations.load_roi_tables(tables);
                }
            }
        });
    }

    fn set_annotation_layer_for_store(
        self,
        annotations: AnnotationDomainStore,
        dataset: &str,
        mut updated: AnnotationLayer,
    ) {
        annotations.upsert_peer_layer(dataset.to_string(), updated.clone());
        if self.annotation_dataset_id().as_deref() != Some(dataset) {
            return;
        }
        let key = format!(
            "annotation:{}:{}",
            annotations.instance.get_untracked(),
            updated.id
        );
        updated.visible = annotations
            .visibility
            .get_untracked()
            .get(&key)
            .copied()
            .unwrap_or(updated.visible);
        annotations.upsert_layer(updated);
    }

    /// Colours already carrying meaning in the current dataset. New analysis overlays are
    /// allocated around these rather than starting from a fixed yellow or cyan.
    pub(in crate::app) fn reserved_overlay_colors(self) -> Vec<[u8; 3]> {
        let mut colors = self
            .resources
            .workspace()
            .layers
            .get_untracked()
            .into_iter()
            .flat_map(|layer| layer.channels)
            .map(|channel| channel.color_srgb)
            .collect::<Vec<_>>();
        colors.extend(
            self.resources
                .measurements()
                .object_layers()
                .get_untracked()
                .into_iter()
                .map(|layer| layer.color),
        );
        colors.extend(
            self.resources
                .annotations()
                .styles()
                .values()
                .map(|style| style.class_color),
        );
        colors
    }

    pub(in crate::app) fn active_annotations(self) -> Vec<Annotation> {
        let id = self.resources.annotations().layer.get_untracked();
        self.resources
            .annotations()
            .layers
            .get_untracked()
            .into_iter()
            .find(|layer| Some(layer.id) == id)
            .map(|layer| layer.annotations)
            .unwrap_or_default()
    }

    pub(in crate::app) fn current_annotation_style(self) -> AnnotationViewStyle {
        self.current_annotation_style_for(self.resources.annotations())
    }

    fn current_annotation_style_for(
        self,
        annotations: AnnotationDomainStore,
    ) -> AnnotationViewStyle {
        AnnotationViewStyle {
            class: annotations.class.get(),
            class_color: annotations.class_color.get(),
            object_type: annotations.object_type.get(),
            stroke_width: annotations.stroke_width.get(),
            dense_region: annotations.dense_region.get(),
            filter: annotations.filter.get(),
            world_radius: annotations.world_radius.get(),
            radius: annotations.radius.get(),
            class_radii: annotations.class_radii.get(),
            filled: annotations.filled.get(),
            color_by_class: annotations.color_by_class.get(),
            opacity: annotations.opacity.get(),
            point_size: annotations.point_size.get(),
            slab: annotations.slab.get(),
        }
    }

    pub(in crate::app) fn select_annotation_layer(self, next: Option<u64>) {
        self.select_annotation_layer_store(self.resources.annotations(), next);
    }

    fn select_annotation_layer_store(self, annotations: AnnotationDomainStore, next: Option<u64>) {
        let previous = annotations.layer.get_untracked();
        if previous == next {
            return;
        }
        if let Some(id) = previous {
            let style = self.current_annotation_style_for(annotations);
            annotations.change_style(id, style);
        }
        let style = next
            .and_then(|id| annotations.styles().get(&id).cloned())
            .unwrap_or_default();
        annotations.select_class(style.class);
        annotations.change_class_color(style.class_color);
        annotations.select_object_type(style.object_type);
        annotations.change_stroke_width(style.stroke_width);
        annotations.change_dense_region(style.dense_region);
        annotations.change_filter(style.filter);
        annotations.change_world_radius_mode(style.world_radius);
        annotations.change_radius(style.radius);
        annotations.restore_class_radii(style.class_radii);
        annotations.change_fill(style.filled);
        annotations.change_color_by_class(style.color_by_class);
        annotations.change_opacity(style.opacity);
        annotations.change_point_size(style.point_size);
        annotations.change_slab(style.slab);
        annotations.select_layer(next);
        annotations.dispatch(AnnotationCommand::SelectObject(None));
    }

    pub(in crate::app) fn edit_selected_annotation(self, edit: impl FnOnce(&mut Annotation)) {
        let Some(id) = self.resources.annotations().selected.get_untracked() else {
            return;
        };
        let Some(mut annotation) = self
            .active_annotations()
            .into_iter()
            .find(|item| item.id == id)
        else {
            return;
        };
        edit(&mut annotation);
        self.remember_annotations();
        self.update_annotation(annotation);
    }

    pub(in crate::app) fn remember_annotations(self) {
        let Some(layer) = self.resources.annotations().layer.get_untracked() else {
            return;
        };
        let rows = self.active_annotations();
        self.resources.annotations().remember_undo(layer, rows);
    }

    pub(in crate::app) fn undo_annotations(self) {
        let Some((layer, rows)) = self.resources.annotations().undo().last().cloned() else {
            return;
        };
        let Some(dataset) = self.annotation_dataset_id() else {
            return;
        };
        let origin = self.origin.get_untracked();
        let Some(request_identity) = self.workspace_requests.identity() else {
            return;
        };
        let annotations = self.resources.annotations();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target =
                api::route_target::<newvolim_api_contracts::endpoints::AnnotationsStateReplace>(
                    &origin,
                    &newvolim_api_contracts::endpoints::DatasetLayerPath {
                        dataset: dataset.clone(),
                        layer,
                    },
                    &empty,
                );
            match match target {
                Ok(target) => put_route(&target, &rows).await,
                Err(error) => Err(error.into()),
            } {
                Ok(updated) => {
                    if !self.workspace_requests.accepts(&request_identity) {
                        return;
                    }
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    annotations.pop_undo();
                    self.select_annotation_layer_store(annotations, Some(layer));
                    self.set_annotation_layer_for_store(annotations, &dataset, updated);
                    annotations.dispatch(AnnotationCommand::SelectObject(None));
                    self.clear_ui_error();
                    self.request_volume();
                }
                Err(message) => self.fail_workspace_request(&request_identity, message),
            }
        });
    }

    pub(in crate::app) fn finish_annotation_draft(self) {
        if self
            .annotation_image()
            .is_some_and(|i| i.layer_id != 0 || !effective_placement(&i).is_identity())
        {
            self.resources
                .annotations()
                .dispatch(AnnotationCommand::ClearDraft);
            self.fail("Use source-owned 3D landmarks to annotate a placed image; planar ROI drawing needs its native view");
            return;
        }
        let points = self.resources.annotations().draft.get_untracked();
        self.resources
            .annotations()
            .dispatch(AnnotationCommand::ClearDraft);
        let tool = self.resources.annotations().tool.get_untracked();
        let Some((geometry, is_ellipse)) = annotation_geometry(tool, &points) else {
            return;
        };
        let plane = self.resources.annotations().draft_plane.get_untracked();
        let cut = self.resources.workspace().crosshair.get_untracked()[plane.axes().2] as i32;
        self.add_annotation(Annotation {
            geometry,
            is_ellipse,
            plane: AnnotationPlane::at(
                cut,
                self.resources.workspace().timepoint.get_untracked() as i32,
            ),
            orthogonal_plane: plane,
            ..Annotation::default()
        });
    }

    pub(in crate::app) fn request_line_profile(
        self,
        plane: Plane,
        line: [[f64; 2]; 2],
        level: u32,
    ) {
        let (Some(dataset), Some(layer)) = (
            self.dataset.get_untracked(),
            self.resources
                .workspace()
                .layers
                .get_untracked()
                .into_iter()
                .next(),
        ) else {
            return;
        };
        if self
            .resources
            .workspace()
            .voxel_shape
            .get_untracked()
            .is_some_and(|shape| shape[2] == 1)
            && self.resources.presentation().pane_preset().get_untracked()
                != PanePreset::TwoDProfile
        {
            self.resources.presentation().apply(
                crate::app::PresentationCommand::PreviousPaneRemembered(Some(
                    self.resources.presentation().pane_preset().get_untracked(),
                )),
            );
            self.set_pane_preset(PanePreset::TwoDProfile);
        }
        let channels = layer
            .channels
            .iter()
            .filter(|channel| channel.enabled)
            .map(|channel| channel.source_index)
            .collect::<Vec<_>>();
        if channels.is_empty() {
            self.resources
                .measurements()
                .apply(crate::app::MeasurementCommand::Profile(
                    crate::app::ProfileTransition::Open(LineProfileView {
                        plane,
                        line,
                        level,
                        response: None,
                        loading: false,
                        error: Some("No enabled image channels to sample".into()),
                    }),
                ));
            return;
        }
        let generation = self
            .resources
            .measurements()
            .profile_generation()
            .wrapping_add(1);
        self.resources
            .measurements()
            .apply(crate::app::MeasurementCommand::Profile(
                crate::app::ProfileTransition::RequestStarted {
                    generation,
                    view: LineProfileView {
                        plane,
                        line,
                        level,
                        response: None,
                        loading: true,
                        error: None,
                    },
                },
            ));
        let origin = self.origin.get_untracked();
        let path = newvolim_api_contracts::endpoints::DatasetPlanePath {
            dataset,
            plane: plane.route_token().into(),
        };
        let query = newvolim_api_contracts::endpoints::PlaneProfileQuery {
            level,
            u0: line[0][0],
            v0: line[0][1],
            u1: line[1][0],
            v1: line[1][1],
            cut: self.resources.workspace().focus.get_untracked()[plane.axes().2],
            channels: channels
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(","),
        };
        spawn_local(async move {
            let result = match api::route_target::<
                newvolim_api_contracts::endpoints::DatasetPlaneProfile,
            >(&origin, &path, &query)
            {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            if self.resources.measurements().profile_generation() != generation {
                return;
            }
            self.resources
                .measurements()
                .apply(crate::app::MeasurementCommand::Profile(
                    crate::app::ProfileTransition::RequestFinished {
                        generation,
                        result: result.map_err(|message| message.to_string()),
                    },
                ));
        });
    }

    pub(in crate::app) fn close_line_profile(self) {
        self.resources
            .measurements()
            .apply(crate::app::MeasurementCommand::Profile(
                crate::app::ProfileTransition::Close,
            ));
        self.resources
            .annotations()
            .dispatch(AnnotationCommand::ClearDraft);
        if self.resources.presentation().pane_preset().get_untracked() == PanePreset::TwoDProfile {
            self.set_pane_preset(
                self.resources
                    .presentation()
                    .previous_preset()
                    .unwrap_or(PanePreset::TwoDReview),
            );
            self.resources.presentation().apply(
                crate::app::PresentationCommand::PreviousPaneRemembered(None),
            );
        }
    }

    pub(in crate::app) fn refresh_line_profile(self) {
        if let Some(profile) = self.resources.measurements().line_profile().get_untracked() {
            self.request_line_profile(profile.plane, profile.line, profile.level);
        }
    }

    pub(in crate::app) fn create_annotation_layer(self, name: String) {
        let Some(dataset) = self.annotation_dataset_id() else {
            return;
        };
        let origin = self.origin.get_untracked();
        let Some(request_identity) = self.workspace_requests.identity() else {
            return;
        };
        let annotations = self.resources.annotations();
        spawn_local(async move {
            let body = AnnotationLayerCreateRequest {
                name,
                kind: AnnotationLayerKind::Annotation,
                coordinate_system: None,
            };
            let empty = newvolim_protocol::NoParameters {};
            let target =
                api::route_target::<newvolim_api_contracts::endpoints::AnnotationsLayerCreate>(
                    &origin,
                    &newvolim_api_contracts::endpoints::DatasetPath {
                        dataset: dataset.clone(),
                    },
                    &empty,
                );
            match match target {
                Ok(target) => post_route(&target, &body).await,
                Err(error) => Err(error.into()),
            } {
                Ok(layer) => {
                    if !self.workspace_requests.accepts(&request_identity) {
                        return;
                    }
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    let key = format!("{}:{}", layer.id, layer.name);
                    let color = assign_distinct_colors(
                        std::iter::once(key.as_str()),
                        self.reserved_overlay_colors(),
                    )[&key];
                    annotations.change_style(
                        layer.id,
                        AnnotationViewStyle {
                            class_color: color,
                            ..AnnotationViewStyle::default()
                        },
                    );
                    self.select_annotation_layer_store(annotations, Some(layer.id));
                    self.set_annotation_layer_for_store(annotations, &dataset, layer);
                    self.clear_ui_error();
                }
                Err(message) => self.fail_workspace_request(&request_identity, message),
            }
        });
    }

    pub(in crate::app) fn create_landmark_layer(self, name: String) {
        let Some(dataset) = self.annotation_dataset_id() else {
            return;
        };
        let dimensions = if self
            .resources
            .workspace()
            .voxel_shape
            .get_untracked()
            .is_some_and(|shape| shape[2] > 1)
        {
            3
        } else {
            2
        };
        let axes = if dimensions == 3 {
            vec![Axis3::X, Axis3::Y, Axis3::Z]
        } else {
            vec![Axis3::X, Axis3::Y]
        };
        let coordinate_system = LandmarkCoordinateSystem {
            id: format!("dataset:{dataset}:level-zero-voxel-centres"),
            dataset_id: dataset.clone(),
            source_revision: self
                .annotation_image()
                .map(|i| i.source_revision)
                .unwrap_or_default(),
            axes,
            // The numbers are intrinsic voxel-centre indices, not physical lengths.  Physical
            // axis units remain available from the dataset transform and are applied when the
            // landmark is projected into the render scene.
            units: vec![None; dimensions],
            space: LandmarkCoordinateSpace::LevelZeroVoxelCenter,
        };
        let origin = self.origin.get_untracked();
        let Some(request_identity) = self.workspace_requests.identity() else {
            return;
        };
        let annotations = self.resources.annotations();
        spawn_local(async move {
            let body = AnnotationLayerCreateRequest {
                name,
                kind: AnnotationLayerKind::Landmark,
                coordinate_system: Some(coordinate_system),
            };
            let empty = newvolim_protocol::NoParameters {};
            let target =
                api::route_target::<newvolim_api_contracts::endpoints::AnnotationsLayerCreate>(
                    &origin,
                    &newvolim_api_contracts::endpoints::DatasetPath {
                        dataset: dataset.clone(),
                    },
                    &empty,
                );
            match match target {
                Ok(target) => post_route(&target, &body).await,
                Err(error) => Err(error.into()),
            } {
                Ok(layer) => {
                    if !self.workspace_requests.accepts(&request_identity) {
                        return;
                    }
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    let key = format!("{}:{}", layer.id, layer.name);
                    let color = assign_distinct_colors(
                        std::iter::once(key.as_str()),
                        self.reserved_overlay_colors(),
                    )[&key];
                    annotations.change_style(
                        layer.id,
                        AnnotationViewStyle {
                            class_color: color,
                            point_size: 13.0,
                            slab: 8.0,
                            ..AnnotationViewStyle::default()
                        },
                    );
                    self.select_annotation_layer_store(annotations, Some(layer.id));
                    self.set_annotation_layer_for_store(annotations, &dataset, layer);
                    annotations
                        .dispatch(AnnotationCommand::SelectTool(AnnotationTool::LandmarkPlace));
                    self.clear_ui_error();
                }
                Err(message) => self.fail_workspace_request(&request_identity, message),
            }
        });
    }

    pub(in crate::app) fn add_landmark(self, plane: Plane, at: [f64; 2]) {
        let Some(layer) = self
            .resources
            .annotations()
            .layers
            .get_untracked()
            .into_iter()
            .find(|layer| Some(layer.id) == self.resources.annotations().layer.get_untracked())
            .filter(|layer| layer.kind == AnnotationLayerKind::Landmark)
        else {
            self.fail("Select or create a landmark layer first");
            return;
        };
        let Some(coordinate_system) = layer.coordinate_system else {
            self.fail("The selected landmark layer has no coordinate-system metadata");
            return;
        };
        let cut = self.resources.workspace().crosshair.get_untracked()[plane.axes().2] as f64;
        let native_xyz = self.annotation_pointer_xyz(plane, at);
        let position = if coordinate_system.axes.len() == 2 {
            LandmarkPosition::D2 {
                coordinates: [native_xyz[0], native_xyz[1]],
            }
        } else {
            LandmarkPosition::D3 {
                coordinates: native_xyz,
            }
        };
        let name = self
            .resources
            .annotations()
            .landmark_next_name
            .get_untracked()
            .trim()
            .to_owned();
        let landmark_type = self
            .resources
            .annotations()
            .landmark_type
            .get_untracked()
            .trim()
            .to_owned();
        self.add_annotation(Annotation {
            geometry: Geometry::Point(at),
            plane: AnnotationPlane::at(
                cut.round() as i32,
                self.resources.workspace().timepoint.get_untracked() as i32,
            ),
            orthogonal_plane: plane,
            name: (!name.is_empty()).then_some(name),
            label: landmark_type.clone(),
            semantic: Some(newvolim_protocol::AnnotationSemantic::Landmark(
                LandmarkData {
                    landmark_id: String::new(),
                    coordinate_system,
                    position,
                    landmark_type: (!landmark_type.is_empty()).then_some(landmark_type),
                    description: None,
                    confidence: None,
                    enabled: true,
                },
            )),
            ..Annotation::default()
        });
    }

    pub(in crate::app) fn relocate_selected_landmark(self, plane: Plane, at: [f64; 2]) {
        let native = self.annotation_pointer_xyz(plane, at);
        let is_2d = self
            .active_annotations()
            .into_iter()
            .find(|a| Some(a.id) == self.resources.annotations().selected.get_untracked())
            .is_some_and(|a| {
                matches!(
                    a.semantic,
                    Some(newvolim_protocol::AnnotationSemantic::Landmark(
                        LandmarkData {
                            position: LandmarkPosition::D2 { .. },
                            ..
                        }
                    ))
                )
            });
        if is_2d {
            self.edit_selected_annotation(|item| {
                if let Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) =
                    item.semantic.as_mut()
                {
                    landmark.position = LandmarkPosition::D2 {
                        coordinates: [native[0], native[1]],
                    };
                    item.geometry = Geometry::Point([native[0], native[1]]);
                }
            });
        } else {
            self.relocate_selected_landmark_xyz(native);
        }
    }

    pub(in crate::app) fn add_landmark_xyz(self, voxel_xyz: [f64; 3]) {
        let Some(layer) = self
            .resources
            .annotations()
            .layers
            .get_untracked()
            .into_iter()
            .find(|layer| Some(layer.id) == self.resources.annotations().layer.get_untracked())
            .filter(|layer| layer.kind == AnnotationLayerKind::Landmark)
        else {
            self.fail("Select or create a landmark layer first");
            return;
        };
        let Some(coordinate_system) = layer.coordinate_system else {
            self.fail("The selected landmark layer has no coordinate-system metadata");
            return;
        };
        if coordinate_system.axes.len() != 3 {
            self.fail("A 3D surface cannot be stored in a two-dimensional landmark layer");
            return;
        }
        let name = self
            .resources
            .annotations()
            .landmark_next_name
            .get_untracked()
            .trim()
            .to_owned();
        let landmark_type = self
            .resources
            .annotations()
            .landmark_type
            .get_untracked()
            .trim()
            .to_owned();
        self.add_annotation(Annotation {
            geometry: Geometry::Point([voxel_xyz[0], voxel_xyz[1]]),
            plane: AnnotationPlane::at(
                voxel_xyz[2].round().max(0.0) as i32,
                self.resources.workspace().timepoint.get_untracked() as i32,
            ),
            orthogonal_plane: Plane::Xy,
            name: (!name.is_empty()).then_some(name),
            label: landmark_type.clone(),
            semantic: Some(newvolim_protocol::AnnotationSemantic::Landmark(
                LandmarkData {
                    landmark_id: String::new(),
                    coordinate_system,
                    position: LandmarkPosition::D3 {
                        coordinates: voxel_xyz,
                    },
                    landmark_type: (!landmark_type.is_empty()).then_some(landmark_type),
                    description: None,
                    confidence: None,
                    enabled: true,
                },
            )),
            ..Annotation::default()
        });
    }

    pub(in crate::app) fn relocate_selected_landmark_xyz(self, voxel_xyz: [f64; 3]) {
        self.edit_selected_annotation(|item| {
            let Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) =
                item.semantic.as_mut()
            else {
                return;
            };
            if landmark.coordinate_system.axes.len() != 3 {
                return;
            }
            landmark.position = LandmarkPosition::D3 {
                coordinates: voxel_xyz,
            };
            item.geometry = Geometry::Point([voxel_xyz[0], voxel_xyz[1]]);
            item.orthogonal_plane = Plane::Xy;
            item.plane.z = voxel_xyz[2].round().max(0.0) as i32;
        });
    }

    pub(in crate::app) fn request_landmark_surface_pick(self, pixel: [u32; 2], extent: [u32; 2]) {
        let owner_instance = self.resources.annotations().instance.get_untracked();
        let pose_key = self.frame_presentation_key();
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let Some(landmark_layer) = self
            .resources
            .annotations()
            .layers
            .get_untracked()
            .into_iter()
            .find(|layer| Some(layer.id) == self.resources.annotations().layer.get_untracked())
            .filter(|layer| layer.kind == AnnotationLayerKind::Landmark)
        else {
            self.fail("Select or create a landmark layer first");
            return;
        };
        if landmark_layer
            .coordinate_system
            .as_ref()
            .is_none_or(|coordinates| coordinates.axes.len() != 3)
        {
            self.fail("The selected landmark layer stores 2D coordinates and cannot receive a 3D surface point");
            return;
        }
        let isosurfaces = self
            .resources
            .workspace()
            .volume_channel_isosurfaces
            .get_untracked();
        let layers = self.resources.workspace().layers.get_untracked();
        let owner_id = self.annotation_image().map(|l| l.layer_id);
        let targets = isosurfaces
            .into_iter()
            .filter_map(|((layer_id, channel), isosurface_value)| {
                if owner_id != Some(layer_id) {
                    return None;
                }
                let layer = layers
                    .iter()
                    .find(|layer| layer.layer_id == layer_id && layer.visible)?;
                layer
                    .channels
                    .iter()
                    .find(|candidate| candidate.source_index == channel && candidate.enabled)?;
                Some(LandmarkSurfaceTarget {
                    layer_id,
                    channel,
                    isosurface_value,
                })
            })
            .collect::<Vec<_>>();
        if targets.is_empty() {
            self.fail(
                "Set at least one visible image channel to Isosurface, then click its surface",
            );
            return;
        }
        let Some(shape) = self.resources.workspace().voxel_shape.get_untracked() else {
            self.fail("The volume geometry is not loaded yet");
            return;
        };
        let generation = self.resources.annotations().bump_landmark_pick_generation();
        let request_id = format!("landmark-pick-{generation}");
        let relocate =
            self.resources.annotations().tool.get_untracked() == AnnotationTool::LandmarkRelocate;
        let request = LandmarkSurfacePickRequest {
            request_id: request_id.clone(),
            width: extent[0],
            height: extent[1],
            pixel,
            orientation: self
                .resources
                .presentation()
                .camera()
                .get_untracked()
                .orientation,
            zoom: self.resources.presentation().camera().get_untracked().zoom,
            focus_xyz: Some(normalized_focus_xyz(self.effective_volume_focus(), shape)),
            targets,
        };
        let origin = self.origin.get_untracked();
        let Some(request_identity) = self.workspace_requests.identity() else {
            return;
        };
        let annotations = self.resources.annotations();
        annotations.change_landmark_pick_state(true);
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = api::route_target::<newvolim_api_contracts::endpoints::LandmarksSurfacePick>(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: dataset.clone(),
                },
                &empty,
            );
            let result = match target {
                Ok(target) => post_route(&target, &request).await,
                Err(error) => Err(error.into()),
            };
            if !self.workspace_requests.accepts(&request_identity)
                || annotations.landmark_pick_generation() != generation
            {
                return;
            }
            annotations.change_landmark_pick_state(false);
            if annotations.instance.get_untracked() != owner_instance
                || self.dataset.get_untracked().as_ref() != Some(&dataset)
                || self.frame_presentation_key() != pose_key
            {
                return;
            }
            match result {
                Ok(hit) if hit.request_id == request_id => {
                    if relocate {
                        self.relocate_selected_landmark_xyz(hit.voxel_xyz);
                    } else {
                        self.add_landmark_xyz(hit.voxel_xyz);
                    }
                    annotations.dispatch(AnnotationCommand::SelectTool(
                        AnnotationTool::LandmarkSelect,
                    ));
                    self.set_ui_status(format!(
                        "Landmark placed at x {:.2}, y {:.2}, z {:.2}",
                        hit.voxel_xyz[0], hit.voxel_xyz[1], hit.voxel_xyz[2]
                    ));
                }
                Ok(_) => self.fail("Ignored a landmark pick reply for another request"),
                Err(message) => self.fail(format!("Landmark surface pick: {message}")),
            }
        });
    }

    pub(in crate::app) fn remove_annotation_layer(self) {
        let (Some(dataset), Some(id)) = (
            self.annotation_dataset_id(),
            self.resources.annotations().layer.get_untracked(),
        ) else {
            return;
        };
        let layer = self
            .resources
            .annotations()
            .layers
            .get_untracked()
            .into_iter()
            .find(|layer| layer.id == id);
        if layer.as_ref().is_some_and(|layer| layer.dirty)
            && !window()
                .confirm_with_message(
                    "Unsaved annotations in this layer will be lost. Remove it from the session?",
                )
                .unwrap_or(false)
        {
            return;
        }
        let origin = self.origin.get_untracked();
        let Some(request_identity) = self.workspace_requests.identity() else {
            return;
        };
        let annotations = self.resources.annotations();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target =
                api::route_target::<newvolim_api_contracts::endpoints::AnnotationsLayerDelete>(
                    &origin,
                    &newvolim_api_contracts::endpoints::DatasetLayerPath {
                        dataset: dataset.clone(),
                        layer: id,
                    },
                    &empty,
                );
            match match target {
                Ok(target) => delete_route(&target).await,
                Err(error) => Err(error.into()),
            } {
                Ok(_) => {
                    if !self.workspace_requests.accepts(&request_identity) {
                        return;
                    }
                    annotations.remove_peer_layer(dataset.clone(), id);
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    annotations.remove_layer(id);
                    self.select_annotation_layer_store(
                        annotations,
                        annotations
                            .layers
                            .get_untracked()
                            .iter()
                            .find(|layer| {
                                (layer.kind == AnnotationLayerKind::Landmark)
                                    == (annotations.editor_active.get_untracked() == 0)
                            })
                            .map(|layer| layer.id),
                    );
                    annotations.remove_style(id);
                    annotations.dispatch(AnnotationCommand::SelectObject(None));
                    annotations.remove_layer_undo(id);
                    self.clear_ui_error();
                    self.request_volume();
                }
                Err(message) => self.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn add_annotation(self, mut annotation: Annotation) {
        let Some(dataset) = self.annotation_dataset_id() else {
            return;
        };
        let origin = self.origin.get_untracked();
        let annotations = self.resources.annotations();
        let Some(request_identity) = self.workspace_requests.identity() else {
            return;
        };
        let Some(layer_id) = self.resources.annotations().layer.get_untracked() else {
            self.resources.annotations().queue_annotation(annotation);
            if self.resources.annotations().create_inflight() {
                return;
            }
            self.resources.annotations().change_creation_state(true);
            spawn_local(async move {
                let name = format!("manual_{}", js_sys::Date::now() as u64);
                let empty = newvolim_protocol::NoParameters {};
                let target =
                    api::route_target::<newvolim_api_contracts::endpoints::AnnotationsLayerCreate>(
                        &origin,
                        &newvolim_api_contracts::endpoints::DatasetPath {
                            dataset: dataset.clone(),
                        },
                        &empty,
                    );
                let body = AnnotationLayerCreateRequest {
                    name,
                    kind: AnnotationLayerKind::Annotation,
                    coordinate_system: None,
                };
                match match target {
                    Ok(target) => post_route(&target, &body).await,
                    Err(error) => Err(error.into()),
                } {
                    Ok(layer) => {
                        if !self.workspace_requests.accepts(&request_identity) {
                            return;
                        }
                        self.refresh_peer_annotations();
                        if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                            return;
                        }
                        self.select_annotation_layer_store(annotations, Some(layer.id));
                        self.set_annotation_layer_for_store(annotations, &dataset, layer);
                        let queued = annotations.queued();
                        annotations.restore_queued_annotations(Vec::new());
                        for item in queued {
                            self.add_annotation(item);
                        }
                    }
                    Err(message) => self.fail(message.to_string()),
                }
                if self.workspace_requests.accepts(&request_identity) {
                    annotations.change_creation_state(false);
                }
            });
            return;
        };
        self.remember_annotations();
        let Some(write_lock) = self.resources.annotation_write_lock(layer_id) else {
            return;
        };
        spawn_local(async move {
            let _write = write_lock.lock().await;
            if !self.workspace_requests.accepts(&request_identity) {
                return;
            }
            let id = layer_id;
            if annotation.semantic.is_none() {
                annotation.label = annotations.class.get_untracked();
                annotation.object_type = annotations.object_type.get_untracked();
            }
            annotation.dense_region = annotations.dense_region.get_untracked()
                && matches!(
                    &annotation.geometry,
                    Geometry::Polygon(_) | Geometry::MultiPolygon(_)
                );
            if matches!(
                &annotation.geometry,
                Geometry::LineString(_) | Geometry::MultiLineString(_)
            ) {
                annotation.stroke_width = annotations.stroke_width.get_untracked();
            }
            let empty = newvolim_protocol::NoParameters {};
            let target = api::route_target::<newvolim_api_contracts::endpoints::AnnotationsAdd>(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetLayerPath {
                    dataset: dataset.clone(),
                    layer: id,
                },
                &empty,
            );
            match match target {
                Ok(target) => post_route(&target, &annotation).await,
                Err(error) => Err(error.into()),
            } {
                Ok(stored) => {
                    if !self.workspace_requests.accepts(&request_identity) {
                        return;
                    }
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    annotations.add_annotation(id, stored.clone());
                    annotations.dispatch(AnnotationCommand::SelectObject(Some(stored.id)));
                    self.clear_ui_error();
                    self.request_volume();
                }
                Err(message) => self.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn update_annotation(self, annotation: Annotation) {
        let (Some(dataset), Some(layer)) = (
            self.annotation_dataset_id(),
            self.resources.annotations().layer.get_untracked(),
        ) else {
            return;
        };
        let origin = self.origin.get_untracked();
        let Some(request_identity) = self.workspace_requests.identity() else {
            return;
        };
        let annotations = self.resources.annotations();
        let Some(write_lock) = self.resources.annotation_write_lock(layer) else {
            return;
        };
        spawn_local(async move {
            let _write = write_lock.lock().await;
            let empty = newvolim_protocol::NoParameters {};
            let target = api::route_target::<newvolim_api_contracts::endpoints::AnnotationsUpdate>(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetAnnotationPath {
                    dataset: dataset.clone(),
                    layer,
                    id: annotation.id,
                },
                &empty,
            );
            match match target {
                Ok(target) => put_route(&target, &annotation).await,
                Err(error) => Err(error.into()),
            } {
                Ok(stored) => {
                    if !self.workspace_requests.accepts(&request_identity) {
                        return;
                    }
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    annotations.commit_annotation_edit(layer, stored);
                    self.clear_ui_error();
                    self.request_volume();
                }
                Err(message) => self.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn delete_annotation(self, id: u64) {
        let (Some(dataset), Some(layer)) = (
            self.annotation_dataset_id(),
            self.resources.annotations().layer.get_untracked(),
        ) else {
            return;
        };
        let origin = self.origin.get_untracked();
        self.remember_annotations();
        let Some(request_identity) = self.workspace_requests.identity() else {
            return;
        };
        let annotations = self.resources.annotations();
        let Some(write_lock) = self.resources.annotation_write_lock(layer) else {
            return;
        };
        spawn_local(async move {
            let _write = write_lock.lock().await;
            let empty = newvolim_protocol::NoParameters {};
            let target = api::route_target::<newvolim_api_contracts::endpoints::AnnotationsDelete>(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetAnnotationPath {
                    dataset: dataset.clone(),
                    layer,
                    id,
                },
                &empty,
            );
            match match target {
                Ok(target) => delete_route(&target).await,
                Err(error) => Err(error.into()),
            } {
                Ok(_) => {
                    if !self.workspace_requests.accepts(&request_identity) {
                        return;
                    }
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    annotations.remove_annotation(layer, id);
                    annotations.dispatch(AnnotationCommand::SelectObject(None));
                    self.clear_ui_error();
                    self.request_volume();
                }
                Err(message) => self.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn save_annotations(self) {
        let (Some(dataset), Some(layer)) = (
            self.annotation_dataset_id(),
            self.resources.annotations().layer.get_untracked(),
        ) else {
            return;
        };
        let Some(target) = self
            .resources
            .annotations()
            .layers
            .get_untracked()
            .into_iter()
            .find(|item| item.id == layer)
            .map(|item| item.save_target)
        else {
            return;
        };
        let origin = self.origin.get_untracked();
        let Some(request_identity) = self.workspace_requests.identity() else {
            return;
        };
        let annotations = self.resources.annotations();
        let Some(write_lock) = self.resources.annotation_write_lock(layer) else {
            return;
        };
        spawn_local(async move {
            let _write = write_lock.lock().await;
            if !self.workspace_requests.accepts(&request_identity) {
                return;
            }
            // Capture after prior queued mutations have committed.
            let saved_generation = annotations.layer_edit_generation(layer);
            let empty = newvolim_protocol::NoParameters {};
            let route = api::route_target::<newvolim_api_contracts::endpoints::AnnotationsSaveTo>(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetLayerPath {
                    dataset: dataset.clone(),
                    layer,
                },
                &empty,
            );
            let body = newvolim_protocol::AnnotationSaveTarget { target };
            match match route {
                Ok(route) => post_route(&route, &body).await,
                Err(error) => Err(error.into()),
            } {
                Ok(report) => {
                    if !self.workspace_requests.accepts(&request_identity) {
                        return;
                    }
                    self.refresh_peer_annotations();
                    annotations.mark_layer_saved(layer, saved_generation);
                    self.set_ui_status(format!(
                        "Saved {} annotations as {} to {}{}",
                        report.rows,
                        report.format,
                        report.target,
                        if report.flattened > 0 {
                            format!("; {} shapes reduced to boxes", report.flattened)
                        } else {
                            String::new()
                        }
                    ));
                    self.clear_ui_error();
                }
                Err(message) if self.workspace_requests.accepts(&request_identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn set_annotation_visibility(self, visible: bool) {
        let Some(layer) = self.resources.annotations().layer.get_untracked() else {
            return;
        };
        let key = format!(
            "annotation:{}:{}",
            self.resources.annotations().instance.get_untracked(),
            layer
        );
        self.resources
            .annotations()
            .change_visibility_entry(key, visible);
        self.resources
            .annotations()
            .change_layer_visibility(layer, visible);
        self.request_volume();
    }

    pub(in crate::app) fn save_annotation_roi(self) {
        let (Some(dataset), Some(layer)) = (
            self.annotation_dataset_id(),
            self.resources.annotations().layer.get_untracked(),
        ) else {
            return;
        };
        let origin = self.origin.get_untracked();
        let Some(request_identity) = self.workspace_requests.identity() else {
            return;
        };
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let route = api::route_target::<newvolim_api_contracts::endpoints::AnnotationsSaveRoi>(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetLayerPath {
                    dataset: dataset.clone(),
                    layer,
                },
                &empty,
            );
            match match route {
                Ok(route) => post_route(&route, &()).await,
                Err(error) => Err(error.into()),
            } {
                Ok(report) => {
                    if !self.workspace_requests.accepts(&request_identity) {
                        return;
                    }
                    self.refresh_peer_annotations();
                    self.set_ui_status(format!(
                        "ROI table saved to {}; {} shapes reduced to boxes",
                        report.target, report.flattened
                    ));
                    self.refresh_annotations();
                }
                Err(message) if self.workspace_requests.accepts(&request_identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn import_annotation_roi(self, name: String) {
        let Some(dataset) = self.annotation_dataset_id() else {
            return;
        };
        let origin = self.origin.get_untracked();
        let Some(request_identity) = self.workspace_requests.identity() else {
            return;
        };
        let annotations = self.resources.annotations();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let route = api::route_target::<newvolim_api_contracts::endpoints::AnnotationsRoiImport>(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetNamePath {
                    dataset: dataset.clone(),
                    name,
                },
                &empty,
            );
            match match route {
                Ok(route) => post_route(&route, &()).await,
                Err(error) => Err(error.into()),
            } {
                Ok(layer) => {
                    if !self.workspace_requests.accepts(&request_identity) {
                        return;
                    }
                    self.refresh_peer_annotations();
                    self.select_annotation_layer_store(annotations, Some(layer.id));
                    self.set_annotation_layer_for_store(annotations, &dataset, layer);
                    debug_assert_eq!(annotations.identity().workspace, request_identity.workspace);
                    self.clear_ui_error();
                    self.request_volume();
                }
                Err(message) if self.workspace_requests.accepts(&request_identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn import_annotations(self, text: String) {
        let (Some(dataset), Some(layer)) = (
            self.annotation_dataset_id(),
            self.resources.annotations().layer.get_untracked(),
        ) else {
            return;
        };
        let origin = self.origin.get_untracked();
        self.remember_annotations();
        let Some(request_identity) = self.workspace_requests.identity() else {
            return;
        };
        let annotations = self.resources.annotations();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let route =
                api::route_target::<newvolim_api_contracts::endpoints::AnnotationsGeojsonImport>(
                    &origin,
                    &newvolim_api_contracts::endpoints::DatasetLayerPath {
                        dataset: dataset.clone(),
                        layer,
                    },
                    &empty,
                );
            match match route {
                Ok(route) => put_route_binary(&route, text.into_bytes()).await,
                Err(error) => Err(error.into()),
            } {
                Ok(updated) => {
                    if !self.workspace_requests.accepts(&request_identity) {
                        return;
                    }
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    self.set_annotation_layer_for_store(annotations, &dataset, updated);
                    annotations.dispatch(AnnotationCommand::SelectObject(None));
                    self.clear_ui_error();
                    self.request_volume();
                }
                Err(message) => self.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn annotation_action(self, suffix: String) {
        let (Some(dataset), Some(layer)) = (
            self.annotation_dataset_id(),
            self.resources.annotations().layer.get_untracked(),
        ) else {
            return;
        };
        let origin = self.origin.get_untracked();
        self.remember_annotations();
        let Some(request_identity) = self.workspace_requests.identity() else {
            return;
        };
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let result = if suffix == "renest" {
                match api::route_target::<newvolim_api_contracts::endpoints::AnnotationsRenest>(
                    &origin,
                    &newvolim_api_contracts::endpoints::DatasetLayerPath {
                        dataset: dataset.clone(),
                        layer,
                    },
                    &empty,
                ) {
                    Ok(route) => post_route(&route, &()).await,
                    Err(error) => Err(error.into()),
                }
            } else if let Some(id) = suffix
                .strip_suffix("/detach")
                .and_then(|id| id.parse::<u64>().ok())
            {
                match api::route_target::<newvolim_api_contracts::endpoints::AnnotationsDetach>(
                    &origin,
                    &newvolim_api_contracts::endpoints::DatasetAnnotationPath {
                        dataset: dataset.clone(),
                        layer,
                        id,
                    },
                    &empty,
                ) {
                    Ok(route) => post_route(&route, &()).await,
                    Err(error) => Err(error.into()),
                }
            } else {
                Err(format!("unknown annotation action: {suffix}").into())
            };
            match result {
                Ok(_) => {
                    if !self.workspace_requests.accepts(&request_identity) {
                        return;
                    }
                    self.refresh_peer_annotations();
                    self.refresh_annotations();
                    self.clear_ui_error();
                }
                Err(message) if self.workspace_requests.accepts(&request_identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }
}
