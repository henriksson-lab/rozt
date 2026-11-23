use crate::{annotation_store::owner::AnnotationStore, session_store::SessionStore};
use newvolim_portable::session::InstanceAnnotationPrimitives;
use newvolim_portable::session::LocalSession;
use newvolim_render::{
    AnnotationPrimitiveBatch, AnnotationPrimitiveBatchBuilder, AnnotationPrimitiveSpan,
};
use newvolim_scene::{AnnotationId, LayerTransform};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::Instant,
};

/// Build ephemeral display geometry for every loaded image instance while all
/// native annotations remain in their owning dataset's coordinate system/store.
pub(crate) fn scene_layer_transform(
    value: newvolim_protocol::LayerTransformValue,
) -> newvolim_scene::LayerTransform {
    newvolim_scene::LayerTransform {
        scale: value.scale,
        translation: value.translation,
        placement: value.placement.into(),
    }
}

fn trace_graph_matches_layer_and_source(
    graph_dataset_id: &str,
    graph_source_revision: &str,
    layer_dataset_id: &str,
    layer_source_revision: &str,
    runtime_source_revision: &str,
) -> bool {
    graph_dataset_id == layer_dataset_id
        && newvolim_protocol::source_revisions_share_fingerprint(
            graph_source_revision,
            layer_source_revision,
        )
        && newvolim_protocol::source_revisions_share_fingerprint(
            layer_source_revision,
            runtime_source_revision,
        )
}

