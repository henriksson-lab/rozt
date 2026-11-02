use std::{collections::HashMap, path::Path};

use ngff_label_map::{
    DomainId, EntityKey, Error as IdentityError, IdScope, IdentityGraph, IdentityResolver,
    LoadedSegmentMap, RelationDescriptor, RelationKind, RelationPath, ScopedId,
};

use crate::features::{
    model::{DatasetFeatures, LabelLayer, ObjectTable},
    store::FeatureStore,
};

pub(in crate::features::store) struct LabelIdentityResolver<'a> {
    pub(in crate::features::store) store: &'a FeatureStore,
    pub(in crate::features::store) root: &'a Path,
    pub(in crate::features::store) data: &'a DatasetFeatures,
    pub(in crate::features::store) label: &'a LabelLayer,
}

impl LabelIdentityResolver<'_> {
    fn invalid(error: impl std::fmt::Display) -> IdentityError {
        IdentityError::Invalid(error.to_string())
    }

    fn tracking(&self) -> Option<(&crate::tracking::TrackingSet, Option<&ObjectTable>)> {
        let tracking = self.data.tracking.iter().find(|set| {
            set.label.as_deref() == Some(self.label.name.as_str())
                || set.track_label.as_deref() == Some(self.label.name.as_str())
        })?;
        let detections = if tracking.track_label.as_deref() == Some(self.label.name.as_str()) {
            None
        } else {
            self.data
                .objects
                .iter()
                .find(|table| table.name == tracking.detections)
        };
        Some((tracking, detections))
    }

    fn in_target_scope(
        &self,
        relation: &RelationDescriptor,
        source: ScopedId,
        local_id: u64,
    ) -> ScopedId {
        match self.graph().metadata().domains[&relation.to].scope {
            IdScope::Dataset => ScopedId::dataset(local_id),
            IdScope::Timepoint => ScopedId {
                local_id,
                timepoint: source.timepoint,
            },
        }
    }

    fn resolve_tile_ids_with_map(
        &self,
        ids: &mut [u64],
        timepoint: u32,
        path: &RelationPath,
        segment_map: Option<&LoadedSegmentMap>,
    ) -> Result<(), String> {
        let stored = &self.graph().metadata().stored_domain;
        let scope = self.graph().metadata().domains[stored].scope;
        let mut mapped = HashMap::<u64, u64>::new();
        for id in ids {
            if *id == 0 {
                continue;
            }
            let original = *id;
            *id = if let Some(value) = mapped.get(&original) {
                *value
            } else {
                let source = EntityKey {
                    domain: stored.clone(),
                    id: match scope {
                        IdScope::Dataset => ScopedId::dataset(original),
                        IdScope::Timepoint => ScopedId::at_time(timepoint, original),
                    },
                };
                let value = self
                    .graph()
                    .resolve(path, source, |relation, source| {
                        if relation.kind == RelationKind::Partition
                            && !self.label.scoped_relations.contains_key(&relation.name)
                        {
                            // The segment-map cache was refreshed once for this complete tile.
                            // Calling `apply_relation` here would stat the same map once for every
                            // distinct fragment (seconds on network filesystems).
                            let local_id = segment_map.map_or(source.local_id, |loaded| {
                                loaded.map().get(source.local_id)
                            });
                            Ok(Some(self.in_target_scope(relation, source, local_id)))
                        } else {
                            self.apply_relation(relation, source)
                        }
                    })
                    .map_err(|error| error.to_string())?
                    .map_or(0, |entity| entity.id.local_id);
                mapped.insert(original, value);
                value
            };
        }
        Ok(())
    }

    pub(in crate::features::store) fn resolve_tile_ids(
        &self,
        ids: &mut [u64],
        target: &DomainId,
        timepoint: u32,
    ) -> Result<(), String> {
        let stored = &self.graph().metadata().stored_domain;
        let path = self
            .graph()
            .path(stored, target)
            .map_err(|error| error.to_string())?;
        let needs_map = path.relations.iter().any(|index| {
            self.graph().metadata().relations[*index].kind == RelationKind::Partition
                && !self
                    .label
                    .scoped_relations
                    .contains_key(&self.graph().metadata().relations[*index].name)
        });
        if needs_map {
            if let Some(result) =
                self.store
                    .segment_maps()
                    .with_segment_map(self.root, self.label, |loaded| {
                        self.resolve_tile_ids_with_map(ids, timepoint, &path, Some(loaded))
                    })?
            {
                return result;
            }
        }
        self.resolve_tile_ids_with_map(ids, timepoint, &path, None)
    }
}

