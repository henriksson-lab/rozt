use super::{
    binding::bind_instance_annotations, error::AnnotationError, model::AnnotationLayerResponse,
    service,
};
use crate::annotation_store::interchange::qupath_geojson;
use crate::annotation_store::owner::AnnotationPropertyMutationError;
use crate::{
    annotation_store::owner::AnnotationStore, dataset::imaging::apply_tile_recipe,
    server_services::scoped_blocking, session_store::SessionStore,
};
use newvolim_api_contracts::endpoints::{
    AnnotationDatasetSource, AnnotationImageInstance, InstanceAnnotationSources,
    PhysicalObjectDisplayEdit, PhysicalObjectDocument,
};
use newvolim_portable::session::LocalSession;
use newvolim_protocol::{
    properties::ports::PropertyMutationPort, AnnotationLayerCreateRequest,
    AnnotationPropertyPatchRequest, AnnotationPropertyPatchResponse, AnnotationSaveReport,
    RoiSaveReport, RoiTableSummary,
};
use newvolim_scene::authoring::Annotation as AuthoredAnnotation;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

#[derive(Clone)]
pub(super) struct AnnotationApplication {
    annotations: AnnotationStore,
    sessions: SessionStore,
}

impl AnnotationApplication {
    pub(super) fn new(annotations: AnnotationStore, sessions: SessionStore) -> Self {
        Self {
            annotations,
            sessions,
        }
    }

    pub(super) async fn pick_scene_objects(
        &self,
        dataset: String,
        root: PathBuf,
        request: newvolim_api_contracts::endpoints::SceneObjectPickRequest,
    ) -> Result<newvolim_api_contracts::endpoints::SceneObjectPickResponse, AnnotationError> {
        let sessions = self.sessions.clone();
        scoped_blocking(move || {
            let session = sessions
                .session_for(&dataset, &root)
                .map_err(AnnotationError::bad_request)?;
            super::scene_pick::pick(session, request)
        })
        .await
        .map_err(|_| AnnotationError::Internal("scene picker stopped unexpectedly".into()))?
    }

    pub(super) async fn pick_surface(
        &self,
        dataset: String,
        root: PathBuf,
        request: newvolim_protocol::LandmarkSurfacePickRequest,
    ) -> Result<newvolim_protocol::LandmarkSurfacePickResponse, AnnotationError> {
        let sessions = self.sessions.clone();
        scoped_blocking(move || {
            let session = sessions
                .session_for(&dataset, &root)
                .map_err(AnnotationError::bad_request)?;
            service::pick_surface(session, request)
        })
        .await
        .map_err(|_| {
            AnnotationError::Internal("landmark surface picker stopped unexpectedly".into())
        })?
    }