pub(crate) fn bind_instance_annotations(
    session: &mut LocalSession,
    sessions: &SessionStore,
    annotations: &AnnotationStore,
    roots: &HashMap<String, PathBuf>,
    scene_layers: Option<&[newvolim_protocol::MovieLayerState]>,
) -> Result<(), String> {
    let binding_started = Instant::now();
    let images = session.layer_channels();
    let mut revisions = Vec::new();
    for image in images.iter().filter(|image| image.visible) {
        let image_root = PathBuf::from(&image.source_path);
        let annotation_root = roots.get(&image.dataset_id).unwrap_or(&image_root);
        revisions.push((
            image.dataset_id.clone(),
            annotation_root.to_string_lossy().into_owned(),
            annotations.revision(&image.dataset_id, annotation_root)?,
        ));
    }
    // A prepared binding includes the registered physical surfaces and their derived packets,
    // not just the authored annotation layers. Include that exact dependency in its identity:
    // otherwise a graph-cache hit replaces freshly edited mesh styles with an older snapshot.
    // MeshAsset rows contain descriptors only; retained GLB arrays are never serialized here.
    let registered_surfaces = session
        .annotations()
        .iter()
        .filter(|annotation| annotation.id.0 >= (1_u64 << 31))
        .collect::<Vec<_>>();
    let binding_key = serde_json::to_vec(&(
        &images,
        &revisions,
        scene_layers.unwrap_or_default(),
        &registered_surfaces,
    ))
    .map_err(|error| format!("annotation binding cache key: {error}"))?;
    let revisions_ms = binding_started.elapsed().as_secs_f64() * 1_000.0;
    if let Some(prepared) = annotations.cached_prepared_binding(&binding_key) {
        session.install_prepared_annotation_binding(&prepared);
        return Ok(());
    }
    let mut display = Vec::new();
    let mut primitive_sources = Vec::new();
    for image in images {
        if !image.visible {
            continue;
        }
        let image_root = PathBuf::from(&image.source_path);
        let annotation_root = roots.get(&image.dataset_id).unwrap_or(&image_root);
        let layers_started = Instant::now();
        let layers = annotations.layers(&image.dataset_id, annotation_root)?;
        let layers_ms = layers_started.elapsed().as_secs_f64() * 1_000.0;
        let mut native = sessions.session_for(&image.dataset_id, &image_root)?;
        // Source calibration and fallback channel colour belong to the image instance, not to
        // individual graph primitives. `layer_channels()` also computes storage diagnostics;
        // doing that inside the primitive loop made a 37k-segment cold binding take 45 seconds.
        let source_transform = native
            .layer_channels()
            .into_iter()
            .find(|summary| summary.layer_id == 0)
            .ok_or("annotation source calibration is absent")?
            .source_transform;
        let fallback_color = image
            .channels
            .first()
            .filter(|channel| channel.color_srgb != [255; 3])
            .map(|channel| channel.color_srgb);
        for layer in layers {
            let key = format!("annotation:{}:{}", image.instance_id, layer.id);
            let visible = scene_layers
                .and_then(|layers| {
                    layers.iter().find(|s| {
                        s.stable_key == key
                            || (image.instance_id == "primary"
                                && s.stable_key == format!("annotation:{}", layer.id))
                    })
                })
                .map_or(layer.visible, |state| state.visible);
            if !visible {
                continue;
            }
            for item in layer.annotations.iter() {
                if let Some(newvolim_protocol::AnnotationSemantic::Box3d(bounds))=&item.semantic {
                    bounds.validate()?;
                    if !trace_graph_matches_layer_and_source(&bounds.dataset_id,&bounds.source_revision,&layer.dataset_id,&layer.source_revision,&image.source_revision) {
                        return Err("box belongs to a different source image revision".into());
                    }
                }
                if let Some(newvolim_protocol::AnnotationSemantic::Graph(graph)) = &item.semantic {
                    // The annotation root is selected for this image by the catalog. Persisted
                    // graphs may still carry an older presentation/legacy dataset name, so that
                    // mutable alias cannot be compared with the current route name. Instead,
                    // require the graph to agree with its owning layer and require that layer's
                    // durable fingerprint to agree with the exact runtime source authority.
                    if !trace_graph_matches_layer_and_source(
                        &graph.coordinate_system.dataset_id,
                        &graph.coordinate_system.source_revision,
                        &layer.dataset_id,
                        &layer.source_revision,
                        &image.source_revision,
                    ) {
                        return Err(
                            "trace graph belongs to a different source image revision".into()
                        );
                    }
                }
            }
            let layer_started = Instant::now();
            native
                .set_authored_annotations(&layer.annotations)
                .map_err(|e| e.to_string())?;
            let geometry_ms = layer_started.elapsed().as_secs_f64() * 1_000.0;
            let copy_started = Instant::now();
            let implicit_color_ids = layer
                .annotations
                .iter()
                .filter(|annotation| annotation.effective_color().is_none())
                .map(|annotation| annotation.id)
                .collect::<HashSet<_>>();
            let layer_opacity = scene_layers
                .and_then(|states| states.iter().find(|state| state.stable_key == key))
                .map_or(1., |state| state.opacity);
            let batch = native.authored_annotation_primitives();
            for span in batch.spans() {
                let source_id = native
                    .source_annotation_id(span.annotation_id())
                    .ok_or("primitive source has no authored annotation owner")?;
                primitive_sources.push(PendingPrimitiveSource {
                    batch: batch.clone(),
                    span: *span,
                    source: scene_layer_transform(source_transform),
                    target: scene_layer_transform(image.transform),
                    color: implicit_color_ids
                        .contains(&source_id)
                        .then_some(fallback_color)
                        .flatten(),
                    opacity: layer_opacity,
                    owner: newvolim_protocol::ImageAnnotationOwner {
                        instance_id: image.instance_id.clone(),
                        image_layer_id: image.layer_id,
                        dataset_id: image.dataset_id.clone(),
                        source_revision: image.source_revision.clone(),
                        annotation_layer_id: layer.id,
                        annotation_id: source_id,
                    },
                });
            }
            for original in native
                .annotations()
                .iter()
                .filter(|a| a.id.0 < (1u64 << 31))
            {
                let Some(source_id) = native.source_annotation_id(original.id) else {
                    continue;
                };
                let landmark = native.is_landmark_annotation(original.id);
                let mut annotation = original.clone();
                annotation.geometry = annotation.geometry.mapped_between_images(
                    scene_layer_transform(source_transform),
                    scene_layer_transform(image.transform),
                );
                if implicit_color_ids.contains(&source_id) {
                    if let Some(color) = fallback_color {
                        annotation.color_srgb = color;
                    }
                }
                let owner = newvolim_protocol::ImageAnnotationOwner {
                    instance_id: image.instance_id.clone(),
                    image_layer_id: image.layer_id,
                    dataset_id: image.dataset_id.clone(),
                    source_revision: image.source_revision.clone(),
                    annotation_layer_id: layer.id,
                    annotation_id: source_id,
                };
                let through_volume = native.graph_volume_mode(original.id);
                display.push((annotation, landmark, through_volume, owner));
            }
            let copy_ms = copy_started.elapsed().as_secs_f64() * 1_000.0;
            if geometry_ms + copy_ms >= 100.0 {
                eprintln!(
                    "annotation cold binding layer={} geometry={geometry_ms:.1}ms copy={copy_ms:.1}ms output={}",
                    layer.name,
                    display.len()
                );
            }
        }
        if layers_ms >= 100.0 {
            eprintln!(
                "annotation cold binding dataset={} load={layers_ms:.1}ms layers",
                image.dataset_id
            );
        }
    }
    if display.is_empty()
        && primitive_sources.is_empty()
        && session.authored_annotation_primitives().spans().is_empty()
        && session
            .annotations()
            .iter()
            .all(|annotation| annotation.id.0 >= (1_u64 << 31))
    {
        return Ok(());
    }
    let install_started = Instant::now();
    let mut batch = AnnotationPrimitiveBatchBuilder::with_source_capacity(primitive_sources.len());
    let mut owners = HashMap::new();
    let display_count = display.len();
    for (index, pending) in primitive_sources.into_iter().enumerate() {
        let id = AnnotationId((display_count + index) as u64);
        batch
            .append_mapped_span(
                &pending.batch,
                pending.span,
                id,
                |point| {
                    pending
                        .target
                        .voxel_to_world(pending.source.world_to_voxel(point))
                },
                pending.color,
                pending.opacity,
            )
            .map_err(|error| error.to_string())?;
        owners.insert(id, pending.owner);
    }
    let primitives = InstanceAnnotationPrimitives::new(batch.finish(), owners)?;
    session
        .set_instance_annotation_display(display, primitives)
        .map_err(|e| e.to_string())?;
    let install_ms = install_started.elapsed().as_secs_f64() * 1_000.0;
    let total_ms = binding_started.elapsed().as_secs_f64() * 1_000.0;
    if total_ms >= 100.0 {
        eprintln!(
            "annotation cold binding complete revisions={revisions_ms:.1}ms install={install_ms:.1}ms total={total_ms:.1}ms annotations={}",
            display_count
        );
    }
    annotations.cache_prepared_binding(binding_key, session.clone());
    Ok(())
}

