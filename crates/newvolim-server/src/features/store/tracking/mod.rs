use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

use fs2::FileExt;
use newvolim_protocol::{
    properties::ports::{PropertySubjectAdapter, PropertySubjectResolver},
    DaughterOutcome, DivisionAnnotation, DivisionOutcome, GateDefinition, LegacyLineagePropertyKey,
    LineageAnnotationMutation, LineageAnnotationOperation, LineageAnnotationSnapshot,
    LineagePropertyValue, ObjectPoint, ObjectQueryResult, PropertyScope, PropertySubject,
    PropertyValue, RegionCount, TrackingEditRequest, TrackingEditResponse,
};
use ngff_label_map::{ScopedId, TrackingIdentityState};

use self::state::TrackingFeatureStore;
use super::{catalog::FeatureCatalog, labels::LabelFeatures, query_store::ObjectQueryStore};
use crate::features::{
    label_map_adapter::{tracking_edit_to_wire, tracking_operation_to_engine},
    model::{ColumnValues, DatasetFeatures, ObjectTable},
    operations::{decimation_key, decimation_threshold, logical_review_flags, splitmix64},
    review::ReviewFeatures,
};
use crate::versioned_document::{next_durable_revision, VersionedDocument};

pub(super) mod state;

pub(crate) struct TrackingFeatures {
    catalog: FeatureCatalog,
    labels: LabelFeatures,
    reviews: ReviewFeatures,
    queries: ObjectQueryStore,
    tracking: TrackingFeatureStore,
}

/// Tracking's narrow implementation of canonical subject resolution. It deliberately has no
/// mutation or topology authority; legacy HTTP operations are adapted to canonical subjects and
/// values before the existing revisioned sidecar is changed.
struct TrackingPropertySubjects<'a> {
    tracking: &'a crate::features::tracking::TrackingSet,
}

impl TrackingPropertySubjects<'_> {
    fn validate_subject(&self, subject: &PropertySubject) -> Result<(), String> {
        subject.validate().map_err(str::to_owned)?;
        match *subject {
            PropertySubject::Track { track_id } => self
                .tracking
                .tracks
                .contains_key(&track_id)
                .then_some(())
                .ok_or_else(|| "unknown track".into()),
            PropertySubject::Lineage { lineage_id } => self
                .tracking
                .lineage_of_track
                .values()
                .any(|id| *id == lineage_id)
                .then_some(())
                .ok_or_else(|| "unknown lineage".into()),
            PropertySubject::Division { parent_track_id } => self
                .tracking
                .tracks
                .get(&parent_track_id)
                .is_some_and(|track| track.children.len() >= 2)
                .then_some(())
                .ok_or_else(|| "selected track is not a division event".into()),
            PropertySubject::TrackingLink { link_id } => self
                .tracking
                .link_ids
                .contains(&link_id)
                .then_some(())
                .ok_or_else(|| "unknown or edited tracking link".into()),
            _ => Err("property subject does not belong to tracking".into()),
        }
    }
}

impl PropertySubjectResolver for TrackingPropertySubjects<'_> {
    type Error = String;

    fn validate_property_subject(
        &self,
        scope: &PropertyScope,
        subject: &PropertySubject,
    ) -> Result<(), Self::Error> {
        scope.validate().map_err(str::to_owned)?;
        self.validate_subject(subject)
    }
}

impl TrackingFeatures {
    pub(super) fn new(
        catalog: FeatureCatalog,
        labels: LabelFeatures,
        reviews: ReviewFeatures,
        queries: ObjectQueryStore,
        tracking: TrackingFeatureStore,
    ) -> Self {
        Self {
            catalog,
            labels,
            reviews,
            queries,
            tracking,
        }
    }

    fn invalidate_dataset(&self, root: &Path) -> Result<(), String> {
        self.catalog.invalidate_dataset(root)?;
        self.queries.invalidate_dataset(root)?;
        self.reviews.invalidate_dataset(root)
    }

    fn identity_path(&self, root: &Path, name: &str) -> PathBuf {
        self.catalog
            .state_dataset_dir(root)
            .map(|state| {
                state
                    .join("tracking")
                    .join(name)
                    .join("identity-state.json")
            })
            .unwrap_or_else(|| root.join("tracking").join(name).join("identity-state.json"))
    }

    fn source_identity_path(root: &Path, name: &str) -> PathBuf {
        root.join("tracking").join(name).join("identity-state.json")
    }

    fn synthesize_identity(
        set: &crate::features::tracking::TrackingSet,
        ids: &[u64],
    ) -> Result<TrackingIdentityState, String> {
        let track_of_detection = ids
            .iter()
            .enumerate()
            .map(|(row, id)| {
                Ok((
                    ScopedId::at_time(set.time_of_row[row], *id),
                    *set.track_of_row.get(row).ok_or("tracking row is missing")?,
                ))
            })
            .collect::<Result<BTreeMap<_, _>, String>>()?;
        let mut links = BTreeMap::new();
        for node in set.tracks.values() {
            for pair in node.rows.windows(2) {
                links.insert(
                    (
                        ScopedId::at_time(set.time_of_row[pair[0]], ids[pair[0]]),
                        ScopedId::at_time(set.time_of_row[pair[1]], ids[pair[1]]),
                    ),
                    crate::features::tracking::KIND_CONTINUE,
                );
            }
            let Some(&last) = node.rows.last() else {
                continue;
            };
            for edge in &node.children {
                let Some(&first) = set
                    .tracks
                    .get(&edge.track)
                    .and_then(|child| child.rows.first())
                else {
                    continue;
                };
                links.insert(
                    (
                        ScopedId::at_time(set.time_of_row[last], ids[last]),
                        ScopedId::at_time(set.time_of_row[first], ids[first]),
                    ),
                    edge.kind,
                );
            }
        }
        TrackingIdentityState::new(track_of_detection, set.lineage_of_track.clone(), links)
            .map_err(|error| error.to_string())
    }

