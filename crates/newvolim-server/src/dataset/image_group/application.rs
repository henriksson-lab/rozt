use crate::{dataset_identity, movie_job, session_store::SessionStore};
use newvolim_portable::session::LayerChannelSummary;
use newvolim_protocol::ViewerSnapshot;
use std::{collections::HashMap, path::PathBuf};

/// Reconstruct the complete image stack on a clone and publish it only after all sources,
/// placements, display state, and ordering validate.
pub(crate) fn restore_comparison(
    sessions: &SessionStore,
    dataset: &str,
    root: &PathBuf,
    snapshot: &ViewerSnapshot,
    sources: &HashMap<String, PathBuf>,
) -> Result<Vec<LayerChannelSummary>, String> {
    let session_key = sessions.stable_session_key(root)?;
    let mut prepared = sessions.session_for(dataset, root)?;
    for image in prepared
        .layer_channels()
        .into_iter()
        .filter(|layer| layer.layer_id != 0)
    {
        prepared
            .remove_image_layer(newvolim_scene::LayerId(image.layer_id))
            .map_err(|error| error.to_string())?;
    }
    for image in &snapshot.image_instances {
        let id = if image.instance_id == "primary" {
            newvolim_scene::LayerId(0)
        } else {
            let source_root = &sources[&image.dataset_id];
            let stable_source = dataset_identity::stable_dataset_id(source_root)?;
            let publication = sessions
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
    sessions
        .sessions
        .lock()
        .map_err(|_| "session store lock failed")?
        .insert(session_key, prepared);
    Ok(result)
}
