//! Dataset-local label images, object tables, and atlas metadata.
//!
//! The image renderer treats intensities as floats. Labels deliberately use a separate path so
//! an id above 2^24 is never rounded on its way to picking, outlining, or an atlas lookup.

use std::{collections::HashMap, fs, path::Path};

#[cfg(test)]
use newvolim_protocol::{FrameGate, GatePlotKind, PolygonGate, RangeGate, TrackGate};
use newvolim_protocol::{OrthogonalPlane, SegmentationSummary};
use ngff_label_map::{
    DomainId, EntityKey, Error as IdentityError, IdScope, IdentityGraph, IdentityResolver,
    LoadedSegmentMap, RelationDescriptor, RelationKind, RelationPath, ScopedId,
};
use ngff_object_table::{DType as NativeDType, TableReader as NativeTableReader};

mod dense_label_edits;
mod measured_features;
mod overlay_loader;
use store::segment_map;

#[cfg(test)]
pub(crate) use segment_map::fixture as segment_map_fixture;
#[cfg(test)]
pub(crate) use segment_map::split_fixture as segment_map_split_fixture;

mod model;
use self::model::{DatasetFeatures, LabelLayer, ObjectTable};
#[cfg(test)]
use self::model::{ReviewDisk, ReviewFlags};
mod operations;
#[cfg(test)]
use operations::decimation_threshold;

#[cfg(test)]
impl ReviewDisk {
    pub(super) fn flags(&self, id: u64, timepoint: Option<u32>) -> ReviewFlags {
        timepoint
            .and_then(|timepoint| {
                self.scoped_states
                    .get(&ScopedId::at_time(timepoint, id))
                    .copied()
            })
            .or_else(|| self.states.get(&id).copied())
            .unwrap_or_default()
    }
}

#[cfg(test)]
pub(super) enum LabelReviewFilter<'a> {
    Objects(
        &'a ObjectTable,
        ReviewDisk,
        bool,
        Option<Vec<bool>>,
        Option<Vec<bool>>,
    ),
    Labels(ReviewDisk, bool),
}