    pub(super) fn session(
        &self,
        dataset: &str,
        root: &Path,
    ) -> Result<LocalSession, AnnotationError> {
        self.sessions
            .session_for(dataset, root)
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn source_revision(
        &self,
        dataset: &str,
        root: &Path,
    ) -> Result<String, AnnotationError> {
        self.sessions
            .revision_for(dataset, root)
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn project_annotations(
        &self,
        roots: &std::collections::HashMap<String, std::path::PathBuf>,
        dataset: &str,
        root: &Path,
        query: newvolim_protocol::AnnotationSceneQuery,
    ) -> Result<Vec<u32>, AnnotationError> {
        service::project_annotations(
            &self.sessions,
            &self.annotations,
            roots,
            dataset,
            root,
            query,
        )
    }

    pub(super) fn layers(
        &self,
        dataset: &str,
        root: &Path,
    ) -> Result<Vec<AnnotationLayerResponse>, AnnotationError> {
        let mut layers = self
            .annotations
            .layers(dataset, root)
            .map_err(AnnotationError::bad_request)?;
        let effective_revision = if layers.iter().any(|layer| layer.source_revision.is_empty()) {
            Some(
                self.sessions
                    .revision_for(dataset, root)
                    .map_err(AnnotationError::bad_request)?,
            )
        } else {
            None
        };
        Ok(layers
            .iter_mut()
            .map(|layer| {
                if layer.dataset_id.is_empty() {
                    layer.dataset_id = dataset.to_owned();
                }
                if layer.source_revision.is_empty() {
                    layer.source_revision = effective_revision
                        .as_ref()
                        .expect("revision was resolved for a legacy layer")
                        .clone();
                }
                layer.wire()
            })
            .collect())
    }

    pub(super) fn create_layer(
        &self,
        dataset: &str,
        root: &Path,
        source_revision: String,
        body: AnnotationLayerCreateRequest,
    ) -> Result<AnnotationLayerResponse, AnnotationError> {
        self.annotations
            .create(
                dataset,
                root,
                body.name,
                body.kind,
                source_revision,
                body.coordinate_system,
            )
            .map(|layer| layer.wire())
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn layer(
        &self,
        dataset: &str,
        root: &Path,
        layer: u64,
    ) -> Result<AnnotationLayerResponse, AnnotationError> {
        self.layers(dataset, root)?
            .into_iter()
            .find(|item| item.id == layer)
            .ok_or_else(|| AnnotationError::not_found("annotation layer not found"))
    }

    pub(super) fn delete_layer(
        &self,
        dataset: &str,
        root: &Path,
        layer: u64,
    ) -> Result<(), AnnotationError> {
        self.annotations
            .remove_layer(dataset, root, layer)
            .map_err(AnnotationError::not_found)
    }

    pub(super) fn patch_properties(
        &self,
        dataset: &str,
        root: &Path,
        layer: u64,
        body: AnnotationPropertyPatchRequest,
    ) -> Result<AnnotationPropertyPatchResponse, AnnotationError> {
        self.annotations
            .annotation_property_mutation(dataset, root, layer)
            .patch_properties(body.expected_revision, body.patch)
            .map(|receipt| AnnotationPropertyPatchResponse {
                property_revision: receipt.revision,
                changed: receipt.changed,
            })
            .map_err(|error| {
                let conflict = matches!(error, AnnotationPropertyMutationError::Conflict(_));
                let message = error.into_message();
                if conflict {
                    AnnotationError::conflict(message)
                } else {
                    AnnotationError::bad_request(message)
                }
            })
    }

    pub(super) fn set_visibility(
        &self,
        dataset: &str,
        root: &Path,
        layer: u64,
        visible: bool,
    ) -> Result<AnnotationLayerResponse, AnnotationError> {
        self.annotations
            .edit(dataset, root, layer, |item| {
                item.visible = visible;
                Ok(item.clone())
            })
            .map(|layer| layer.wire())
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn add(
        &self,
        dataset: &str,
        root: &Path,
        layer: u64,
        annotation: AuthoredAnnotation,
    ) -> Result<AuthoredAnnotation, AnnotationError> {
        self.annotations
            .edit(dataset, root, layer, |item| item.add(annotation))
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn update(
        &self,
        dataset: &str,
        root: &Path,
        layer: u64,
        id: u64,
        annotation: AuthoredAnnotation,
    ) -> Result<AuthoredAnnotation, AnnotationError> {
        self.annotations
            .edit(dataset, root, layer, |item| item.update(id, annotation))
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn delete(
        &self,
        dataset: &str,
        root: &Path,
        layer: u64,
        id: u64,
    ) -> Result<(), AnnotationError> {
        self.annotations
            .edit(dataset, root, layer, |item| item.remove(id))
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn detach(
        &self,
        dataset: &str,
        root: &Path,
        layer: u64,
        id: u64,
    ) -> Result<(), AnnotationError> {
        self.annotations
            .edit(dataset, root, layer, |item| item.detach(id))
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn renest(
        &self,
        dataset: &str,
        root: &Path,
        layer: u64,
    ) -> Result<(), AnnotationError> {
        self.annotations
            .edit(dataset, root, layer, |item| {
                item.renest();
                Ok(())
            })
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn save(
        &self,
        dataset: &str,
        root: &Path,
        layer: u64,
    ) -> Result<String, AnnotationError> {
        self.annotations
            .save(dataset, root, layer)
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn save_to(
        &self,
        dataset: &str,
        root: &Path,
        layer: u64,
        session: &LocalSession,
        target: &str,
    ) -> Result<AnnotationSaveReport, AnnotationError> {
        self.annotations
            .save_to(dataset, root, layer, session, target)
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn save_roi(
        &self,
        dataset: &str,
        root: &Path,
        layer: u64,
        session: &LocalSession,
    ) -> Result<RoiSaveReport, AnnotationError> {
        self.annotations
            .save_roi_csv(dataset, root, layer, session)
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn import_roi(
        &self,
        dataset: &str,
        root: &Path,
        session: &LocalSession,
        name: &str,
    ) -> Result<AnnotationLayerResponse, AnnotationError> {
        self.annotations
            .import_roi_table(dataset, root, session, name)
            .map(|layer| layer.wire())
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn import_geojson(
        &self,
        dataset: &str,
        root: &Path,
        layer: u64,
        bytes: &[u8],
    ) -> Result<AnnotationLayerResponse, AnnotationError> {
        self.annotations
            .replace_from_geojson(dataset, root, layer, bytes)
            .map(|layer| layer.wire())
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn physical_objects(
        &self,
        root: &Path,
        session: &LocalSession,
    ) -> Result<PhysicalObjectDocument, AnnotationError> {
        self.sessions
            .physical_objects
            .list(root, session)
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn import_physical_objects(
        &self,
        root: &Path,
        session: &LocalSession,
        document: PhysicalObjectDocument,
    ) -> Result<PhysicalObjectDocument, AnnotationError> {
        let policy = newvolim_io::LocalSourcePolicy::new([root.to_owned()])
            .map_err(|error| AnnotationError::bad_request(error.to_string()))?;
        let source = newvolim_io::LocalZarrStore::open(
            &policy,
            root,
            newvolim_scene::MeshAsset::MAX_ASSET_BYTES,
        )
        .map_err(|error| AnnotationError::bad_request(error.to_string()))?;
        let mut candidate = session.clone();
        self.sessions
            .physical_objects
            .merge_validated(root, session, document, move |annotations| {
                candidate
                    .set_registered_surfaces_from_source(annotations.to_vec(), &source)
                    .map_err(|error| error.to_string())
            })
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn group_physical_objects(&self,root:&Path,session:&LocalSession,request:newvolim_api_contracts::endpoints::PhysicalObjectGroupRequest)->Result<PhysicalObjectDocument,AnnotationError> {
        self.sessions.physical_objects.group(root,session,request).map_err(AnnotationError::bad_request)
    }

    pub(super) fn clear_physical_objects(
        &self,
        root: &Path,
        session: &LocalSession,
    ) -> Result<PhysicalObjectDocument, AnnotationError> {
        self.sessions
            .physical_objects
            .clear(root, session)
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn edit_physical_object(
        &self,
        root: &Path,
        session: &LocalSession,
        id: u64,
        edit: PhysicalObjectDisplayEdit,
    ) -> Result<PhysicalObjectDocument, AnnotationError> {
        self.sessions
            .physical_objects
            .edit(root, session, id, edit)
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn remove_physical_object(
        &self,
        root: &Path,
        session: &LocalSession,
        id: u64,
    ) -> Result<PhysicalObjectDocument, AnnotationError> {
        self.sessions
            .physical_objects
            .remove(root, session, id)
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn instance_layers(
        &self,
        session: &LocalSession,
        annotation_roots: &std::collections::HashMap<String, std::path::PathBuf>,
    ) -> Result<InstanceAnnotationSources, AnnotationError> {
        let mut seen = HashSet::new();
        let mut sources = Vec::new();
        let mut instances = Vec::new();
        for image in session.layer_channels() {
            if seen.insert(image.dataset_id.clone()) {
                let root = annotation_roots
                    .get(&image.dataset_id)
                    .ok_or_else(|| AnnotationError::not_found("annotation source is absent"))?;
                let layers = self
                    .annotations
                    .layers(&image.dataset_id, &root)
                    .map_err(AnnotationError::bad_request)?;
                sources.push(AnnotationDatasetSource {
                    dataset_id: image.dataset_id.clone(),
                    source_revision: image.source_revision.clone(),
                    layers: layers
                        .iter()
                        .map(crate::annotation_store::layer::AnnotationLayer::wire)
                        .collect(),
                });
            }
            instances.push(AnnotationImageInstance {
                layer_id: image.layer_id,
                instance_id: image.instance_id,
                dataset_id: image.dataset_id,
            });
        }
        Ok(InstanceAnnotationSources { sources, instances })
    }

    pub(super) fn instance_owners(
        &self,
        session: &mut LocalSession,
        roots: &std::collections::HashMap<String, std::path::PathBuf>,
        recipe: Option<&newvolim_protocol::TileDisplayRecipe>,
        scene_layers: Option<&[newvolim_protocol::MovieLayerState]>,
    ) -> Result<Vec<(u64, newvolim_protocol::ImageAnnotationOwner)>, AnnotationError> {
        apply_tile_recipe(session, recipe).map_err(AnnotationError::bad_request)?;
        bind_instance_annotations(
            session,
            &self.sessions,
            &self.annotations,
            roots,
            scene_layers,
        )
        .map_err(AnnotationError::bad_request)?;
        let mut rows = session
            .instance_annotation_owners()
            .iter()
            .map(|(id, owner)| (id.0, owner.clone()))
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| row.0);
        Ok(rows)
    }

    pub(super) fn roi_tables(root: &Path) -> Result<Vec<RoiTableSummary>, AnnotationError> {
        AnnotationStore::roi_tables(root).map_err(AnnotationError::bad_request)
    }

    pub(super) fn export_geojson(
        &self,
        dataset: &str,
        root: &Path,
        layer: u64,
    ) -> Result<Vec<u8>, AnnotationError> {
        self.annotations
            .edit(dataset, root, layer, |item| {
                qupath_geojson::write(&item.annotations).map_err(|error| error.to_string())
            })
            .map_err(AnnotationError::bad_request)
    }

    pub(super) fn replace_state(
        &self,
        dataset: &str,
        root: &Path,
        layer: u64,
        items: Vec<AuthoredAnnotation>,
    ) -> Result<AnnotationLayerResponse, AnnotationError> {
        self.annotations
            .edit(dataset, root, layer, |current| {
                current.replace_items(items)?;
                Ok(current.clone())
            })
            .map(|layer| layer.wire())
            .map_err(AnnotationError::bad_request)
    }
}
