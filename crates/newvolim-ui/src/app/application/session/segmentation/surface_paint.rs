//! Authoring strokes capture the displayed scientific scene, never display RGB.
use super::{proofread_controller::ProofreadEditFailure, Session};
use crate::app::{
    core::render_identity::VolumePresentationKey,
    features::labels::proofread::{typed_display_entity, SurfacePaintMode},
    services::{
        feature_store::{LabelCommand, LayerId, ProofreadCommand},
        measurement_store::{MeasurementCommand, ProofreadTransition},
        render_store::BrowserRendererStatus,
    },
};
use crate::{
    label_presentation::Label3dMode, plane_mapping::normalized_focus_xyz,
    workspace_presentation::Renderer,
};
use leptos::prelude::*;
use newvolim_protocol::{
    LabelSurfacePaintRequest, LabelSurfacePaintTarget, LandmarkSurfacePickRequest,
    LandmarkSurfaceTarget, TileDisplayRecipe,
};

#[derive(Clone)]
pub(in crate::app) struct SurfacePaintDraft {
    pub request: LabelSurfacePaintRequest,
    pub label: String,
    key: VolumePresentationKey,
    mode: SurfacePaintMode,
}
impl Session {
    pub(in crate::app) fn begin_surface_paint(
        self,
        pixel: [u32; 2],
        extent: [u32; 2],
        diameter_pixels: f64,
    ) -> Result<SurfacePaintDraft, String> {
        if self.readonly() {
            return Err("This dataset is read-only".into());
        }
        if !self
            .resources
            .presentation()
            .image_volume_visible()
            .get_untracked()
        {
            return Err("Enable image volumes to paint a visible image isosurface".into());
        }
        let layer = self
            .proofread
            .layer()
            .ok_or("Create or choose a label layer first")?;
        if self
            .resources
            .measurements()
            .proofread()
            .with_untracked(|s| {
                s.target_layer
                    .as_ref()
                    .is_some_and(|wanted| wanted.as_str() != layer.summary.name)
            })
        {
            return Err("Wait for the selected annotation layer to load".into());
        }
        if layer.summary.has_segment_map {
            return Err(
                "Surface painting needs a dense label layer; create a new annotation layer".into(),
            );
        }
        let key = self
            .render_lifecycle
            .presentation_key(self.current_scientific_scene());
        match self.resources.presentation().renderer().get_untracked() {
            Renderer::Server => {
                if self
                    .resources
                    .render()
                    .presentation()
                    .presented_key()
                    .get_untracked()
                    .as_ref()
                    != Some(&key)
                {
                    return Err("Wait for the volume view to settle before painting".into());
                }
            }
            Renderer::Browser => {
                if self.resources.render().browser_status().get_untracked()
                    != BrowserRendererStatus::Presented
                    || self
                        .resources
                        .render()
                        .browser_presented_key()
                        .get_untracked()
                        .as_ref()
                        != Some(&key)
                {
                    return Err("Wait for the volume view to settle before painting".into());
                }
            }
        }
        let (busy, mode, conflict) = self
            .resources
            .measurements()
            .proofread()
            .with_untracked(|s| (s.busy, s.surface_paint_mode, s.paint_conflict));
        if busy {
            return Err("The previous edit is still being saved".into());
        }
        let target = match mode {
            SurfacePaintMode::NewObject => LabelSurfacePaintTarget::NewObject,
            SurfacePaintMode::Erase => LabelSurfacePaintTarget::Background,
            SurfacePaintMode::Sample => LabelSurfacePaintTarget::PickAtStart,
            SurfacePaintMode::Selected => {
                let id = self
                    .proofread
                    .selected_id()
                    .ok_or("Select an annotation to extend, or choose New object")?;
                let entity = typed_display_entity(
                    &layer.summary,
                    id,
                    self.resources.workspace().timepoint.get_untracked(),
                )
                .ok_or("The selected annotation has no writable identity")?;
                LabelSurfacePaintTarget::Entity { entity }
            }
        };
        let layers = self.resources.workspace().layers.get_untracked();
        let exclusions = self
            .resources
            .workspace()
            .volume_channel_exclusions
            .get_untracked();
        let targets = self
            .resources
            .workspace()
            .volume_channel_isosurfaces
            .get_untracked()
            .into_iter()
            .filter_map(|((layer_id, channel), isosurface_value)| {
                if exclusions.contains(&(layer_id, channel)) {
                    return None;
                }
                let image = layers
                    .iter()
                    .find(|l| l.layer_id == layer_id && l.visible)?;
                image
                    .channels
                    .iter()
                    .find(|c| c.source_index == channel && c.enabled)?;
                Some(LandmarkSurfaceTarget {
                    layer_id,
                    channel,
                    isosurface_value,
                })
            })
            .collect::<Vec<_>>();
        if !targets.iter().any(|t| t.layer_id == 0) {
            return Err("Set a visible reference-image channel to Isosurface first".into());
        }
        if targets.len() > 4 {
            return Err("Surface painting supports up to four visible isosurfaces".into());
        }
        let shape = self
            .resources
            .workspace()
            .voxel_shape
            .get_untracked()
            .ok_or("The image grid is not loaded")?;
        let camera = self.resources.presentation().camera().get_untracked();
        let view = LandmarkSurfacePickRequest {
            request_id: format!("surface-paint-{}", js_sys::Date::now()),
            width: extent[0],
            height: extent[1],
            pixel,
            orientation: camera.orientation,
            zoom: camera.zoom,
            focus_xyz: Some(normalized_focus_xyz(
                self.render_lifecycle.effective_focus(),
                shape,
            )),
            targets,
        };
        let recipe = TileDisplayRecipe::from_layers(
            &layers,
            &self.resources.workspace().slice_windows.get_untracked(),
        );
        Ok(SurfacePaintDraft {
            request: LabelSurfacePaintRequest {
                expected_revision: self.proofread.revision(&layer.summary.name),
                timepoint: self.resources.workspace().timepoint.get_untracked(),
                target,
                view,
                recipe: Some(recipe),
                diameter_pixels,
                points: vec![[f64::from(pixel[0]) + 0.5, f64::from(pixel[1]) + 0.5]],
                conflict_policy: conflict,
                depth_scale: self.current_scientific_scene().depth_scale,
            },
            label: layer.summary.name,
            key,
            mode,
        })
    }
    pub(in crate::app) fn commit_surface_paint(self, draft: SurfacePaintDraft) {
        if self.readonly()
            || self
                .render_lifecycle
                .presentation_key(self.current_scientific_scene())
                != draft.key
            || self
                .proofread
                .layer()
                .is_none_or(|l| l.summary.name != draft.label)
        {
            self.proofread.message("The view changed; stroke cancelled");
            return;
        }
        let name = draft.label;
        let mode = draft.mode;
        self.resources
            .measurements()
            .apply(MeasurementCommand::Proofread(
                ProofreadTransition::OperationStarted(Some("Saving surface stroke…".into())),
            ));
        self.proofread.paint_surface(
            name.clone(),
            draft.request,
            move |result: Result<newvolim_protocol::LabelPaintResponse, ProofreadEditFailure>| {
                match result {
                    Ok(response) => {
                        self.dispatch_proofread(ProofreadCommand::SetSegmentMapRevision {
                            layer: LayerId::new(name.clone()),
                            revision: response.revision,
                        });
                        self.select_proof_segment(name.clone(), response.target_id);
                        self.dispatch_label(LabelCommand::SetVisible {
                            layer: LayerId::new(name.clone()),
                            value: true,
                        });
                        self.dispatch_label(LabelCommand::SetAll3dMode {
                            layer: LayerId::new(name.clone()),
                            value: Label3dMode::Filled { shaded: false },
                        });
                        if mode == SurfacePaintMode::NewObject && response.target_id != 0 {
                            self.resources
                                .measurements()
                                .apply(MeasurementCommand::Proofread(
                                    ProofreadTransition::SurfacePaintModeSet(
                                        SurfacePaintMode::Selected,
                                    ),
                                ));
                        }
                        self.refresh_segment_maps(false);
                        self.dispatch_proofread(ProofreadCommand::ContentChanged {
                            layer: LayerId::new(name.clone()),
                        });
                        self.proofread
                            .message(format!("Painted {} voxels", response.changed));
                    }
                    Err(e) => self.proof_failed(&name, "Surface paint", e),
                }
            },
        );
    }
    pub(in crate::app) fn create_surface_paint_layer(self, name: String) {
        if self.readonly() {
            self.proofread.message("This dataset is read-only");
            return;
        }
        self.resources
            .measurements()
            .apply(MeasurementCommand::Proofread(
                ProofreadTransition::OperationStarted(Some("Creating annotation layer…".into())),
            ));
        self.proofread.create_paint_layer(
            name,
            move |result: Result<newvolim_protocol::LabelSummary, ProofreadEditFailure>| {
                match result {
                    Ok(layer) => {
                        self.resources
                            .measurements()
                            .apply(MeasurementCommand::Proofread(
                                ProofreadTransition::LayerSelected {
                                    layer: LayerId::new(layer.name.clone()),
                                },
                            ));
                        self.resources
                            .measurements()
                            .apply(MeasurementCommand::Proofread(
                                ProofreadTransition::SurfacePaintModeSet(
                                    SurfacePaintMode::NewObject,
                                ),
                            ));
                        self.refresh_features();
                        self.proofread.set_tool(Some(
                            crate::app::features::labels::proofread::ProofTool::SurfacePaint,
                        ));
                        self.proofread.message(format!("Created {}", layer.name));
                    }
                    Err(e) => self.proof_failed("", "Create layer", e),
                }
            },
        );
    }
}