    pub(crate) fn mutate_identity(
        &self,
        root: &Path,
        name: &str,
        request: TrackingEditRequest,
    ) -> Result<TrackingEditResponse, String> {
        validate_feature_name(name)?;
        let data = self.catalog.dataset(root)?;
        let set = data
            .tracking
            .iter()
            .find(|set| set.detections == name)
            .ok_or("unknown tracking result")?;
        let table = data
            .objects
            .iter()
            .find(|table| table.name == name)
            .ok_or("unknown object table")?;
        let ids = table.ids.as_ref().ok_or("tracking table has no IDs")?;
        let target = self.identity_path(root, name);
        let directory = target.parent().expect("identity state has parent");
        fs::create_dir_all(directory).map_err(|error| error.to_string())?;
        let lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(directory.join(".identity.lock"))
            .map_err(|error| error.to_string())?;
        FileExt::lock_exclusive(&lock).map_err(|error| error.to_string())?;
        let source = Self::source_identity_path(root, name);
        let mut state = if target.is_file() {
            serde_json::from_slice(&fs::read(&target).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?
        } else if source.is_file() {
            serde_json::from_slice(&fs::read(source).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?
        } else {
            Self::synthesize_identity(set, ids)?
        };
        let transaction_id = request.transaction_id;
        let mut edit = state
            .apply(
                request.expected_revision,
                tracking_operation_to_engine(request.operation),
            )
            .map_err(|error| error.to_string())?;
        edit.transaction_id = transaction_id;
        let mut effective_tracking = set.as_ref().clone();
        effective_tracking.apply_identity_state(ids, &state)?;
        let temporary = directory.join(".identity-state.tmp");
        fs::write(
            &temporary,
            serde_json::to_vec_pretty(&state).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        fs::rename(temporary, &target).map_err(|error| error.to_string())?;
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(directory.join("identity-edits.jsonl"))
            .map_err(|error| error.to_string())?;
        serde_json::to_writer(&mut log, &edit).map_err(|error| error.to_string())?;
        log.write_all(b"\n").map_err(|error| error.to_string())?;
        log.sync_all().map_err(|error| error.to_string())?;
        self.reconcile_lineage_annotation_subjects(root, name, &effective_tracking)?;
        drop(data);
        self.invalidate_dataset(root)?;
        Ok(TrackingEditResponse {
            revision: state.revision,
            edit: tracking_edit_to_wire(edit),
        })
    }
}

fn validate_feature_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
        Err("invalid segmentation name".into())
    } else {
        Ok(())
    }
}

impl TrackingFeatures {
    pub fn object_categories(&self, root: &Path, name: &str, query: newvolim_protocol::CategorySearch)
        -> Result<Vec<newvolim_protocol::CategoryValue>, String>
    {
        const LIMIT: usize = 40;
        let data = self.catalog.dataset(root)?;
        let table = data.objects.iter().find(|table| table.name == name).ok_or("unknown object table")?;
        let review = self.reviews.review(root, table)?;
        let values = table.columns.iter().find(|(name, _)| *name == query.field).map(|(_, values)| values)
            .ok_or("unknown marker field")?;
        let term = query.search.trim().to_lowercase();
        let mut counts = BTreeMap::<String, u64>::new();
        for row in 0..table.positions.len() {
            let Some(value) = values.category(row) else { continue };
            if !value.to_lowercase().contains(&term) || logical_review_flags(table, &review, row).1 {
                continue;
            }
            if let Some(count) = counts.get_mut(value.as_ref()) {
                *count += 1;
            } else if counts.len() < LIMIT || counts.last_key_value().is_some_and(|(last, _)| value.as_ref() < last.as_str()) {
                counts.insert(value.into_owned(), 1);
                if counts.len() > LIMIT { counts.pop_last(); }
            }
        }
        Ok(counts.into_iter().map(|(value, count)| newvolim_protocol::CategoryValue { value, count }).collect())
    }

    #[cfg(test)]
    pub fn query_objects(
        &self,
        root: &Path,
        name: &str,
        bounds: [f64; 6],
        max: usize,
    ) -> Result<ObjectQueryResult, String> {
        self.query_objects_filtered(root, name, bounds, max, false, None, true, None)
    }