struct PendingPrimitiveSource {
    batch: AnnotationPrimitiveBatch,
    span: AnnotationPrimitiveSpan,
    source: LayerTransform,
    target: LayerTransform,
    color: Option<[u8; 3]>,
    opacity: f32,
    owner: newvolim_protocol::ImageAnnotationOwner,
}

#[cfg(test)]
mod tests {
    use super::trace_graph_matches_layer_and_source;

    #[test]
    fn legacy_graph_alias_and_bare_fingerprint_bind_to_current_runtime_authority() {
        let persisted_alias = "ahlgren-human-omezarr-BLAZE_pancreas_disc_align-3c84af72";
        let current_runtime_dataset =
            "ds_0020b5d2f1392fba4416665a7f86b26851434b7212397805e1093bf270dd17dc";
        let fingerprint = "zarr-metadata-sha256:4bb4839a";

        // Dataset ownership comes from the catalog-selected annotation root, not from the
        // mutable route alias. The graph must still agree with its persisted owning layer.
        assert_ne!(persisted_alias, current_runtime_dataset);
        assert!(trace_graph_matches_layer_and_source(
            persisted_alias,
            fingerprint,
            persisted_alias,
            fingerprint,
            "dataset-v6383;zarr-metadata-sha256:4bb4839a",
        ));
    }

    #[test]
    fn binding_rejects_a_different_runtime_fingerprint() {
        assert!(!trace_graph_matches_layer_and_source(
            "legacy-alias",
            "zarr-metadata-sha256:one",
            "legacy-alias",
            "zarr-metadata-sha256:one",
            "dataset-v6383;zarr-metadata-sha256:two",
        ));
    }
    #[test]
    fn warm_graph_binding_preserves_new_surface_display_state() {
        use super::bind_instance_annotations;
        use crate::{annotation_store::owner::AnnotationStore, session_store::SessionStore};
        use newvolim_scene::{Annotation, AnnotationGeometry, AnnotationId};
        let root = std::env::temp_dir().join(format!(
            "rozt-binding-surface-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut session = crate::physical_object_store::test_fixture(&root);
        let source = session.layer_channels().remove(0);
        let annotations = AnnotationStore::default();
        let sessions = SessionStore::default();
        let layer = annotations
            .create(
                &source.dataset_id,
                &root,
                "traces".into(),
                newvolim_protocol::AnnotationLayerKind::Annotation,
                source.source_revision,
                None,
            )
            .unwrap();
        annotations.replace_from_geojson(&source.dataset_id,&root,layer.id,
            br#"{"type":"FeatureCollection","features":[{"type":"Feature","geometry":{"type":"LineString","coordinates":[[0,0],[2,2]]},"properties":{}}]}"#).unwrap();
        let mut mesh = Annotation::new(
            AnnotationId(1_u64 << 31),
            "mesh",
            AnnotationGeometry::TriangleMesh {
                vertices: vec![[10., 20., 30.], [11., 20., 30.], [10., 22., 30.]],
                triangles: vec![[0, 1, 2]],
                wireframe: false,
            },
            [255, 0, 0],
        )
        .unwrap();
        session.set_registered_surfaces(vec![mesh.clone()]).unwrap();
        let roots = std::collections::HashMap::new();
        bind_instance_annotations(&mut session, &sessions, &annotations, &roots, None).unwrap();
        let first = session.portable_world_annotations().unwrap().cache_id();
        bind_instance_annotations(&mut session, &sessions, &annotations, &roots, None).unwrap();
        assert_eq!(
            session.portable_world_annotations().unwrap().cache_id(),
            first,
            "unchanged binding still uses its immutable packet"
        );
        for change in 0..4 {
            match change {
                0 => mesh.visible = false,
                1 => mesh.set_opacity(0.25).unwrap(),
                2 => mesh.color_override_srgb = Some([0, 255, 0]),
                _ => {
                    if let AnnotationGeometry::TriangleMesh { wireframe, .. } = &mut mesh.geometry {
                        *wireframe = true;
                    }
                }
            }
            session.set_registered_surfaces(vec![mesh.clone()]).unwrap();
            bind_instance_annotations(&mut session, &sessions, &annotations, &roots, None).unwrap();
            assert_eq!(
                session.annotations().iter().find(|a| a.id == mesh.id),
                Some(&mesh),
                "warm authored binding must not restore older physical styles"
            );
            assert!(
                session.annotations().iter().any(|a| a.id.0 < (1_u64 << 31)),
                "authored traces remain bound"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
