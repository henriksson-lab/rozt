//! Annotation projection and surface-picking algorithms independent of Axum transport.

use super::{
    binding::{bind_instance_annotations, scene_layer_transform},
    error::AnnotationError,
};
use crate::{
    annotation_store::owner::AnnotationStore, dataset::imaging::apply_tile_recipe,
    render::validation::validate_render_extent, session_store::SessionStore,
};
use newvolim_portable::{
    render::{
        model::NativePortableDrawRequest, overlays::project_session_annotation_words,
        payload::planned_scene_route_frame_for_picking_with_extensions,
    },
    session::LocalSession,
};
use newvolim_protocol::{
    AnnotationSceneQuery, LandmarkSurfacePickRequest, LandmarkSurfacePickResponse, RenderView,
};
use newvolim_render::planner::finish_composition;
use newvolim_residency::points::MarkerSet;
use newvolim_scene::LayerId;
use palace_frame::{CameraControls, FrameSize};
use std::{collections::HashMap, path::PathBuf};

pub(super) fn project_annotations(
    sessions: &SessionStore,
    annotations: &AnnotationStore,
    roots: &HashMap<String, PathBuf>,
    dataset: &str,
    root: &std::path::Path,
    query: AnnotationSceneQuery,
) -> Result<Vec<u32>, AnnotationError> {
    validate_render_extent(query.width, query.height, RenderView::Volume)
        .map_err(AnnotationError::BadRequest)?;
    let size = FrameSize::new(query.width, query.height)
        .map_err(|error| AnnotationError::BadRequest(error.to_string()))?;
    let controls = CameraControls {
        orbit_delta: [query.orbit_x, query.orbit_y],
        zoom: query.zoom,
        orientation: query.orientation.map(|value| value.0),
        focus_xyz: query.focus_xyz.map(|value| value.0),
    }
    .validate()
    .map_err(|error| AnnotationError::BadRequest(error.to_string()))?;
    let mut session = sessions
        .session_for(dataset, root)
        .map_err(AnnotationError::BadRequest)?;
    apply_tile_recipe(&mut session, query.recipe.as_ref().map(|value| &value.0))
        .map_err(AnnotationError::BadRequest)?;
    let visibility = query.annotation_visibility.as_ref().map(|value| &value.0);
    bind_instance_annotations(
        &mut session,
        sessions,
        annotations,
        roots,
        visibility.map(Vec::as_slice),
    )
    .map_err(AnnotationError::BadRequest)?;
    project_session_annotation_words(&session, root, size, controls)
        .map_err(AnnotationError::BadRequest)
}

pub(super) fn pick_surface(
    session: LocalSession,
    request: LandmarkSurfacePickRequest,
) -> Result<LandmarkSurfacePickResponse, AnnotationError> {
    validate_render_extent(request.width, request.height, RenderView::Volume)
        .map_err(AnnotationError::BadRequest)?;
    if request.pixel[0] >= request.width || request.pixel[1] >= request.height {
        return Err(AnnotationError::BadRequest(
            "pick pixel is outside the frame".into(),
        ));
    }
    if request.targets.is_empty() || request.targets.len() > 4 {
        return Err(AnnotationError::BadRequest(
            "surface pick requires between one and four displayed isosurfaces".into(),
        ));
    }
    let mut unique_targets = std::collections::HashSet::new();
    if request.targets.iter().any(|target| {
        !target.isosurface_value.is_finite()
            || !unique_targets.insert((target.layer_id, target.channel))
    }) {
        return Err(AnnotationError::BadRequest(
            "surface pick targets must be unique and have finite values".into(),
        ));
    }
    let size = FrameSize::new(request.width, request.height)
        .map_err(|error| AnnotationError::BadRequest(error.to_string()))?;
    let controls = CameraControls {
        orbit_delta: [0, 0],
        zoom: request.zoom,
        orientation: Some(request.orientation),
        focus_xyz: request.focus_xyz,
    }
    .validate()
    .map_err(|error| AnnotationError::BadRequest(error.to_string()))?;
    let draw = NativePortableDrawRequest {
        orientation: controls.orientation,
        focus_xyz: controls.focus_xyz,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: size.width,
        height: size.height,
        orbit_x: controls.orbit_delta[0],
        orbit_y: controls.orbit_delta[1],
        zoom: controls.zoom,
    };
    let index = request.pixel[1] as usize * request.width as usize + request.pixel[0] as usize;
    let mut nearest = None;
    let mut failures = Vec::new();
    for target in &request.targets {
        let frame = match render_surface_target(&session, *target, draw) {
            Ok(frame) => frame,
            Err(error) => {
                failures.push(error);
                continue;
            }
        };
        let Some(&distance) = frame.attachments.first_opacity_distance.get(index) else {
            failures.push("renderer omitted the selected pixel depth".into());
            continue;
        };
        if !distance.is_finite()
            || nearest
                .as_ref()
                .is_some_and(|(held, _, _)| distance >= *held)
        {
            continue;
        }
        let Some(ray) = frame.rays.get(index) else {
            failures.push("renderer omitted the selected pixel ray".into());
            continue;
        };
        nearest = Some((distance, *ray, *target));
    }
    let Some((distance, ray, target)) = nearest else {
        return Err(AnnotationError::Unprocessable(
            if failures.len() == request.targets.len() {
                format!(
                    "could not test displayed isosurfaces: {}",
                    failures.join("; ")
                )
            } else {
                "the selected pixel does not hit a displayed isosurface".into()
            },
        ));
    };
    let physical_xyz =
        std::array::from_fn(|axis| ray.origin[axis] + ray.direction[axis] * f64::from(distance));
    let picked_image = session
        .layer_channels()
        .into_iter()
        .find(|layer| layer.layer_id == target.layer_id)
        .ok_or_else(|| AnnotationError::Unprocessable("picked image instance is absent".into()))?;
    let voxel_xyz = scene_layer_transform(picked_image.transform).world_to_voxel(physical_xyz);
    Ok(LandmarkSurfacePickResponse {
        request_id: request.request_id,
        physical_xyz,
        voxel_xyz,
        layer_id: target.layer_id,
        channel: target.channel,
        isosurface_value: target.isosurface_value,
    })
}

/// One shared depth-render path for landmark picking and visible-surface editing.
/// Retaining a target changes scientific visibility, never the supplied camera controls.
pub(crate) fn render_surface_target(
    session: &LocalSession,
    target: newvolim_protocol::LandmarkSurfaceTarget,
    draw: NativePortableDrawRequest,
) -> Result<newvolim_portable::render::model::ExecutedRenderReceipt, String> {
    let mut candidate = session.clone();
    candidate
        .retain_isosurface_target(
            LayerId(target.layer_id),
            target.channel as usize,
            target.isosurface_value,
        )
        .map_err(|e| e.to_string())?;
    let (plan, mut frame) = planned_scene_route_frame_for_picking_with_extensions(
        &candidate,
        draw,
        &MarkerSet::default(),
        false,
        newvolim_render::RenderExtensions::builtin(),
    )?;
    let composition = plan.composition_for(&frame.backend_composition);
    finish_composition(&composition, &mut frame.backend_composition)
        .map_err(|e| format!("surface composition failed: {e:?}"))?;
    Ok(frame)
}