struct LabelIdentityResolver<'a> {
    store: &'a FeatureStore,
    root: &'a Path,
    data: &'a DatasetFeatures,
    label: &'a LabelLayer,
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

    fn resolve_tile_ids(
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

pub(crate) mod store;
use store::FeatureStore;

#[allow(clippy::too_many_arguments)]
fn render_staged_label_plane_tile(
    label: &LabelLayer,
    plane: OrthogonalPlane,
    level: usize,
    cut: u32,
    tile_u: u32,
    tile_v: u32,
    edge: u32,
    outline: bool,
    opacity: f32,
) -> Result<Vec<u8>, String> {
    let level = level.min(label.paths.len().saturating_sub(1));
    let shape = label.levels[level];
    let (h_axis, v_axis, cut_axis) = plane.axes();
    let x0 = tile_u.saturating_mul(edge);
    let y0 = tile_v.saturating_mul(edge);
    if x0 >= shape[h_axis] || y0 >= shape[v_axis] {
        return Err("label tile lies outside the staged array".into());
    }
    let width = edge.min(shape[h_axis] - x0);
    let height = edge.min(shape[v_axis] - y0);
    let halo_x0 = x0.saturating_sub(1);
    let halo_y0 = y0.saturating_sub(1);
    let halo_x1 = (x0 + width + 1).min(shape[h_axis]);
    let halo_y1 = (y0 + height + 1).min(shape[v_axis]);
    let scaled_cut =
        ((cut as u64 * shape[cut_axis] as u64) / label.levels[0][cut_axis].max(1) as u64) as u32;
    let (ids, halo_width, _) = read_label_plane_region(
        label,
        level,
        plane,
        halo_x0,
        halo_y0,
        halo_x1 - halo_x0,
        halo_y1 - halo_y0,
        scaled_cut,
        0,
    )?;
    let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut rgba = vec![0_u8; width as usize * height as usize * 4];
    for y in 0..height {
        for x in 0..width {
            let hx = (x0 + x - halo_x0) as usize;
            let hy = (y0 + y - halo_y0) as usize;
            let id = ids[hy * halo_width as usize + hx];
            if id == 0 {
                continue;
            }
            if outline {
                let at = |xx: isize, yy: isize| -> u64 {
                    if xx < 0 || yy < 0 || xx >= halo_width as isize {
                        0
                    } else {
                        ids.get(yy as usize * halo_width as usize + xx as usize)
                            .copied()
                            .unwrap_or(0)
                    }
                };
                if at(hx as isize - 1, hy as isize) == id
                    && at(hx as isize + 1, hy as isize) == id
                    && at(hx as isize, hy as isize - 1) == id
                    && at(hx as isize, hy as isize + 1) == id
                {
                    continue;
                }
            }
            let color = label
                .colors
                .get(&id)
                .copied()
                .unwrap_or_else(|| hashed_color(id));
            let out = (y as usize * width as usize + x as usize) * 4;
            rgba[out..out + 3].copy_from_slice(&color[..3]);
            rgba[out + 3] = ((alpha as u16 * color[3] as u16) / 255) as u8;
        }
    }
    let frame = palace_png::RgbaFrame::new(width, height, rgba).map_err(|e| e.to_string())?;
    Ok(palace_png::encode_rgba(&frame))
}

fn segmentation_summaries(root: &Path, data: &DatasetFeatures) -> Vec<SegmentationSummary> {
    let mut metadata_files = vec![root.join("zarr.json"), root.join(".zattrs")];
    for parent in [root.join("labels"), root.join("tables")] {
        if let Ok(entries) = fs::read_dir(parent) {
            for entry in entries.flatten().filter(|entry| entry.path().is_dir()) {
                metadata_files.push(entry.path().join("zarr.json"));
                metadata_files.push(entry.path().join(".zattrs"));
            }
        }
    }
    let basename = |value: &str| {
        Path::new(value)
            .file_name()
            .and_then(|value| value.to_str())
            .map(str::to_owned)
    };
    let mut explicit = Vec::<(
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    )>::new();
    for path in metadata_files {
        let Ok(bytes) = fs::read(path) else { continue };
        let Ok(json) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let attrs = json.get("attributes").unwrap_or(&json);
        let Some(result) = attrs.get("segmentation_result") else {
            continue;
        };
        let label = result
            .get("labels")
            .and_then(|value| value.as_str())
            .and_then(basename);
        let objects = result
            .get("objects")
            .and_then(|value| value.as_str())
            .and_then(basename);
        let identity = result
            .get("identity")
            .and_then(|value| value.as_str())
            .map(str::to_owned);
        let label_identity = result
            .get("label_value")
            .and_then(|value| value.as_str())
            .map(str::to_owned);
        let name = result
            .get("id")
            .or_else(|| result.get("name"))
            .and_then(|value| value.as_str())
            .map(str::to_owned)
            .or_else(|| objects.clone())
            .or_else(|| label.clone());
        if let Some(name) = name {
            if !explicit
                .iter()
                .any(|(existing, _, _, _, _)| existing == &name)
            {
                explicit.push((name, label, objects, identity, label_identity));
            }
        }
    }
    let mut used_labels = std::collections::HashSet::new();
    let mut used_objects = std::collections::HashSet::new();
    let mut summaries = Vec::new();
    for (name, label, objects, identity, label_identity) in explicit {
        let label =
            label.filter(|candidate| data.labels.iter().any(|item| &item.name == candidate));
        let objects =
            objects.filter(|candidate| data.objects.iter().any(|item| &item.name == candidate));
        if label.is_none() && objects.is_none() {
            continue;
        }
        used_labels.extend(label.iter().cloned());
        used_objects.extend(objects.iter().cloned());
        let object_table = objects
            .as_ref()
            .and_then(|name| data.objects.iter().find(|item| &item.name == name));
        let actual_identity = object_table.and_then(|item| item.identity_column.clone());
        let identity_column = identity.or(actual_identity);
        let mapping_valid = label_identity
            .as_ref()
            .is_none_or(|label_value| identity_column.as_ref() == Some(label_value));
        let reviewable = object_table.is_some_and(|item| item.ids.is_some()) && mapping_valid;
        summaries.push(SegmentationSummary {
            name,
            label,
            objects,
            reviewable,
            identity_column,
            label_identity,
        });
    }
    let mut names = data
        .labels
        .iter()
        .filter(|item| !used_labels.contains(&item.name))
        .map(|item| item.name.clone())
        .chain(
            data.objects
                .iter()
                .filter(|item| !used_objects.contains(&item.name))
                .map(|item| item.name.clone()),
        )
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    for name in names {
        let label = data
            .labels
            .iter()
            .find(|item| item.name == name && !used_labels.contains(&item.name))
            .map(|item| item.name.clone());
        let objects = data
            .objects
            .iter()
            .find(|item| item.name == name && !used_objects.contains(&item.name));
        summaries.push(SegmentationSummary {
            name,
            label,
            objects: objects.map(|item| item.name.clone()),
            reviewable: objects.is_some_and(|item| item.ids.is_some()),
            identity_column: objects.and_then(|item| item.identity_column.clone()),
            label_identity: objects.and_then(|item| item.identity_column.clone()),
        });
    }
    summaries.sort_by(|a, b| a.name.cmp(&b.name));
    summaries
}

mod discovery;
use discovery::{hashed_color, read_label_plane_region};
mod object_io;
#[cfg(test)]
use object_io::read_csv_table_with_identity;
#[cfg(test)]
use object_io::read_object_cache;
use object_io::table_region;
use object_io::trail_event_color;

#[cfg(test)]
fn read_csv_table(path: &Path, name: String) -> Result<ObjectTable, String> {
    read_csv_table_with_identity(path, name, None)
}

#[cfg(test)]
mod tests;
