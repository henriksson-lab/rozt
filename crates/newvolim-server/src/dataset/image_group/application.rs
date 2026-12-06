use crate::{
    dataset::image_group::{discovery, overlays::placed_instance_overlays},
    dataset_identity,
    features::store::FeatureStore,
    movie_job,
    server_services::scoped_blocking,
    session_store::SessionStore,
};
use newvolim_portable::session::LayerChannelSummary;
use newvolim_protocol::{
    ChannelEdit, ImageInstanceDisplayStateRequest, ImageInstancePlacementEdit, ViewerSnapshot,
};
use std::{collections::HashMap, path::PathBuf};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ImageGroupErrorKind {
    Invalid,
    TaskFailed,
}

#[derive(Debug)]
pub(crate) struct ImageGroupError {
    pub(crate) kind: ImageGroupErrorKind,
    pub(crate) message: String,
}

impl ImageGroupError {
    fn invalid(message: String) -> Self {
        Self {
            kind: ImageGroupErrorKind::Invalid,
            message,
        }
    }

    fn task_failed(task: &'static str) -> Self {
        Self {
            kind: ImageGroupErrorKind::TaskFailed,
            message: format!("{task} task failed"),
        }
    }
}

#[derive(Clone)]
pub(crate) struct ImageGroupApplication {
    sessions: SessionStore,
    features: FeatureStore,
}

impl ImageGroupApplication {
    pub(crate) fn new(sessions: SessionStore, features: FeatureStore) -> Self {
        Self { sessions, features }
    }