    /// Objects of one table inside `bounds`; `time` restricts a timed table to that timepoint.
    #[allow(clippy::too_many_arguments)]
    pub fn query_objects_filtered(
        &self,
        root: &Path,
        name: &str,
        bounds: [f64; 6],
        max: usize,
        toggled_only: bool,
        gate: Option<&GateDefinition>,
        include_values: bool,
        time: Option<u32>,
    ) -> Result<ObjectQueryResult, String> {
        let data = self.catalog.dataset(root)?;
        let table = data
            .objects
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown object table")?;
        let review = self.reviews.review(root, table)?;
        let mut matches =
            self.reviews
                .matching_rows(root, table, bounds, toggled_only, gate, time)?;
        let total = matches.len();
        // Above `max`, show the same deterministic, unbiased subset the 3D view uses instead of
        // nothing: an identity hash below a quantized keep fraction (see `decimation_threshold`).
        let decimated = total > max;
        if let Some(threshold) = decimation_threshold(total, max) {
            matches.retain(|&row| decimation_key(table, row) < threshold);
            matches.truncate(max);
        }
        let points = matches
            .into_iter()
            .map(|row| ObjectPoint {
                row: row as u64,
                id: table.ids.as_ref().and_then(|ids| ids.get(row)).copied(),
                x: table.positions[row][2],
                y: table.positions[row][1],
                z: table.positions[row][0],
                values: if include_values {
                    table
                        .columns
                        .iter()
                        .map(|(_, values)| values.marker_value(row))
                        .collect()
                } else {
                    Vec::new()
                },
                toggled: logical_review_flags(table, &review, row).0,
            })
            .collect();
        Ok(ObjectQueryResult {
            points,
            total: total as u64,
            too_dense: false,
            decimated,
        })
    }

    /// The detections table `name` and its tracking set.
    pub(in crate::features) fn tracked(
        &self,
        root: &Path,
        name: &str,
    ) -> Result<
        (
            Arc<DatasetFeatures>,
            usize,
            Arc<crate::features::tracking::TrackingSet>,
        ),
        String,
    > {
        let data = self.catalog.dataset(root)?;
        let index = data
            .objects
            .iter()
            .position(|table| table.name == name)
            .ok_or("unknown object table")?;
        let set = data.objects[index]
            .tracking
            .clone()
            .ok_or("object table has no tracking result")?;
        Ok((data, index, set))
    }

    pub(in crate::features) fn detection_point(
        table: &ObjectTable,
        set: &crate::features::tracking::TrackingSet,
        row: usize,
    ) -> newvolim_protocol::DetectionPoint {
        let [z, y, x] = table.positions[row];
        newvolim_protocol::DetectionPoint {
            row: row as u64,
            id: table.ids.as_ref().and_then(|ids| ids.get(row)).copied(),
            t: set.time_of_row[row],
            x,
            y,
            z,
        }
    }

    /// One track: its detections in time order and its neighbours.
    pub fn tracking_track(
        &self,
        root: &Path,
        name: &str,
        track: u64,
    ) -> Result<newvolim_protocol::TrackDetail, String> {
        let (data, index, set) = self.tracked(root, name)?;
        let table = &data.objects[index];
        let node = set.tracks.get(&track).ok_or("unknown track")?;
        Ok(newvolim_protocol::TrackDetail {
            track_id: track,
            t_start: node.t_start,
            t_end: node.t_end,
            start_reason: node.start_reason,
            end_reason: node.end_reason,
            parents: node.parents.clone(),
            children: node.children.clone(),
            detections: node
                .rows
                .iter()
                .map(|&row| Self::detection_point(table, &set, row))
                .collect(),
            name: set.names.get(&track).cloned(),
        })
    }

    pub fn tracking_lineage(
        &self,
        root: &Path,
        name: &str,
        track: u64,
        up: Option<u32>,
        down: Option<u32>,
    ) -> Result<newvolim_protocol::LineageResponse, String> {
        let (_, _, set) = self.tracked(root, name)?;
        if !set.tracks.contains_key(&track) {
            return Err("unknown track".into());
        }
        Ok(set.lineage(track, up, down, 2_000))
    }

    pub(in crate::features) fn lineage_annotation_path(&self, root: &Path, name: &str) -> PathBuf {
        let mut hash = 0xcbf29ce484222325_u64;
        for byte in name.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        self.catalog
            .state_dataset_dir(root)
            .unwrap_or_else(|| root.join(".rozt-state"))
            .join("lineage-annotations")
            .join(format!("{hash:016x}.json"))
    }

    pub(in crate::features) fn read_lineage_annotations(
        &self,
        root: &Path,
        name: &str,
    ) -> Result<LineageAnnotationSnapshot, String> {
        let key = (root.to_owned(), name.to_owned());
        let mut cache = self
            .tracking
            .lineage_annotations
            .lock()
            .map_err(|_| "lineage annotation cache lock was poisoned")?;
        if let Some(snapshot) = cache.get(&key) {
            return Ok(snapshot.clone());
        }
        let path = self.lineage_annotation_path(root, name);
        let snapshot = if path.is_file() {
            serde_json::from_slice(&fs::read(&path).map_err(|error| error.to_string())?)
                .map_err(|error| format!("read {}: {error}", path.display()))?
        } else {
            LineageAnnotationSnapshot::default()
        };
        cache.insert(key, snapshot.clone());
        Ok(snapshot)
    }

    pub(in crate::features) fn write_lineage_annotations(
        &self,
        root: &Path,
        name: &str,
        snapshot: &LineageAnnotationSnapshot,
    ) -> Result<(), String> {
        let path = self.lineage_annotation_path(root, name);
        let parent = path
            .parent()
            .ok_or("lineage annotation path has no parent")?;
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let temporary = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(snapshot).map_err(|error| error.to_string())?;
        fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
        fs::rename(&temporary, &path).map_err(|error| error.to_string())
    }

