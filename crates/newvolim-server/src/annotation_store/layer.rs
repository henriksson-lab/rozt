use std::{collections::HashSet, sync::Arc};

use newvolim_protocol::{
    properties::ports::PropertySubjectResolver, AnnotationLayerKind, LandmarkCoordinateSystem,
    PropertyMutationReceipt, PropertyPatch, PropertyScope, PropertySourceId,
};
use newvolim_scene::authoring::{containing_parent, Annotation, AnnotationPropertySet};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::versioned_document::next_durable_revision;

use super::model::{
    annotation_layer_schema_version, is_descendant, validate_annotation, validate_landmark,
    AnnotationLayerDescriptor,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnotationLayer {
    pub id: u64,
    pub name: String,
    pub visible: bool,
    /// Immutable annotation revision shared by API snapshots and render bindings. Edits use
    /// `Arc::make_mut`, so an ordinary read of a large trace graph never clones its topology.
    pub annotations: Arc<Vec<Annotation>>,
    pub dirty: bool,
    pub save_target: String,
    #[serde(default)]
    pub kind: AnnotationLayerKind,
    #[serde(default = "annotation_layer_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub dataset_id: String,
    #[serde(default)]
    pub source_revision: String,
    #[serde(default)]
    pub property_revision: u64,
    /// Opaque FeatureCollection members from QuPath. Per-feature foreign members live on each
    /// annotation; neither representation participates in render preparation.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub qupath_foreign: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinate_system: Option<LandmarkCoordinateSystem>,
    #[serde(skip)]
    pub(super) next_id: u64,
}

impl AnnotationLayer {
    pub fn wire(&self) -> newvolim_protocol::AnnotationLayerWire<Vec<Annotation>> {
        newvolim_protocol::AnnotationLayerWire {
            id: self.id,
            name: self.name.clone(),
            visible: self.visible,
            annotations: self.annotations.as_ref().clone(),
            dirty: self.dirty,
            save_target: self.save_target.clone(),
            kind: self.kind,
            schema_version: self.schema_version,
            dataset_id: self.dataset_id.clone(),
            source_revision: self.source_revision.clone(),
            property_revision: self.property_revision,
            coordinate_system: self.coordinate_system.clone(),
        }
    }

    pub(super) fn new(id: u64, name: String, annotations: Vec<Annotation>) -> Self {
        // GeoJSON parser IDs are row indices. Standard generated landmark IDs
        // preserve stable numeric ownership across reloads, including deletions.
        let preferred: Vec<Option<u64>> = annotations
            .iter()
            .map(|item| {
                item.semantic.as_ref().and_then(|semantic| match semantic {
                    newvolim_protocol::AnnotationSemantic::Graph(_) | newvolim_protocol::AnnotationSemantic::Box3d(_) => None,
                    newvolim_protocol::AnnotationSemantic::Landmark(landmark) => landmark
                        .landmark_id
                        .strip_prefix("landmark-")
                        .and_then(|id| id.parse::<u64>().ok())
                        .filter(|&id| id > 0 && id < u64::MAX),
                })
            })
            .collect();
        let reserved: HashSet<u64> = preferred.iter().flatten().copied().collect();
        let mut used = HashSet::new();
        let mut available = 1;
        let assigned: Vec<u64> = preferred
            .into_iter()
            .map(|preferred| {
                if let Some(id) = preferred.filter(|id| used.insert(*id)) {
                    return id;
                }
                while reserved.contains(&available) || used.contains(&available) {
                    available += 1;
                }
                used.insert(available);
                available
            })
            .collect();
        let next_id = assigned
            .iter()
            .copied()
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let annotations = annotations
            .into_iter()
            .enumerate()
            .map(|(index, mut item)| {
                item.parent = item
                    .parent
                    .and_then(|old| assigned.get(old as usize).copied());
                item.id = assigned[index];
                item
            })
            .collect::<Vec<_>>();
        let save_target = format!("annotations/{name}");
        Self {
            id,
            name,
            visible: true,
            annotations: Arc::new(annotations),
            dirty: false,
            save_target,
            kind: AnnotationLayerKind::Annotation,
            schema_version: annotation_layer_schema_version(),
            dataset_id: String::new(),
            source_revision: String::new(),
            property_revision: 0,
            qupath_foreign: Map::new(),
            coordinate_system: None,
            next_id,
        }
    }

    pub(super) fn descriptor(&self) -> AnnotationLayerDescriptor {
        AnnotationLayerDescriptor {
            kind: self.kind,
            schema_version: self.schema_version,
            dataset_id: self.dataset_id.clone(),
            source_revision: self.source_revision.clone(),
            coordinate_system: self.coordinate_system.clone(),
        }
    }

    pub(crate) fn add(&mut self, mut item: Annotation) -> Result<Annotation, String> {
        if self.annotations.len() >= 100_000 {
            return Err("annotation layer exceeds 100,000 objects".into());
        }
        self.validate_item(&item)?;
        item.parent = containing_parent(&self.annotations, &item);
        item.id = self.next_id;
        if let Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) =
            item.semantic.as_mut()
        {
            if landmark.landmark_id.trim().is_empty() {
                landmark.landmark_id = format!("landmark-{}", item.id);
            }
        }
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or("annotation IDs exhausted")?;
        Arc::make_mut(&mut self.annotations).push(item.clone());
        self.advance_property_revision()?;
        self.dirty = true;
        Ok(item)
    }

    pub(crate) fn update(&mut self, id: u64, mut item: Annotation) -> Result<Annotation, String> {
        self.validate_item(&item)?;
        let slot = Arc::make_mut(&mut self.annotations)
            .iter_mut()
            .find(|old| old.id == id)
            .ok_or("annotation not found")?;
        item.id = id;
        item.parent = slot.parent;
        *slot = item.clone();
        self.advance_property_revision()?;
        self.dirty = true;
        Ok(item)
    }

    pub(crate) fn remove(&mut self, id: u64) -> Result<(), String> {
        let parent = self
            .annotations
            .iter()
            .find(|item| item.id == id)
            .ok_or("annotation not found")?
            .parent;
        let annotations = Arc::make_mut(&mut self.annotations);
        annotations.retain(|item| item.id != id);
        for item in annotations {
            if item.parent == Some(id) {
                item.parent = parent;
            }
        }
        self.advance_property_revision()?;
        self.dirty = true;
        Ok(())
    }

    pub(crate) fn detach(&mut self, id: u64) -> Result<(), String> {
        let item = Arc::make_mut(&mut self.annotations)
            .iter_mut()
            .find(|item| item.id == id)
            .ok_or("annotation not found")?;
        item.parent = None;
        self.dirty = true;
        Ok(())
    }

    pub(crate) fn renest(&mut self) {
        let original = self.annotations.as_ref().clone();
        for item in Arc::make_mut(&mut self.annotations) {
            let mut without = original.clone();
            without.retain(|other| {
                other.id != item.id && !is_descendant(&original, other.id, item.id)
            });
            item.parent = containing_parent(&without, item);
        }
        self.dirty = true;
    }

    pub(crate) fn replace_items(&mut self, items: Vec<Annotation>) -> Result<(), String> {
        if items.len() > 100_000 {
            return Err("annotation layer exceeds 100,000 objects".into());
        }
        let mut ids = std::collections::HashSet::new();
        for item in &items {
            self.validate_item(item)?;
            if item.id == 0 || !ids.insert(item.id) {
                return Err("annotation IDs must be unique and nonzero".into());
            }
        }
        if items
            .iter()
            .any(|item| item.parent.is_some_and(|parent| !ids.contains(&parent)))
        {
            return Err("annotation parent ID does not exist".into());
        }
        self.next_id = items
            .iter()
            .map(|item| item.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or("annotation IDs exhausted")?;
        self.annotations = Arc::new(items);
        self.advance_property_revision()?;
        self.dirty = true;
        Ok(())
    }

    pub(super) fn property_scope(&self) -> Result<PropertyScope, String> {
        Ok(PropertyScope {
            dataset_id: newvolim_protocol::DatasetId(self.dataset_id.clone()),
            publication: None,
            source_id: PropertySourceId::new(format!("annotation-layer:{}", self.id))
                .map_err(str::to_owned)?,
            source_revision: self.source_revision.clone(),
        })
    }

    pub(super) fn patch_properties(
        &mut self,
        expected_revision: u64,
        patch: PropertyPatch,
    ) -> Result<PropertyMutationReceipt<u64>, String> {
        if expected_revision != self.property_revision {
            return Err(format!(
                "annotation property revision conflict: expected {expected_revision}, current {}",
                self.property_revision
            ));
        }
        if patch.scope != self.property_scope()? {
            return Err("property patch scope does not identify this annotation layer".into());
        }
        AnnotationPropertySet::new(&self.annotations)
            .validate_property_subject(&patch.scope, &patch.subject)?;
        let annotation_id = match &patch.subject {
            newvolim_protocol::PropertySubject::Annotation { annotation_id } => annotation_id
                .parse::<u64>()
                .map_err(|_| "annotation property subject ID is not numeric")?,
            _ => return Err("annotation property patch requires an annotation subject".into()),
        };
        let mut annotations = self.annotations.as_ref().clone();
        let annotation = annotations
            .iter_mut()
            .find(|annotation| annotation.id == annotation_id)
            .ok_or("annotation property subject does not exist")?;
        let changed = annotation.apply_property_patch(&patch)?;
        if changed {
            self.advance_property_revision()?;
            self.annotations = Arc::new(annotations);
            self.dirty = true;
        }
        Ok(PropertyMutationReceipt {
            revision: self.property_revision,
            changed,
        })
    }

    fn advance_property_revision(&mut self) -> Result<(), String> {
        self.property_revision =
            next_durable_revision(self.property_revision).map_err(|error| error.to_string())?;
        Ok(())
    }

    pub(super) fn validate_item(&self, item: &Annotation) -> Result<(), String> {
        validate_annotation(item)?;
        match (self.kind, &item.semantic) {
            (
                AnnotationLayerKind::Landmark,
                Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)),
            ) => validate_landmark(&landmark, self.coordinate_system.as_ref()),
            (AnnotationLayerKind::Landmark, _) => {
                Err("landmark layers accept only typed landmark observations".into())
            }
            (
                AnnotationLayerKind::Annotation,
                Some(newvolim_protocol::AnnotationSemantic::Graph(graph)),
            ) => {
                graph.validate()?;
                if graph.coordinate_system.dataset_id != self.dataset_id
                    || graph.coordinate_system.source_revision != self.source_revision
                {
                    return Err("trace graph coordinate system does not identify its source dataset revision".into());
                }
                Ok(())
            }
            (AnnotationLayerKind::Annotation, Some(newvolim_protocol::AnnotationSemantic::Box3d(bounds))) => {
                bounds.validate()?;
                if bounds.dataset_id != self.dataset_id || bounds.source_revision != self.source_revision {
                    return Err("box source does not identify its owning dataset revision".into());
                }
                Ok(())
            }
            (AnnotationLayerKind::Annotation, Some(_)) => {
                Err("typed landmark observations require a landmark layer".into())
            }
            (AnnotationLayerKind::Annotation, None) => Ok(()),
        }
    }
}
