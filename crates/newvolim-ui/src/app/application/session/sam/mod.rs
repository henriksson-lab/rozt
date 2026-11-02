//! SAM prompt and preview operations.
mod areas;
use super::Session;
use crate::app::core::sam_mask_raster::{rasterize_sam_mask_tiles, sam_prompts_can_preview};
use crate::app::core::workspace_request::WorkspaceRequestIdentity;
use crate::app::services::annotation_store::AnnotationCommand;
use crate::app::services::feature_store::FeatureCommand;
use crate::app::services::http_client::{
    delete_route, get_route, get_route_bytes, patch_route_binary, post_route, post_route_bytes,
};
use crate::app::services::segmentation_store::SegmentationDomainStore;
use crate::dataset_workspace::DatasetCommand;
use crate::overlay_colors::assign_distinct_colors;
use crate::ui_capabilities::PaneCapability as PanePreset;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{
    decode_sam_preview_binary, encode_sam_mask_patch, Axis3, PerPlane, SamAcceptMode,
    SamAcceptRequest, SamMaskMode, SamMaskPatch, SamMaskPatchHeader, SamMaskSessionCreate,
    SamMaskSessionRef, SamMaskShape, SamMaskStroke, SamMaskTileDescriptor, SamMaskTilePlanes,
    SamPreviewRequest, SamPromptSet, SamPropagationCommitRequest, SamPropagationCorrection,
    SamPropagationRequest, SamWorkAreaChannel, SamWorkAreaImageRecipe, SAM_MASK_TILE_SIDE,
};
use std::collections::{HashMap, HashSet};

use newvolim_protocol::OrthogonalPlane as Plane;

#[cfg(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam"))]
mod sam_adapter;

impl Session {
    pub(in crate::app) async fn sam_wire_prompts(
        self,
        identity: &WorkspaceRequestIdentity,
        segmentation: SegmentationDomainStore,
        origin: &str,
        dataset: &str,
        mut prompts: SamPromptSet,
    ) -> Result<SamPromptSet, String> {
        if prompts.mask_strokes.is_empty() {
            if segmentation.work_area().get_untracked().is_some() {
                prompts.mask_session =
                    segmentation
                        .mask_session()
                        .get_untracked()
                        .map(|session| SamMaskSessionRef {
                            id: session.id,
                            revision: session.revision,
                        });
                return Ok(prompts);
            }
            if let Some(session) = segmentation.mask_session().get_untracked() {
                let empty = newvolim_protocol::NoParameters {};
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::SamMaskSessionDelete,
                >(
                    origin,
                    &newvolim_api_contracts::endpoints::DatasetItemPath {
                        dataset: dataset.into(),
                        id: session.id,
                    },
                    &empty,
                )?;
                delete_route(&target)
                    .await
                    .map_err(|error| error.to_string())?;
                if !self.workspace_requests.accepts(identity) {
                    return Err("SAM workspace changed while preparing prompts".into());
                }
                segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::MaskSessionChanged(None));
                segmentation.apply(
                    crate::app::services::segmentation_store::SegmentationCommand::MaskTilesLoaded(
                        HashMap::new(),
                    ),
                );
            }
            prompts.mask_session = None;
            return Ok(prompts);
        }