    /// Drop assignments whose stable subject disappeared after a revisioned identity edit.
    /// Track and lineage IDs survive when still present. Division properties survive only while
    /// the parent remains a division. Link properties are invalidated because current topology
    /// edits address endpoint pairs and cannot soundly remap published link-row IDs.
    fn reconcile_lineage_annotation_subjects(
        &self,
        root: &Path,
        name: &str,
        tracking: &crate::features::tracking::TrackingSet,
    ) -> Result<(), String> {
        let mut next = self.read_lineage_annotations(root, name)?;
        let original = next.clone();
        next.tracks
            .retain(|track_id, _| tracking.tracks.contains_key(track_id));
        let lineages = tracking
            .lineage_of_track
            .values()
            .copied()
            .collect::<BTreeSet<_>>();
        next.lineages
            .retain(|lineage_id, _| lineages.contains(lineage_id));
        next.division_properties.retain(|parent_track_id, _| {
            tracking
                .tracks
                .get(parent_track_id)
                .is_some_and(|track| track.children.len() >= 2)
        });
        next.tracking_link_properties
            .retain(|link_id, _| tracking.link_ids.contains(link_id));
        next.divisions.retain(|parent_track_id, annotation| {
            let Some(parent) = tracking.tracks.get(parent_track_id) else {
                return false;
            };
            let daughters = parent
                .children
                .iter()
                .map(|edge| edge.track)
                .collect::<Vec<_>>();
            if daughters.len() < 2 {
                return false;
            }
            annotation
                .daughters
                .retain(|daughter, _| daughters.contains(daughter));
            annotation
                .suggestions
                .retain(|daughter, _| daughters.contains(daughter));
            annotation.outcome = Self::division_outcome(&daughters, &annotation.daughters);
            let suggested_calls = annotation
                .suggestions
                .iter()
                .map(|(daughter, suggestion)| (*daughter, suggestion.outcome))
                .collect::<BTreeMap<_, _>>();
            annotation.suggested_outcome = (!suggested_calls.is_empty())
                .then(|| Self::division_outcome(&daughters, &suggested_calls));
            !annotation.daughters.is_empty() || !annotation.suggestions.is_empty()
        });
        if next == original {
            return Ok(());
        }
        next.revision = next_durable_revision(next.revision).map_err(|error| error.to_string())?;
        self.write_lineage_annotations(root, name, &next)?;
        self.tracking
            .lineage_annotations
            .lock()
            .map_err(|_| "lineage annotation cache lock was poisoned")?
            .insert((root.to_owned(), name.to_owned()), next);
        Ok(())
    }

    pub fn lineage_annotations(
        &self,
        root: &Path,
        name: &str,
    ) -> Result<LineageAnnotationSnapshot, String> {
        // Validate the table name before looking up a sidecar. This also prevents creating
        // annotation state for an arbitrary route component.
        let _ = self.tracked(root, name)?;
        self.read_lineage_annotations(root, name)
    }

    pub(in crate::features) fn division_outcome(
        daughters: &[u64],
        calls: &BTreeMap<u64, DaughterOutcome>,
    ) -> DivisionOutcome {
        if daughters
            .iter()
            .any(|daughter| !calls.contains_key(daughter))
        {
            return DivisionOutcome::Unreviewed;
        }
        if daughters.iter().any(|daughter| {
            matches!(
                calls[daughter],
                DaughterOutcome::Uncertain | DaughterOutcome::NotAssessable
            )
        }) {
            return DivisionOutcome::Uncertain;
        }
        let present = daughters
            .iter()
            .filter(|daughter| calls[daughter] == DaughterOutcome::Present)
            .count();
        if present == daughters.len() {
            DivisionOutcome::Both
        } else if present == 0 {
            DivisionOutcome::Neither
        } else {
            DivisionOutcome::One
        }
    }

