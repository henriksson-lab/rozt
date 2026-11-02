use crate::{
    bind_instance_annotations, movie_job, placed_instance_overlays, session_object_markers,
    AnnotationStore, Arc, FeatureStore, HashMap, LocalSession, MarkerSet, ObjectOverlayRequest,
    Path, PathBuf, PreparedScientificScene, SelectedLabel3dRequest, SessionStore,
};

/// Materialize every camera-independent part of an immutable socket scene exactly once.
/// `BinarySetVolumeScene` owns the revision boundary; channel or overlay edits install a new
/// revision, while camera messages only clone these shared session/marker handles.
pub(crate) struct PreparedSceneBuilder<'a> {
    pub(crate) sessions: &'a SessionStore,
    pub(crate) annotations: &'a AnnotationStore,
    pub(crate) annotation_roots: &'a HashMap<String, PathBuf>,
    pub(crate) features: &'a FeatureStore,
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
        Ok(PreparedScientificScene { session, markers })
    }
}
