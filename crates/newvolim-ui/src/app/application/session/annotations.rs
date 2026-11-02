//! Annotation feature operations.
use super::Session;
use crate::app::core::annotation_geometry::annotation_geometry;
use crate::app::features::annotations::placement::effective_placement;
use crate::app::services::annotation_store::AnnotationCommand;
use crate::app::services::http_client::{get_route, post_route};
use crate::app::services::measurement_store::LineProfileView;
use crate::plane_mapping::normalized_focus_xyz;
use crate::ui_capabilities::{PaneCapability as PanePreset, ToolCapability as AnnotationTool};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::OrthogonalPlane as Plane;
use newvolim_protocol::{
    AnnotationLayerKind, LandmarkData, LandmarkPosition, LandmarkSurfacePickRequest,
    LandmarkSurfaceTarget,
};
use newvolim_scene::authoring::{Annotation, Geometry, Plane as AnnotationPlane};

impl Session {
    pub(in crate::app) fn refresh_annotations(self) {
        self.annotation_mutations.refresh(
            Callback::new(move |()| self.request_volume()),
            Callback::new(move |()| self.update_busy()),
        );
    }

    pub(in crate::app) fn edit_selected_annotation(self, edit: impl FnOnce(&mut Annotation)) {
        let Some(id) = self.resources.annotations().selected.get_untracked() else {
            return;
        };
        let Some(mut annotation) = self
            .annotations
            .active()
            .into_iter()
            .find(|item| item.id == id)
        else {
            return;
        };
        edit(&mut annotation);
        self.annotations.remember();
        self.update_annotation(annotation);
    }

    pub(in crate::app) fn undo_annotations(self) {
        self.annotation_mutations
            .undo(Callback::new(move |()| self.request_volume()));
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
        let Some(context) = self.workspace_requests.context() else {
            return;
        };
        let Some(layer) = self
            .resources
            .workspace()
            .layers
            .get_untracked()
            .into_iter()
            .next()
        else {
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
                crate::app::services::presentation_store::PresentationCommand::PreviousPaneRemembered(Some(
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
            self.resources.measurements().apply(
                crate::app::services::measurement_store::MeasurementCommand::Profile(
                    crate::app::services::measurement_store::ProfileTransition::Open(
                        LineProfileView {
                            plane,
                            line,
                            level,
                            response: None,
                            loading: false,
                            error: Some("No enabled image channels to sample".into()),
                        },
                    ),
                ),
            );
            return;
        }
        let measurements = self.resources.measurements();
        let generation = measurements.profile_generation().wrapping_add(1);
        measurements.apply(
            crate::app::services::measurement_store::MeasurementCommand::Profile(
                crate::app::services::measurement_store::ProfileTransition::RequestStarted {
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
            ),
        );
        let path = newvolim_api_contracts::endpoints::DatasetPlanePath {
            dataset: context.dataset().to_owned(),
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
            let result = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::DatasetPlaneProfile,
            >(context.origin(), &path, &query)
            {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            if !context.accepts() || measurements.profile_generation() != generation {
                return;
            }
            measurements.apply(
                crate::app::services::measurement_store::MeasurementCommand::Profile(
                    crate::app::services::measurement_store::ProfileTransition::RequestFinished {
                        generation,
                        result: result.map_err(|message| message.to_string()),
                    },
                ),
            );
        });
    }

    pub(in crate::app) fn close_line_profile(self) {
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Profile(
                crate::app::services::measurement_store::ProfileTransition::Close,
            ),
        );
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
                crate::app::services::presentation_store::PresentationCommand::PreviousPaneRemembered(None),
            );
        }
    }

    pub(in crate::app) fn refresh_line_profile(self) {
        if let Some(profile) = self.resources.measurements().line_profile().get_untracked() {
            self.request_line_profile(profile.plane, profile.line, profile.level);
        }
    }

    pub(in crate::app) fn create_annotation_layer(self, name: String) {
        self.annotation_mutations
            .create_layer(name, AnnotationLayerKind::Annotation);
    }

    pub(in crate::app) fn create_landmark_layer(self, name: String) {
        self.annotation_mutations
            .create_layer(name, AnnotationLayerKind::Landmark);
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
            .annotations
            .active()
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
        let pose_key = self
            .render_lifecycle
            .presentation_key(self.current_scientific_scene());
        let Some(dataset) = self.identity.dataset().get_untracked() else {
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
            focus_xyz: Some(normalized_focus_xyz(
                self.render_lifecycle.effective_focus(),
                shape,
            )),
            targets,
        };
        let origin = self.identity.origin().get_untracked();
        let Some(request_identity) = self.workspace_requests.identity() else {
            return;
        };
        let annotations = self.resources.annotations();
        annotations.change_landmark_pick_state(true);
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::LandmarksSurfacePick,
            >(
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
                || self.identity.dataset().get_untracked().as_ref() != Some(&dataset)
                || self
                    .render_lifecycle
                    .presentation_key(self.current_scientific_scene())
                    != pose_key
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
        if self
            .annotation_mutations
            .selected_layer_requires_removal_confirmation()
            && !window()
                .confirm_with_message(
                    "Unsaved annotations in this layer will be lost. Remove it from the session?",
                )
                .unwrap_or(false)
        {
            return;
        }
        self.annotation_mutations
            .remove_layer(Callback::new(move |()| self.request_volume()));
    }

    pub(in crate::app) fn add_annotation(self, annotation: Annotation) {
        self.annotation_mutations
            .add(annotation, Callback::new(move |()| self.request_volume()));
    }

    pub(in crate::app) fn update_annotation(self, annotation: Annotation) {
        self.annotation_mutations
            .update(annotation, Callback::new(move |()| self.request_volume()));
    }

    pub(in crate::app) fn delete_annotation(self, id: u64) {
        self.annotation_mutations
            .delete(id, Callback::new(move |()| self.request_volume()));
    }

    pub(in crate::app) fn save_annotations(self) {
        self.annotation_mutations.save();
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
        self.annotation_mutations.save_roi(
            Callback::new(move |()| self.request_volume()),
            Callback::new(move |()| self.update_busy()),
        );
    }

    pub(in crate::app) fn import_annotation_roi(self, name: String) {
        self.annotation_mutations
            .import_roi(name, Callback::new(move |()| self.request_volume()));
    }

    pub(in crate::app) fn import_annotations(self, text: String) {
        self.annotation_mutations
            .import_geojson(text, Callback::new(move |()| self.request_volume()));
    }

    pub(in crate::app) fn annotation_action(self, suffix: String) {
        self.annotation_mutations.action(
            suffix,
            Callback::new(move |()| self.request_volume()),
            Callback::new(move |()| self.update_busy()),
        );
    }
}