    pub fn mutate_lineage_annotations(
        &self,
        root: &Path,
        name: &str,
        mutation: LineageAnnotationMutation,
    ) -> Result<LineageAnnotationSnapshot, crate::features::FeatureMutationError> {
        let (_, _, tracking) = self.tracked(root, name)?;
        let key = (root.to_owned(), name.to_owned());
        let mut cache = self
            .tracking
            .lineage_annotations
            .lock()
            .map_err(|_| "lineage annotation cache lock was poisoned")?;
        if !cache.contains_key(&key) {
            let path = self.lineage_annotation_path(root, name);
            let snapshot = if path.is_file() {
                serde_json::from_slice(&fs::read(&path).map_err(|error| error.to_string())?)
                    .map_err(|error| format!("read {}: {error}", path.display()))?
            } else {
                LineageAnnotationSnapshot::default()
            };
            cache.insert(key.clone(), snapshot);
        }
        let current = cache
            .get(&key)
            .expect("inserted annotation snapshot")
            .clone();
        let current = VersionedDocument::new(current.revision, current);
        let witness = current
            .verify_expected(&mutation.expected_revision)
            .map_err(|conflict| {
                crate::features::FeatureMutationError::conflict(conflict.to_string())
            })?;
        let mut next = current.document;
        let subjects = TrackingPropertySubjects {
            tracking: &tracking,
        };
        let legacy_key = |key: String| LegacyLineagePropertyKey::read(key).map_err(str::to_owned);
        match mutation.change {
            LineageAnnotationOperation::SetProperty { target, key, value } => {
                let subject = target.property_subject();
                subjects.validate_subject(&subject)?;
                let key = legacy_key(key)?.stored().to_owned();
                // The legacy tagged value remains the stored/wire representation. Round-tripping
                // through the canonical value rejects non-finite numbers at the domain boundary.
                let value = PropertyValue::try_from(&value)
                    .map_err(str::to_owned)
                    .and_then(|value| {
                        LineagePropertyValue::try_from(value).map_err(str::to_owned)
                    })?;
                match subject {
                    PropertySubject::Track { track_id } => {
                        next.tracks.entry(track_id).or_default().insert(key, value);
                    }
                    PropertySubject::Lineage { lineage_id } => {
                        next.lineages
                            .entry(lineage_id)
                            .or_default()
                            .insert(key, value);
                    }
                    PropertySubject::Division { parent_track_id } => {
                        next.division_properties
                            .entry(parent_track_id)
                            .or_default()
                            .insert(key, value);
                    }
                    PropertySubject::TrackingLink { link_id } => {
                        next.tracking_link_properties
                            .entry(link_id)
                            .or_default()
                            .insert(key, value);
                    }
                    _ => unreachable!("tracking subject validation limits subject kinds"),
                }
            }
            LineageAnnotationOperation::RemoveProperty { target, key } => {
                let subject = target.property_subject();
                subjects.validate_subject(&subject)?;
                let key = legacy_key(key)?.stored().to_owned();
                let properties = match subject {
                    PropertySubject::Track { track_id } => next.tracks.get_mut(&track_id),
                    PropertySubject::Lineage { lineage_id } => next.lineages.get_mut(&lineage_id),
                    PropertySubject::Division { parent_track_id } => {
                        next.division_properties.get_mut(&parent_track_id)
                    }
                    PropertySubject::TrackingLink { link_id } => {
                        next.tracking_link_properties.get_mut(&link_id)
                    }
                    _ => unreachable!("tracking subject validation limits subject kinds"),
                };
                if let Some(properties) = properties {
                    properties.remove(&key);
                }
                next.tracks.retain(|_, properties| !properties.is_empty());
                next.lineages.retain(|_, properties| !properties.is_empty());
                next.division_properties
                    .retain(|_, properties| !properties.is_empty());
                next.tracking_link_properties
                    .retain(|_, properties| !properties.is_empty());
            }
            LineageAnnotationOperation::SetDaughterOutcome {
                parent_track_id,
                daughter_track_id,
                outcome,
            } => {
                let parent = tracking
                    .tracks
                    .get(&parent_track_id)
                    .ok_or("unknown parent track")?;
                let daughters: Vec<u64> = parent.children.iter().map(|edge| edge.track).collect();
                if daughters.len() < 2 {
                    return Err("selected track is not a division event".into());
                }
                if !daughters.contains(&daughter_track_id) {
                    return Err("selected daughter does not belong to this division".into());
                }
                let division =
                    next.divisions
                        .entry(parent_track_id)
                        .or_insert_with(|| DivisionAnnotation {
                            parent_track_id,
                            daughters: BTreeMap::new(),
                            suggestions: BTreeMap::new(),
                            outcome: DivisionOutcome::Unreviewed,
                            suggested_outcome: None,
                        });
                division.daughters.insert(daughter_track_id, outcome);
                division
                    .daughters
                    .retain(|daughter, _| daughters.contains(daughter));
                division.outcome = Self::division_outcome(&daughters, &division.daughters);
            }
            LineageAnnotationOperation::ClearDaughterOutcome {
                parent_track_id,
                daughter_track_id,
            } => {
                let parent = tracking
                    .tracks
                    .get(&parent_track_id)
                    .ok_or("unknown parent track")?;
                let daughters: Vec<u64> = parent.children.iter().map(|edge| edge.track).collect();
                if !daughters.contains(&daughter_track_id) {
                    return Err("selected daughter does not belong to this division".into());
                }
                if let Some(division) = next.divisions.get_mut(&parent_track_id) {
                    division.daughters.remove(&daughter_track_id);
                    division.outcome = Self::division_outcome(&daughters, &division.daughters);
                    if division.daughters.is_empty() {
                        next.divisions.remove(&parent_track_id);
                    }
                }
            }
            LineageAnnotationOperation::SetDaughterSuggestion {
                parent_track_id,
                daughter_track_id,
                suggestion,
            } => {
                let parent = tracking
                    .tracks
                    .get(&parent_track_id)
                    .ok_or("unknown parent track")?;
                let daughters: Vec<u64> = parent.children.iter().map(|edge| edge.track).collect();
                if daughters.len() < 2 || !daughters.contains(&daughter_track_id) {
                    return Err("suggested daughter does not belong to this division".into());
                }
                if suggestion.model.trim().is_empty() || suggestion.model.len() > 256 {
                    return Err("suggestion model must contain 1–256 bytes".into());
                }
                if suggestion
                    .confidence
                    .is_some_and(|confidence| !(0.0..=1.0).contains(&confidence))
                {
                    return Err("suggestion confidence must be between zero and one".into());
                }
                let division =
                    next.divisions
                        .entry(parent_track_id)
                        .or_insert_with(|| DivisionAnnotation {
                            parent_track_id,
                            daughters: BTreeMap::new(),
                            suggestions: BTreeMap::new(),
                            outcome: DivisionOutcome::Unreviewed,
                            suggested_outcome: None,
                        });
                division.suggestions.insert(daughter_track_id, suggestion);
                let suggested_calls = division
                    .suggestions
                    .iter()
                    .map(|(daughter, suggestion)| (*daughter, suggestion.outcome))
                    .collect();
                division.suggested_outcome =
                    Some(Self::division_outcome(&daughters, &suggested_calls));
            }
            LineageAnnotationOperation::ClearDaughterSuggestion {
                parent_track_id,
                daughter_track_id,
            } => {
                let parent = tracking
                    .tracks
                    .get(&parent_track_id)
                    .ok_or("unknown parent track")?;
                let daughters: Vec<u64> = parent.children.iter().map(|edge| edge.track).collect();
                if let Some(division) = next.divisions.get_mut(&parent_track_id) {
                    division.suggestions.remove(&daughter_track_id);
                    let suggested_calls: BTreeMap<_, _> = division
                        .suggestions
                        .iter()
                        .map(|(daughter, suggestion)| (*daughter, suggestion.outcome))
                        .collect();
                    division.suggested_outcome = (!division.suggestions.is_empty())
                        .then(|| Self::division_outcome(&daughters, &suggested_calls));
                    if division.suggestions.is_empty() && division.daughters.is_empty() {
                        next.divisions.remove(&parent_track_id);
                    }
                }
            }
            LineageAnnotationOperation::ClearDivision { parent_track_id } => {
                if !tracking.tracks.contains_key(&parent_track_id) {
                    return Err("unknown parent track".into());
                }
                next.divisions.remove(&parent_track_id);
            }
        }
        next.revision = next_durable_revision(next.revision).map_err(|error| error.to_string())?;
        let committed = witness.commit(VersionedDocument::new(next.revision, next));
        debug_assert!(committed.changed());
        let next = committed.into_document().document;
        self.write_lineage_annotations(root, name, &next)?;
        cache.insert(key, next.clone());
        Ok(next)
    }