impl IdentityResolver for LabelIdentityResolver<'_> {
    fn graph(&self) -> &IdentityGraph {
        self.label
            .identity_graph
            .as_ref()
            .expect("every discovered label has an identity graph")
    }

    fn relation_revision(&self, relation: &RelationDescriptor) -> ngff_label_map::Result<u64> {
        if let Some(stored) = self.label.scoped_relations.get(&relation.name) {
            return Ok(stored.revision);
        }
        match relation.kind {
            RelationKind::Partition => self
                .store
                .segment_maps()
                .with_segment_map(self.root, self.label, |map| map.revision())
                .map_err(Self::invalid)
                .map(|revision| revision.unwrap_or(0)),
            RelationKind::Column | RelationKind::GraphComponent => self
                .tracking()
                .map(|(tracking, _)| tracking.generation)
                .ok_or_else(|| Self::invalid("identity relation has no tracking result")),
            RelationKind::Identity | RelationKind::Lookup => Ok(0),
        }
    }

    fn apply_relation(
        &self,
        relation: &RelationDescriptor,
        source: ScopedId,
    ) -> ngff_label_map::Result<Option<ScopedId>> {
        if let Some(stored) = self.label.scoped_relations.get(&relation.name) {
            return stored.resolve(source);
        }
        let mapped = match relation.kind {
            RelationKind::Partition => self
                .store
                .segment_maps()
                .with_segment_map(self.root, self.label, |map| map.map().get(source.local_id))
                .map_err(Self::invalid)?
                .unwrap_or(source.local_id),
            RelationKind::Column => {
                let (tracking, Some(table)) = self.tracking().ok_or_else(|| {
                    Self::invalid("tracking relation or detections table is unavailable")
                })?
                else {
                    return Ok(None);
                };
                let Some(row) = table.rows_by_id.get(&source.local_id).copied() else {
                    return Ok(None);
                };
                let Some(track) = tracking.track_of(row) else {
                    return Ok(None);
                };
                track
            }
            RelationKind::GraphComponent => {
                let (tracking, _) = self
                    .tracking()
                    .ok_or_else(|| Self::invalid("lineage relation is unavailable"))?;
                let Some(lineage) = tracking.lineage_of(source.local_id) else {
                    return Ok(None);
                };
                lineage
            }
            RelationKind::Identity => source.local_id,
            RelationKind::Lookup => {
                return Err(Self::invalid(
                    "lookup identity relations are not loaded yet",
                ));
            }
        };
        Ok(Some(self.in_target_scope(relation, source, mapped)))
    }

    fn relation_members(
        &self,
        relation: &RelationDescriptor,
        target: ScopedId,
    ) -> ngff_label_map::Result<Vec<ScopedId>> {
        if let Some(stored) = self.label.scoped_relations.get(&relation.name) {
            return stored.members(target);
        }
        let ids = match relation.kind {
            RelationKind::Partition => self
                .store
                .segment_maps()
                .with_segment_map(self.root, self.label, |map| {
                    map.map().fragments_of(target.local_id)
                })
                .map_err(Self::invalid)?
                .unwrap_or_else(|| vec![target.local_id]),
            RelationKind::Column => {
                let (tracking, Some(table)) = self.tracking().ok_or_else(|| {
                    Self::invalid("tracking relation or detections table is unavailable")
                })?
                else {
                    return Ok(Vec::new());
                };
                let Some(row_ids) = table.ids.as_ref() else {
                    return Ok(Vec::new());
                };
                tracking
                    .track_of_row
                    .iter()
                    .enumerate()
                    .filter_map(|(row, track)| (*track == target.local_id).then_some(row_ids[row]))
                    .collect()
            }
            RelationKind::GraphComponent => self
                .tracking()
                .into_iter()
                .flat_map(|(tracking, _)| &tracking.lineage_of_track)
                .filter_map(|(track, lineage)| (*lineage == target.local_id).then_some(*track))
                .collect(),
            RelationKind::Identity => vec![target.local_id],
            RelationKind::Lookup => {
                return Err(Self::invalid(
                    "lookup identity relations are not loaded yet",
                ));
            }
        };
        let source_scope = self.graph().metadata().domains[&relation.from].scope;
        Ok(ids
            .into_iter()
            .map(|local_id| ScopedId {
                local_id,
                timepoint: if source_scope == IdScope::Timepoint {
                    target.timepoint
                } else {
                    None
                },
            })
            .collect())
    }
}
