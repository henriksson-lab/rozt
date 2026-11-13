use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use newvolim_portable::render::payload::scene_render_plan_with_extensions;
use newvolim_portable::session::LocalSession;
use newvolim_protocol::{ObjectOverlayRequest, SelectedLabel3dRequest};
use newvolim_render::overlay::MarkerSet;

use crate::{
    annotation_store::owner::AnnotationStore,
    dataset::{
        annotations::binding::bind_instance_annotations,
        image_group::overlays::placed_instance_overlays,
    },
    features::store::FeatureStore,
    movie_job,
    render::frame::model::PreparedScientificScene,
    session_store::SessionStore,
};

/// Materialize every camera-independent part of an immutable socket scene exactly once.
/// `BinarySetVolumeScene` owns the revision boundary; channel or overlay edits install a new
/// revision, while camera messages only clone these shared session/marker handles.
pub(crate) struct PreparedSceneBuilder<'a> {
    pub(crate) sessions: &'a SessionStore,
    pub(crate) annotations: &'a AnnotationStore,
    pub(crate) annotation_roots: &'a HashMap<String, PathBuf>,
    pub(crate) features: &'a FeatureStore,
    pub(crate) extensions: &'a Arc<newvolim_render::RenderExtensions>,
}

impl PreparedSceneBuilder<'_> {
    pub(crate) fn prepare(
        &self,
        mut session: Option<LocalSession>,
        feature_root: &Path,
        scene: Option<&newvolim_protocol::SceneSnapshot>,
        object_overlays: &[ObjectOverlayRequest],
        selected_label_overlays: &[SelectedLabel3dRequest],
        instance_overlays: &[newvolim_protocol::ImageInstanceOverlays],
    ) -> Result<PreparedScientificScene, String> {
        let _allocation_phase = crate::render::allocation_probe::AllocationPhaseGuard::enter(
            crate::render::allocation_probe::AllocationPhase::ScenePrepare,
        );
        let markers = if let Some(session) = session.as_mut() {
            scene.map_or(Ok(()), |scene| movie_job::apply_scene(session, scene))?;
            bind_instance_annotations(
                session,
                self.sessions,
                self.annotations,
                self.annotation_roots,
                scene.map(|scene| scene.layers.as_slice()),
            )?;
            let overlays = scene
                .map(|scene| scene.object_overlays.as_slice())
                .unwrap_or(object_overlays);
            let primary = session_object_markers(
                session,
                self.features,
                feature_root,
                overlays,
                selected_label_overlays,
            )?;
            let mut markers = (*primary).clone();
            let peers = placed_instance_overlays(
                session,
                self.features,
                self.annotation_roots,
                instance_overlays,
            )?;
            markers.layers.extend(peers.layers);
            markers.points.extend(peers.points);
            markers.segments.extend(peers.segments);
            markers.masks.extend(peers.masks);
            Arc::new(markers)
        } else {
            Arc::new(MarkerSet::default())
        };
        #[cfg(feature = "renderer-native")]
        let native_volume = session
            .as_ref()
            .and_then(crate::render::encoding::palace_native_scalar_request);
        #[cfg(feature = "renderer-native")]
        let native_masks: Arc<[palace_frame::NativeMaskVolume]> =
            crate::render::encoding::palace_native_masks(&markers)
                .unwrap_or_default()
                .into();
        #[cfg(feature = "renderer-native")]
        let native_available = native_volume.is_some()
            && session
                .as_ref()
                .is_none_or(|session| session.portable_world_mesh().is_none());
        #[cfg(not(feature = "renderer-native"))]
        let native_available = false;
        let render_plans = session.as_ref().map(|session| {
            [false, true].map(|wants_depth| {
                scene_render_plan_with_extensions(
                    session,
                    &markers,
                    wants_depth,
                    true,
                    native_available,
                    self.extensions.as_ref(),
                )
            })
        });
        Ok(PreparedScientificScene {
            session,
            markers,
            extensions: self.extensions.clone(),
            render_plans,
            #[cfg(feature = "renderer-native")]
            native_volume,
            #[cfg(feature = "renderer-native")]
            native_masks,
        })
    }
}

/// Materialize the requested 3D object overlays over the session's level-zero spacing.
fn session_object_markers(
    session: &LocalSession,
    features: &FeatureStore,
    root: &Path,
    overlays: &[ObjectOverlayRequest],
    selected_labels: &[SelectedLabel3dRequest],
) -> Result<Arc<MarkerSet>, String> {
    if overlays.is_empty() && selected_labels.is_empty() {
        return Ok(Arc::new(MarkerSet::default()));
    }
    let spacing = session
        .portable_level_spacings()
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or("object markers need level-zero spacing")?;
    features.overlays().scene_markers(
        root,
        overlays,
        selected_labels,
        spacing.map(f64::from),
        newvolim_protocol::DEFAULT_3D_OBJECT_BUDGET as usize,
    )
}