        let shape = self
            .resources
            .workspace()
            .voxel_shape
            .get_untracked()
            .ok_or("image dimensions are unavailable for the SAM mask")?;
        let plane = segmentation
            .work_area()
            .get_untracked()
            .map(|area| area.plane)
            .unwrap_or(Plane::Xy);
        let (h_axis, v_axis, _) = plane.axes();
        let plane_shape = [shape[h_axis], shape[v_axis]];
        let wanted = rasterize_sam_mask_tiles(&prompts.mask_strokes, plane_shape);
        let mut state = segmentation.mask_session().get_untracked();
        if state.as_ref().is_some_and(|session| session.z != prompts.z) {
            if let Some(old) = state.take() {
                let empty = newvolim_protocol::NoParameters {};
                if let Ok(target) = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::SamMaskSessionDelete,
                >(
                    origin,
                    &newvolim_api_contracts::endpoints::DatasetItemPath {
                        dataset: dataset.into(),
                        id: old.id,
                    },
                    &empty,
                ) {
                    let _ = delete_route(&target).await;
                }
            }
            if !self.workspace_requests.accepts(identity) {
                return Err("SAM workspace changed while preparing prompts".into());
            }
            segmentation.apply(
                crate::app::services::segmentation_store::SegmentationCommand::MaskSessionChanged(
                    None,
                ),
            );
            segmentation.apply(
                crate::app::services::segmentation_store::SegmentationCommand::MaskTilesLoaded(
                    HashMap::new(),
                ),
            );
        }
        if state.is_none() {
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::SamMaskSessionCreate,
            >(
                origin,
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: dataset.into(),
                },
                &empty,
            )?;
            state = Some(
                post_route(&target, &SamMaskSessionCreate { z: prompts.z })
                    .await
                    .map_err(|error| error.to_string())?,
            );
            if !self.workspace_requests.accepts(identity) {
                return Err("SAM workspace changed while preparing prompts".into());
            }
            segmentation.apply(
                crate::app::services::segmentation_store::SegmentationCommand::MaskTilesLoaded(
                    HashMap::new(),
                ),
            );
        }
        let mut state = state.expect("SAM mask session was created");
        let previous = segmentation.mask_tiles();
        let mut changed = wanted
            .keys()
            .chain(previous.keys())
            .copied()
            .collect::<HashSet<_>>()
            .into_iter()
            .filter(|key| wanted.get(key) != previous.get(key))
            .collect::<Vec<_>>();
        changed.sort_unstable_by_key(|&(x, y)| (y, x));

        for keys in changed.chunks(256) {
            let mut tiles = Vec::with_capacity(keys.len());
            let mut planes = Vec::with_capacity(keys.len());
            for &(tile_x, tile_y) in keys {
                let width = plane_shape[0]
                    .saturating_sub(tile_x.saturating_mul(SAM_MASK_TILE_SIDE))
                    .min(SAM_MASK_TILE_SIDE);
                let height = plane_shape[1]
                    .saturating_sub(tile_y.saturating_mul(SAM_MASK_TILE_SIDE))
                    .min(SAM_MASK_TILE_SIDE);
                if width == 0 || height == 0 {
                    continue;
                }
                let bytes = ((u64::from(width) * u64::from(height) + 7) / 8) as usize;
                tiles.push(SamMaskTileDescriptor {
                    tile_x,
                    tile_y,
                    width,
                    height,
                });
                planes.push(wanted.get(&(tile_x, tile_y)).cloned().unwrap_or_else(|| {
                    SamMaskTilePlanes {
                        foreground: vec![0; bytes],
                        background: vec![0; bytes],
                    }
                }));
            }
            if tiles.is_empty() {
                continue;
            }
            let encoded = encode_sam_mask_patch(&SamMaskPatch {
                header: SamMaskPatchHeader {
                    expected_revision: state.revision,
                    z: prompts.z,
                    tile_size: SAM_MASK_TILE_SIDE,
                    tiles,
                },
                planes,
            })?;
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::SamMaskSessionEdit,
            >(
                origin,
                &newvolim_api_contracts::endpoints::DatasetItemPath {
                    dataset: dataset.into(),
                    id: state.id.clone(),
                },
                &empty,
            )?;
            match patch_route_binary(&target, encoded).await {
                Ok(next) if self.workspace_requests.accepts(identity) => state = next,
                Ok(_) => return Err("SAM workspace changed while preparing prompts".into()),
                Err(message) => {
                    if segmentation.work_area().get_untracked().is_none() {
                        if let Ok(target) = crate::transport::core::route_target::<
                            newvolim_api_contracts::endpoints::SamMaskSessionDelete,
                        >(
                            origin,
                            &newvolim_api_contracts::endpoints::DatasetItemPath {
                                dataset: dataset.into(),
                                id: state.id.clone(),
                            },
                            &empty,
                        ) {
                            let _ = delete_route(&target).await;
                        }
                        if self.workspace_requests.accepts(identity) {
                            segmentation
                                .apply(crate::app::services::segmentation_store::SegmentationCommand::MaskSessionChanged(None));
                            segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::MaskTilesLoaded(
                                HashMap::new(),
                            ));
                        }
                    }
                    return Err(message.to_string());
                }
            }
        }
        if !self.workspace_requests.accepts(identity) {
            return Err("SAM workspace changed while preparing prompts".into());
        }
        segmentation.apply(
            crate::app::services::segmentation_store::SegmentationCommand::MaskTilesLoaded(wanted),
        );
        segmentation.apply(
            crate::app::services::segmentation_store::SegmentationCommand::MaskSessionChanged(
                Some(state.clone()),
            ),
        );
        prompts.mask_session = Some(SamMaskSessionRef {
            id: state.id.clone(),
            revision: state.revision,
        });
        segmentation.apply(
            crate::app::services::segmentation_store::SegmentationCommand::PromptMaskSessionChanged(
                Some(SamMaskSessionRef {
                    id: state.id.clone(),
                    revision: state.revision,
                }),
            ),
        );
        if let Some(mut area) = segmentation.work_area().get_untracked() {
            segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::WorkAreasGenerationAdvanced);
            area.mask = state.clone();
            area.prompts.mask_session = segmentation.prompts().get_untracked().mask_session;
            segmentation.apply(
                crate::app::services::segmentation_store::SegmentationCommand::WorkAreaActivated(
                    Some(area.clone()),
                ),
            );
            segmentation.apply(
                crate::app::services::segmentation_store::SegmentationCommand::WorkAreaUpserted(
                    area,
                ),
            );
        }
        prompts.mask_strokes.clear();
        Ok(prompts)
    }
}