    pub fn tracking_overview(
        &self,
        root: &Path,
        name: &str,
        min_branch_events: usize,
        bubbles_only: bool,
        bubble_frames: u32,
        limit: usize,
    ) -> Result<Vec<newvolim_protocol::LineageComponent>, String> {
        let (_, _, set) = self.tracked(root, name)?;
        let annotations = self.read_lineage_annotations(root, name)?;
        let mut overview = set.overview(min_branch_events, bubbles_only, bubble_frames, limit);
        for component in &mut overview {
            let lineage_id = set.lineage_of(component.root).unwrap_or(component.root);
            component.properties = annotations
                .lineages
                .get(&lineage_id)
                .cloned()
                .unwrap_or_default();
            for (parent, annotation) in &annotations.divisions {
                if set.lineage_of(*parent) != Some(lineage_id) {
                    continue;
                }
                if annotation.outcome != DivisionOutcome::Unreviewed {
                    component.annotated_divisions += 1;
                }
                match annotation.outcome {
                    DivisionOutcome::Both => component.both += 1,
                    DivisionOutcome::One => component.one += 1,
                    DivisionOutcome::Neither => component.neither += 1,
                    DivisionOutcome::Uncertain => component.uncertain += 1,
                    DivisionOutcome::Unreviewed => {}
                }
            }
        }
        Ok(overview)
    }

    /// The track and timepoint of a detection id (an object row or a label pixel value).
    pub fn tracking_resolve(
        &self,
        root: &Path,
        name: &str,
        id: u64,
    ) -> Result<newvolim_protocol::ResolvedTrackingObject, String> {
        let (data, index, set) = self.tracked(root, name)?;
        let row = *data.objects[index]
            .rows_by_id
            .get(&id)
            .ok_or("detection id is not in the table")?;
        Ok(newvolim_protocol::ResolvedTrackingObject {
            id,
            row: row as u64,
            track_id: set.track_of(row).ok_or("row has no track")?,
            t: set.time_of_row[row],
        })
    }