    async fn run<T, F>(&self, task: &'static str, operation: F) -> Result<T, ImageGroupError>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, String> + Send + 'static,
    {
        scoped_blocking(operation)
            .await
            .map_err(|_| ImageGroupError::task_failed(task))?
            .map_err(ImageGroupError::invalid)
    }

    pub(crate) async fn siblings(
        &self,
        root: PathBuf,
        registered: Vec<(String, PathBuf)>,
    ) -> Result<Vec<newvolim_protocol::GroupImage>, ImageGroupError> {
        scoped_blocking(move || discovery::sibling_images(&root, registered))
            .await
            .map_err(|_| ImageGroupError::task_failed("image group"))
    }

    pub(crate) async fn add_layer(
        &self,
        dataset: String,
        root: PathBuf,
        layer_dataset: String,
        layer_root: PathBuf,
        source_revision: String,
        instance_id: String,
    ) -> Result<Vec<LayerChannelSummary>, ImageGroupError> {
        let sessions = self.sessions.clone();
        self.run("session", move || {
            sessions.add_layer(
                &dataset,
                &root,
                &layer_dataset,
                &layer_root,
                &source_revision,
                &instance_id,
            )
        })
        .await
    }

    pub(crate) async fn remove_layer(
        &self,
        dataset: String,
        root: PathBuf,
        layer: u64,
    ) -> Result<Vec<LayerChannelSummary>, ImageGroupError> {
        let sessions = self.sessions.clone();
        self.run("session", move || {
            sessions.remove_layer(&dataset, &root, layer)
        })
        .await
    }

    pub(crate) async fn move_layer(
        &self,
        dataset: String,
        root: PathBuf,
        layer: u64,
        direction: i8,
    ) -> Result<Vec<LayerChannelSummary>, ImageGroupError> {
        let sessions = self.sessions.clone();
        self.run("session", move || {
            sessions.move_layer(&dataset, &root, layer, direction)
        })
        .await
    }

    pub(crate) async fn set_layer_translation(
        &self,
        dataset: String,
        root: PathBuf,
        layer: u64,
        translation_xyz: [f64; 3],
    ) -> Result<Vec<LayerChannelSummary>, ImageGroupError> {
        let sessions = self.sessions.clone();
        self.run("session", move || {
            sessions.set_layer_translation(&dataset, &root, layer, translation_xyz)
        })
        .await
    }

    pub(crate) async fn restore(
        &self,
        dataset: String,
        root: PathBuf,
        snapshot: ViewerSnapshot,
        sources: HashMap<String, PathBuf>,
    ) -> Result<Vec<LayerChannelSummary>, ImageGroupError> {
        let application = self.clone();
        // A rotated reference is restored as the same scene with an unrotated reference.
        let snapshot = snapshot.with_unrotated_reference();
        self.run("comparison restore", move || {
            application.restore_comparison(&dataset, &root, &snapshot, &sources)
        })
        .await
    }

    pub(crate) async fn set_layer_placement(
        &self,
        dataset: String,
        root: PathBuf,
        layer: u64,
        edit: ImageInstancePlacementEdit,
    ) -> Result<Vec<LayerChannelSummary>, ImageGroupError> {
        let sessions = self.sessions.clone();
        self.run("placement", move || {
            sessions.set_layer_placement(&dataset, &root, layer, edit)
        })
        .await
    }

    pub(crate) async fn set_top_overlay(
        &self,
        dataset: String,
        root: PathBuf,
        overlay: newvolim_protocol::TopOverlay,
    ) -> Result<u64, ImageGroupError> {
        let sessions = self.sessions.clone();
        self.run("overlay", move || sessions.set_top_overlay(&dataset, &root, overlay)).await
    }

    pub(crate) async fn set_layer_deformation(
        &self,
        dataset: String,
        root: PathBuf,
        layer: u64,
        edit: newvolim_protocol::LayerDeformationEdit,
        reload: bool,
    ) -> Result<Vec<LayerChannelSummary>, ImageGroupError> {
        let sessions = self.sessions.clone();
        self.run("deformation", move || {
            sessions.set_layer_deformation(&dataset, &root, layer, edit, reload)
        })
        .await
    }

    pub(crate) async fn set_display_state(
        &self,
        dataset: String,
        root: PathBuf,
        display: ImageInstanceDisplayStateRequest,
    ) -> Result<Vec<LayerChannelSummary>, ImageGroupError> {
        let sessions = self.sessions.clone();
        self.run("session", move || {
            sessions.set_image_display_state(&dataset, &root, display)
        })
        .await
    }

    pub(crate) async fn set_channel(
        &self,
        dataset: String,
        root: PathBuf,
        edit: ChannelEdit,
    ) -> Result<Vec<LayerChannelSummary>, ImageGroupError> {
        let sessions = self.sessions.clone();
        self.run("session", move || {
            let channel = usize::try_from(edit.channel)
                .map_err(|_| "channel index exceeds this platform".to_owned())?;
            sessions.set_channel_state(&dataset, &root, edit.layer_id, channel, edit.state)
        })
        .await
    }

    pub(crate) async fn set_layer_visible(
        &self,
        dataset: String,
        root: PathBuf,
        layer: u64,
        visible: bool,
    ) -> Result<Vec<LayerChannelSummary>, ImageGroupError> {
        let sessions = self.sessions.clone();
        self.run("session", move || {
            sessions.set_layer_visible(&dataset, &root, layer, visible)
        })
        .await
    }

    pub(crate) async fn instance_overlays(
        &self,
        dataset: String,
        root: PathBuf,
        roots: HashMap<String, PathBuf>,
        requests: Vec<newvolim_protocol::ImageInstanceOverlays>,
    ) -> Result<Vec<u8>, ImageGroupError> {
        let sessions = self.sessions.clone();
        let features = self.features.clone();
        self.run("instance overlays", move || {
            let session = sessions.session_for(&dataset, &root)?;
            placed_instance_overlays(&session, &features, &roots, &requests)
                .map(|markers| markers.encode())
        })
        .await
    }

    pub(crate) async fn object_markers(
        &self,
        dataset: String,
        root: PathBuf,
        feature_root: PathBuf,
        requests: Vec<newvolim_protocol::ObjectOverlayRequest>,
        labels: Vec<newvolim_protocol::SelectedLabel3dRequest>,
        budget: u32,
    ) -> Result<Vec<u8>, ImageGroupError> {
        let sessions = self.sessions.clone();
        let features = self.features.clone();
        self.run("object marker", move || {
            let session = sessions.session_for(&dataset, &root)?;
            let spacing = session
                .portable_level_spacings()
                .map_err(|error| error.to_string())?
                .into_iter()
                .next()
                .ok_or("object markers need level-zero spacing")?;
            features
                .overlays()
                .scene_markers(
                    &feature_root,
                    &requests,
                    &labels,
                    spacing.map(f64::from),
                    usize::try_from(budget)
                        .map_err(|_| "object marker budget exceeds this platform")?,
                )
                .map(|markers| markers.encode())
        })
        .await
    }

    /// Reconstruct the complete image stack on a clone and publish it only after all sources,
    /// placements, display state, and ordering validate.
    fn restore_comparison(
        &self,
        dataset: &str,
        root: &PathBuf,
        snapshot: &ViewerSnapshot,
        sources: &HashMap<String, PathBuf>,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        let session_key = self.sessions.stable_session_key(root)?;
        let mut prepared = self.sessions.session_for(dataset, root)?;
        // Instances already present with the same source keep their layer: restoring the same view
        // again (a reload, the same view in another tab of this browser's view scope) must not
        // renumber layers, or chunk plans the browser made against the current stack meet absent
        // layers ("chunk source instance is absent") while the restore is in flight.
        let mut reused: HashMap<String, newvolim_scene::LayerId> = HashMap::new();
        for image in snapshot.image_instances.iter().filter(|image| image.instance_id != "primary") {
            let source_root = &sources[&image.dataset_id];
            let stable_source = dataset_identity::stable_dataset_id(source_root)?;
            let publication: newvolim_protocol::PinnedDatasetVersion = self
                .sessions
                .dataset_versions
                .version(stable_source.as_str())?
                .try_into()
                .map_err(|message: &'static str| message.to_owned())?;
            if let Some(layer) = prepared.layer_channels().into_iter().find(|layer| {
                layer.layer_id != 0
                    && layer.instance_id == image.instance_id
                    && layer.dataset_id == stable_source.as_str()
                    && layer.source_revision == image.source_revision
                    && layer.publication == publication
            }) {
                reused.insert(image.instance_id.clone(), newvolim_scene::LayerId(layer.layer_id));
            }
        }
        for image in prepared
            .layer_channels()
            .into_iter()
            .filter(|layer| layer.layer_id != 0)
            .filter(|layer| !reused.values().any(|id| id.0 == layer.layer_id))
        {
            prepared
                .remove_image_layer(newvolim_scene::LayerId(image.layer_id))
                .map_err(|error| error.to_string())?;
        }
        for image in &snapshot.image_instances {
            let id = if image.instance_id == "primary" {
                newvolim_scene::LayerId(0)
            } else if let Some(id) = reused.get(&image.instance_id) {
                // A reused layer starts like a freshly added one: its dataset sidecar field, unless
                // the view carries its own (applied below).
                if image.deformation.is_none() {
                    prepared
                        .reload_image_layer_deformation(*id)
                        .map_err(|error| error.to_string())?;
                }
                *id
            } else {
                let source_root = &sources[&image.dataset_id];
                let stable_source = dataset_identity::stable_dataset_id(source_root)?;
                let publication = self
                    .sessions
                    .dataset_versions
                    .version(stable_source.as_str())?
                    .try_into()
                    .map_err(|message: &'static str| message.to_owned())?;
                prepared
                    .add_portable_image_layer_instance_with_publication(
                        source_root,
                        stable_source.into(),
                        publication,
                        image.source_revision.clone(),
                        image.instance_id.clone(),
                    )
                    .map_err(|error| error.to_string())?
            };
            let source = prepared
                .layer_channels()
                .into_iter()
                .find(|layer| layer.layer_id == id.0)
                .ok_or("restored source is absent")?;
            let pose = image.placement_for_source_origin(source.source_transform.translation)?;
            if id.0 == 0 && pose.rotation_xyzw != [0., 0., 0., 1.] {
                return Err("primary reference rotation is unsupported".into());
            }
            prepared
                .set_image_layer_placement(id, pose)
                .map_err(|error| error.to_string())?;
            if let Some(field) = image.deformation.clone() {
                prepared
                    .set_image_layer_deformation(id, Some(field), "restored")
                    .map_err(|error| error.to_string())?;
            }
            prepared
                .set_layer_visible(id, image.visible)
                .map_err(|error| error.to_string())?;
        }
        for (target, image) in snapshot.image_instances.iter().enumerate() {
            let mut attempts = 0;
            loop {
                attempts += 1;
                if attempts > 16 {
                    return Err("could not restore image composite order".into());
                }
                let layers = prepared.layer_channels();
                let current = layers
                    .iter()
                    .position(|layer| layer.instance_id == image.instance_id)
                    .ok_or("restored instance is absent")?;
                if current == target {
                    break;
                }
                prepared
                    .move_image_layer(
                        newvolim_scene::LayerId(layers[current].layer_id),
                        if current > target { -1 } else { 1 },
                    )
                    .map_err(|error| error.to_string())?;
            }
        }
        movie_job::apply_scene(&mut prepared, &snapshot.scene)?;
        for image in &snapshot.image_instances {
            let id = prepared
                .layer_channels()
                .into_iter()
                .find(|layer| layer.instance_id == image.instance_id)
                .ok_or("restored image missing")?
                .layer_id;
            prepared
                .set_layer_visible(newvolim_scene::LayerId(id), image.visible)
                .map_err(|error| error.to_string())?;
        }
        let result = prepared.layer_channels();
        self.sessions
            .sessions
            .lock()
            .map_err(|_| "session store lock failed")?
            .insert(session_key, prepared);
        Ok(result)
    }
}