    /// Track trails around timepoint `t`: every track with a detection inside `bounds` at `t`,
    /// as a polyline through its detections from `t - back` to `t + forward`, plus connectors
    /// to parents and children whose ends fall inside that window. With `drift`, every point is
    /// moved into timepoint `t`'s stage position, so trails show cell motion and not stage
    /// motion. At most `max_tracks` tracks, chosen deterministically by id hash.
    #[allow(clippy::too_many_arguments)]
    pub fn tracking_trails(
        &self,
        root: &Path,
        name: &str,
        t: u32,
        back: u32,
        forward: u32,
        bounds: [f64; 6],
        drift: bool,
        max_tracks: usize,
        only: Option<&[u64]>,
        any_time: bool,
    ) -> Result<newvolim_protocol::TrailsResponse, String> {
        let (data, index, set) = self.tracked(root, name)?;
        let table = &data.objects[index];
        let lo = t.saturating_sub(back);
        let hi = t.saturating_add(forward);
        let mut tracks: BTreeSet<u64> = match only {
            Some(only) => only
                .iter()
                .copied()
                .filter(|id| set.tracks.contains_key(id))
                .collect(),
            // Every track with a detection in view anywhere in the window.
            None if any_time => self
                .reviews
                .matching_rows(root, table, bounds, false, None, None)?
                .into_iter()
                .filter(|&row| (lo..=hi).contains(&set.time_of_row[row]))
                .filter_map(|row| set.track_of(row))
                .collect(),
            None => self
                .reviews
                .matching_rows(root, table, bounds, false, None, Some(t))?
                .into_iter()
                .filter_map(|row| set.track_of(row))
                .collect(),
        };
        let total = tracks.len();
        if tracks.len() > max_tracks {
            let threshold = decimation_threshold(tracks.len(), max_tracks);
            tracks.retain(|id| threshold.is_none_or(|limit| splitmix64(*id) < limit));
            while tracks.len() > max_tracks {
                tracks.pop_last();
            }
        }
        let drift = drift.then_some(set.drift_voxels.as_ref()).flatten();
        let place = |row: usize| -> [f64; 4] {
            let [z, mut y, mut x] = table.positions[row];
            let tp = set.time_of_row[row];
            if let Some(offsets) = drift {
                let at = |time: u32| offsets.get(time as usize).copied().unwrap_or([0.0, 0.0]);
                let [dy0, dx0] = at(tp);
                let [dy1, dx1] = at(t);
                y += dy1 - dy0;
                x += dx1 - dx0;
            }
            [f64::from(tp), z, y, x]
        };
        let in_window = |row: usize| (lo..=hi).contains(&set.time_of_row[row]);
        let mut segments = Vec::new();
        // (kind, row): a division at the dividing track's last row, a merge at the merged
        // track's first row. Either side of the event being drawn is enough to show it.
        let mut events = BTreeSet::new();
        for track in &tracks {
            let node = &set.tracks[track];
            let rows: Vec<usize> = node
                .rows
                .iter()
                .copied()
                .filter(|&r| in_window(r))
                .collect();
            // The track's own path, broken where frames are missing: gap closures are drawn as
            // separate connectors, like gap links between tracks.
            let mut piece: Vec<[f64; 4]> = Vec::new();
            for (index, &row) in rows.iter().enumerate() {
                if index > 0 {
                    let previous = rows[index - 1];
                    if set.time_of_row[row] > set.time_of_row[previous] + 1 {
                        segments.push(newvolim_protocol::TrailSegment {
                            track: *track,
                            kind: None,
                            points: std::mem::take(&mut piece),
                        });
                        segments.push(newvolim_protocol::TrailSegment {
                            track: *track,
                            kind: Some(3),
                            points: vec![place(previous), place(row)],
                        });
                    }
                }
                piece.push(place(row));
            }
            if !piece.is_empty() {
                segments.push(newvolim_protocol::TrailSegment {
                    track: *track,
                    kind: None,
                    points: piece,
                });
            }
            let first = node.rows[0];
            let last = *node.rows.last().expect("non-empty");
            for edge in &node.parents {
                let parent_last = *set.tracks[&edge.track].rows.last().expect("non-empty");
                if in_window(first) && in_window(parent_last) {
                    segments.push(newvolim_protocol::TrailSegment {
                        track: *track,
                        kind: Some(edge.kind),
                        points: vec![place(parent_last), place(first)],
                    });
                }
                if edge.kind == 1 {
                    events.insert((1u8, parent_last, edge.track));
                }
            }
            if node.parents.iter().any(|edge| edge.kind == 2) {
                events.insert((2, first, *track));
            }
            if node.children.iter().any(|edge| edge.kind == 1) {
                events.insert((1, last, *track));
            }
            for edge in node.children.iter().filter(|edge| edge.kind == 2) {
                events.insert((2, set.tracks[&edge.track].rows[0], edge.track));
            }
        }
        let events = events
            .into_iter()
            .filter(|&(_, row, _)| in_window(row))
            .map(|(kind, row, track)| newvolim_protocol::TrailEvent {
                track,
                kind,
                at: place(row),
            })
            .collect();
        Ok(newvolim_protocol::TrailsResponse {
            t,
            total_tracks: total as u64,
            drift_applied: drift.is_some(),
            segments,
            events,
        })
    }

    /// A numeric column over time for each of `tracks`.
    pub fn tracking_series(
        &self,
        root: &Path,
        name: &str,
        tracks: &[u64],
        column: &str,
    ) -> Result<Vec<newvolim_protocol::TrackSeries>, String> {
        let (data, index, set) = self.tracked(root, name)?;
        let table = &data.objects[index];
        let values = ReviewFeatures::numeric_column(table, column)?;
        let elapsed = set
            .elapsed_column
            .as_deref()
            .and_then(|c| ReviewFeatures::numeric_column(table, c).ok());
        tracks
            .iter()
            .map(|track| {
                let node = set
                    .tracks
                    .get(track)
                    .ok_or_else(|| format!("unknown track {track}"))?;
                Ok(newvolim_protocol::TrackSeries {
                    track_id: *track,
                    points: node
                        .rows
                        .iter()
                        .map(|&row| newvolim_protocol::SeriesPoint {
                            t: set.time_of_row[row],
                            elapsed: elapsed.map(|e| e[row]).filter(|v| v.is_finite()),
                            value: values[row].is_finite().then_some(values[row]),
                            id: table.ids.as_ref().map(|ids| ids[row]),
                        })
                        .collect(),
                })
            })
            .collect()
    }

    /// The population band of a column over time: the tracks with a detection inside `bounds`
    /// at `t` (and passing `gate`), summarised per timepoint as quantiles, plus up to
    /// `max_lines` of their series for thin lines.
    #[allow(clippy::too_many_arguments)]
    pub fn tracking_band(
        &self,
        root: &Path,
        name: &str,
        column: &str,
        t: u32,
        bounds: [f64; 6],
        gate: Option<&GateDefinition>,
        max_lines: usize,
    ) -> Result<newvolim_protocol::BandResponse, String> {
        let (data, index, set) = self.tracked(root, name)?;
        let table = &data.objects[index];
        let values = ReviewFeatures::numeric_column(table, column)?;
        let tracks: BTreeSet<u64> = self
            .reviews
            .matching_rows(root, table, bounds, false, gate, Some(t))?
            .into_iter()
            .filter_map(|row| set.track_of(row))
            .collect();
        let mut by_time: BTreeMap<u32, Vec<f64>> = BTreeMap::new();
        for track in &tracks {
            for &row in &set.tracks[track].rows {
                if values[row].is_finite() {
                    by_time
                        .entry(set.time_of_row[row])
                        .or_default()
                        .push(values[row]);
                }
            }
        }
        let bins = by_time
            .into_iter()
            .map(|(t, mut v)| {
                v.sort_by(f64::total_cmp);
                let q = |p: f64| v[((p * (v.len() - 1) as f64).round() as usize).min(v.len() - 1)];
                newvolim_protocol::BandBin {
                    t,
                    count: v.len() as u64,
                    p10: q(0.1),
                    p50: q(0.5),
                    p90: q(0.9),
                }
            })
            .collect();
        let mut sample: Vec<u64> = tracks.iter().copied().collect();
        sample.sort_by_key(|id| (splitmix64(*id), *id));
        sample.truncate(max_lines);
        sample.sort_unstable();
        Ok(newvolim_protocol::BandResponse {
            tracks: tracks.len() as u64,
            bins,
            lines: self.tracking_series(root, name, &sample, column)?,
        })
    }

    pub fn inspect_object(
        &self,
        root: &Path,
        name: &str,
        row: usize,
    ) -> Result<serde_json::Value, String> {
        let data = self.catalog.dataset(root)?;
        let table = data
            .objects
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown object table")?;
        let p = *table
            .positions
            .get(row)
            .ok_or("object row is outside the table")?;
        let review = self.reviews.review(root, table)?;
        let id = table.ids.as_ref().and_then(|ids| ids.get(row)).copied();
        let (toggled, deleted) = logical_review_flags(table, &review, row);
        let mut columns = serde_json::Map::new();
        for (name, values) in &table.columns {
            let value = match values {
                ColumnValues::Number(v) => {
                    if v[row].is_finite() {
                        serde_json::json!(v[row])
                    } else {
                        serde_json::Value::Null
                    }
                }
                ColumnValues::Text(v) => serde_json::json!(v[row]),
            };
            columns.insert(name.clone(), value);
        }
        Ok(
            serde_json::json!({"row":row,"id":id,"x":p[2],"y":p[1],"z":p[0],"toggled":toggled,"deleted":deleted,"columns":columns}),
        )
    }

    pub fn inspect_object_id(
        &self,
        root: &Path,
        name: &str,
        id: u64,
    ) -> Result<serde_json::Value, String> {
        let data = self.catalog.dataset(root)?;
        let table = ReviewFeatures::table(&data, name)?;
        let row = table
            .rows_by_id
            .get(&id)
            .copied()
            .ok_or("object ID is not present in the table")?;
        self.inspect_object(root, name, row)
    }

    pub fn region_counts(
        &self,
        root: &Path,
        label_name: &str,
        object_name: &str,
    ) -> Result<Vec<RegionCount>, String> {
        let data = self.catalog.dataset(root)?;
        let label = data
            .labels
            .iter()
            .find(|v| v.name == label_name)
            .ok_or("unknown label layer")?;
        let table = data
            .objects
            .iter()
            .find(|v| v.name == object_name)
            .ok_or("unknown object table")?;
        let shape = label.levels[0];
        let mut counts = HashMap::<u64, usize>::new();
        let mut tiles = HashMap::<(u32, u32, u32), (Vec<u64>, u32)>::new();
        const EDGE: u32 = 256;
        for p in &table.positions {
            let x = p[2].round() as i64;
            let y = p[1].round() as i64;
            let z = p[0].round() as i64;
            if x < 0
                || y < 0
                || z < 0
                || x >= shape[0] as i64
                || y >= shape[1] as i64
                || z >= shape[2] as i64
            {
                continue;
            }
            let (x, y, z) = (x as u32, y as u32, z as u32);
            let key = (z, y / EDGE, x / EDGE);
            if let std::collections::hash_map::Entry::Vacant(entry) = tiles.entry(key) {
                let x0 = key.2 * EDGE;
                let y0 = key.1 * EDGE;
                let w = EDGE.min(shape[0] - x0);
                let h = EDGE.min(shape[1] - y0);
                let (ids, _, _) = self
                    .labels
                    .read_label_region(label, 0, x0, y0, w, h, z, 0)?;
                entry.insert((ids, w));
            }
            let (ids, w) = &tiles[&key];
            let id = ids[((y % EDGE) * *w + (x % EDGE)) as usize];
            *counts.entry(id).or_default() += 1;
        }
        let mut result = counts
            .into_iter()
            .map(|(id, count)| {
                let atlas = label.properties.get(&id).or_else(|| data.atlas.get(&id));
                RegionCount {
                    id,
                    name: atlas.and_then(|v| v.name.clone()),
                    acronym: atlas.and_then(|v| v.acronym.clone()),
                    count: count as u64,
                }
            })
            .collect::<Vec<_>>();
        result.sort_by(|a, b| b.count.cmp(&a.count).then(a.id.cmp(&b.id)));
        Ok(result)
    }
}
