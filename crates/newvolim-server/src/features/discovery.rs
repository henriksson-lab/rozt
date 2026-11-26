use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use newvolim_io::{read_array_info, read_array_region, read_dataset_metadata};
use newvolim_protocol::OrthogonalPlane;
use ngff_label_map::{
    DomainId, IdScope, IdentityDomain, IdentityGraph, IdentityGraphMetadata, RelationDescriptor,
    RelationKind, ScopedRelation, UnmappedBehavior,
};
use serde::Deserialize;

use super::{
    label_metadata::discover_region_graph,
    measured_features,
    model::{AtlasEntry, DatasetFeatures, LabelLayer, ObjectGrid, ObjectTable},
    object_io::{
        read_atlas, read_csv_table_with_identity, read_measurement_csv, read_measurement_parquet,
        read_native_object_table, read_parquet_table_with_identity,
    },
    table_metadata::{length_unit_meters, measurement_binding},
};

/// Cheap presence check mirroring [`discover`]: `(has labels, has object tables)`. It lists the
/// `labels` and `tables` groups and reads at most each table's small metadata document to skip
/// measurement-only tables; it never parses table rows or opens label arrays.
pub(super) fn source_presence(root: &Path) -> (bool, bool) {
    let visible = |entry: &fs::DirEntry| !entry.file_name().to_string_lossy().starts_with('.');
    let labels = fs::read_dir(root.join("labels")).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| visible(&entry) && entry.path().is_dir())
    });
    let objects = fs::read_dir(root.join("tables")).is_ok_and(|entries| {
        entries.flatten().filter(visible).any(|entry| {
            let path = entry.path();
            if matches!(measurement_binding(&path), Ok(Some(_))) {
                return false;
            }
            if path.is_dir() {
                path.join("zarr.json").is_file()
                    || path.join("table.csv").is_file()
                    || path.join("table.parquet").is_file()
            } else {
                path.extension().and_then(|v| v.to_str()) == Some("csv")
            }
        })
    });
    (labels, objects)
}

pub(super) fn discover(root: &Path) -> Result<DatasetFeatures, String> {
    let mut out = DatasetFeatures::default();
    let label_dir = root.join("labels");
    if label_dir.is_dir() {
        for entry in fs::read_dir(&label_dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if entry.path().is_dir() {
                if let Ok(label) = open_label(
                    &entry.path(),
                    entry.file_name().to_string_lossy().into_owned(),
                ) {
                    out.labels.push(label)
                }
            }
        }
    }
    let table_dir = root.join("tables");
    if table_dir.is_dir() {
        for entry in fs::read_dir(&table_dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let csv = if path.is_dir() {
                path.join("table.csv")
            } else {
                path.clone()
            };
            let parquet = path.join("table.parquet");
            if measurement_binding(&path)?.is_some() {
                let table = if parquet.is_file() {
                    read_measurement_parquet(&parquet, name, &path)?
                } else {
                    read_measurement_csv(&csv, name, &path)?
                };
                out.tables.push(table);
                continue;
            }
            let identity_hint = table_identity_hint(&path);
            if path.join("zarr.json").is_file() {
                if let Ok(table) = read_native_object_table(&path, name.clone()) {
                    if let Some(table) = positions_to_voxels(root, table) {
                        out.objects.push(table);
                    }
                    continue;
                }
            }
            if csv.extension().and_then(|v| v.to_str()) == Some("csv") && csv.is_file() {
                match read_csv_table_with_identity(&csv, name.clone(), identity_hint.as_deref()) {
                    Ok(table) => out.objects.extend(positions_to_voxels(root, table)),
                    Err(_) => {
                        if let Ok(table) = read_measurement_csv(&csv, name, &path) {
                            out.tables.push(table)
                        }
                    }
                }
            } else if parquet.is_file() {
                match read_parquet_table_with_identity(
                    &parquet,
                    name.clone(),
                    identity_hint.as_deref(),
                ) {
                    Ok(table) => out.objects.extend(positions_to_voxels(root, table)),
                    Err(_) => {
                        if let Ok(table) = read_measurement_parquet(&parquet, name, &path) {
                            out.tables.push(table)
                        }
                    }
                }
            } else {
                continue;
            }
        }
    }
    for candidate in [
        root.join("atlas.jsonl"),
        root.join("ontology.jsonl"),
        root.join("ABA_annotation_last.jsonl"),
    ] {
        if candidate.is_file() {
            read_atlas(&candidate, &mut out.atlas)?;
            break;
        }
    }
    measured_features::attach(root, &mut out)?;
    attach_tracking(root, &mut out);
    attach_identity_graphs(&mut out);
    out.labels.sort_by(|a, b| a.name.cmp(&b.name));
    out.objects.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Read an explicitly published identity graph. Existing datasets generally have none and are
/// adapted in memory by [`attach_identity_graphs`].
fn read_declared_identity_graph(root: &Path) -> Result<Option<IdentityGraph>, String> {
    let metadata = [root.join("zarr.json"), root.join(".zattrs")]
        .into_iter()
        .filter_map(|path| fs::read(path).ok())
        .filter_map(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .find_map(|json| {
            json.get("attributes")
                .unwrap_or(&json)
                .get("identity_graph")
                .cloned()
        });
    let Some(metadata) = metadata else {
        return Ok(None);
    };
    let metadata: IdentityGraphMetadata = serde_json::from_value(metadata)
        .map_err(|error| format!("invalid identity_graph in {}: {error}", root.display()))?;
    IdentityGraph::new(metadata)
        .map(Some)
        .map_err(|error| format!("invalid identity_graph in {}: {error}", root.display()))
}

fn read_scoped_relations(
    root: &Path,
    graph: Option<&IdentityGraph>,
) -> Result<BTreeMap<String, ScopedRelation>, String> {
    let mut loaded = BTreeMap::new();
    let Some(graph) = graph else {
        return Ok(loaded);
    };
    for relation in &graph.metadata().relations {
        let storage = relation
            .parameters
            .get("storage")
            .and_then(serde_json::Value::as_str);
        let source_scope = graph.metadata().domains[&relation.from].scope;
        if relation.kind == RelationKind::Partition
            && relation.editable
            && source_scope == IdScope::Timepoint
            && !matches!(storage, Some("compound_key") | Some("per_timepoint"))
        {
            return Err(format!(
                "identity relation {:?} is editable over timepoint-scoped IDs but has no time-aware storage",
                relation.name
            ));
        }
        let Some(storage @ ("compound_key" | "per_timepoint")) = storage else {
            continue;
        };
        let relative = relation
            .parameters
            .get("path")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| format!("identity relation {:?} has no path", relation.name))?;
        let path = root.join(relative);
        let bytes = fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        let relation_store: ScopedRelation = if storage == "compound_key" {
            serde_json::from_slice(&bytes)
                .map_err(|error| format!("{}: {error}", path.display()))?
        } else {
            #[derive(Deserialize)]
            struct PerTimepoint {
                #[serde(default)]
                revision: u64,
                maps: BTreeMap<u32, BTreeMap<u64, u64>>,
            }
            let maps: PerTimepoint = serde_json::from_slice(&bytes)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            ScopedRelation::from_timepoint_maps(
                maps.revision,
                maps.maps,
                graph.metadata().domains[&relation.to].scope,
            )
            .map_err(|error| error.to_string())?
        };
        if relation_store.source_scope != source_scope
            || relation_store.target_scope != graph.metadata().domains[&relation.to].scope
        {
            return Err(format!(
                "identity relation {:?} storage scopes disagree with its domains",
                relation.name
            ));
        }
        loaded.insert(relation.name.clone(), relation_store);
    }
    Ok(loaded)
}

fn identity_domain_base(name: &str) -> String {
    let slug = name
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
                char::from(byte)
            } else {
                '_'
            }
        })
        .collect::<String>();
    format!("label.{}", if slug.is_empty() { "unnamed" } else { &slug })
}

fn declared_domain(base: &str, role: &str) -> DomainId {
    DomainId::new(format!("{base}.{role}")).expect("sanitised identity domain")
}

/// Turn the current segment-map and tracking contracts into one typed graph without rewriting the
/// dataset. Explicit identity-graph metadata always wins.
pub(super) fn attach_identity_graphs(out: &mut DatasetFeatures) {
    for label in &mut out.labels {
        if label.identity_graph.is_some() {
            continue;
        }
        let tracking = out.tracking.iter().find(|set| {
            set.label.as_deref() == Some(label.name.as_str())
                || set.track_label.as_deref() == Some(label.name.as_str())
        });
        let is_track_raster =
            tracking.is_some_and(|set| set.track_label.as_deref() == Some(label.name.as_str()));
        let base = identity_domain_base(&label.name);
        let fragment = declared_domain(&base, "fragments");
        let detection = declared_domain(&base, "detections");
        let track = declared_domain(&base, "tracks");
        let lineage = declared_domain(&base, "lineages");
        // A legacy timed raster with no stronger declaration may reuse IDs per frame. Blockflow
        // tracking output and a global segment map both establish dataset-wide IDs.
        let stored_scope =
            if label.timepoints > 1 && label.segment_map.is_none() && tracking.is_none() {
                IdScope::Timepoint
            } else {
                IdScope::Dataset
            };
        let stored = if is_track_raster {
            track.clone()
        } else if label.segment_map.is_some() {
            fragment.clone()
        } else {
            detection.clone()
        };
        let display = if is_track_raster {
            track.clone()
        } else {
            detection.clone()
        };
        let mut domains = BTreeMap::new();
        let mut insert = |id: DomainId, role: &str, scope| {
            domains.insert(
                id,
                IdentityDomain {
                    role: role.into(),
                    scope,
                },
            );
        };
        insert(
            stored.clone(),
            if is_track_raster {
                "track"
            } else if label.segment_map.is_some() {
                "fragment"
            } else {
                "detection"
            },
            stored_scope,
        );
        if stored != detection && !is_track_raster {
            insert(detection.clone(), "detection", IdScope::Dataset);
        }
        if tracking.is_some() {
            if stored != track {
                insert(track.clone(), "track", IdScope::Dataset);
            }
            insert(lineage.clone(), "lineage", IdScope::Dataset);
        }
        let mut relations = Vec::new();
        if label.segment_map.is_some() {
            relations.push(RelationDescriptor {
                name: "segmentation".into(),
                kind: RelationKind::Partition,
                from: fragment,
                to: detection.clone(),
                editable: true,
                unmapped: UnmappedBehavior::Identity,
                parameters: serde_json::from_value(serde_json::json!({"path":"segment-map"}))
                    .expect("object parameters"),
            });
        }
        if let Some(set) = tracking {
            if !is_track_raster {
                relations.push(RelationDescriptor {
                    name: "tracking".into(),
                    kind: RelationKind::Column,
                    from: detection,
                    to: track.clone(),
                    editable: false,
                    unmapped: UnmappedBehavior::Missing,
                    parameters: serde_json::from_value(serde_json::json!({
                        "table": set.detections,
                        "sourceColumn": "detection_id",
                        "targetColumn": set.track_column,
                    }))
                    .expect("object parameters"),
                });
            }
            relations.push(RelationDescriptor {
                name: "lineage".into(),
                kind: RelationKind::GraphComponent,
                from: track,
                to: lineage,
                editable: false,
                unmapped: UnmappedBehavior::Missing,
                parameters: serde_json::Map::new(),
            });
        }
        match IdentityGraph::new(IdentityGraphMetadata {
            version: IdentityGraph::VERSION,
            stored_domain: stored,
            default_display_domain: display,
            domains,
            relations,
        }) {
            Ok(graph) => label.identity_graph = Some(graph),
            Err(error) => eprintln!(
                "label {}: cannot synthesize identity graph: {error}",
                label.name
            ),
        }
    }
}

/// The last path component of a relative reference such as `../cells-tracks`.
fn reference_name(reference: &str) -> Option<String> {
    Path::new(reference)
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
}

/// Recognise tracking results among the discovered object tables and attach a lineage index to
/// each detections table. A table's role comes from its `tracking` extension; a table without
/// one is a detections table only if `tracking/<name>/tracking-summary.json` exists beside the
/// tables and `<name>-tracks` and `<name>-links` do too (outputs written before the extension
/// existed). Tracks and links tables are then removed from the overlay list: they are lineage,
/// not objects to draw. A malformed result is reported and left as plain tables.
fn attach_tracking(root: &Path, out: &mut DatasetFeatures) {
    use crate::features::tracking::TrackingExtension;
    let mut plans: Vec<(String, TrackingExtension, Option<PathBuf>)> = Vec::new();
    for table in &out.objects {
        match &table.extension {
            Some(extension) if extension.role == "detections" => {
                let summary = extension
                    .summary
                    .as_deref()
                    .map(|reference| root.join("tables").join(&table.name).join(reference));
                plans.push((table.name.clone(), extension.clone(), summary));
            }
            Some(_) => {}
            None => {
                let summary = root
                    .join("tracking")
                    .join(&table.name)
                    .join("tracking-summary.json");
                let tracks = format!("{}-tracks", table.name);
                let links = format!("{}-links", table.name);
                let present = |name: &str| out.objects.iter().any(|t| t.name == name);
                if summary.is_file() && present(&tracks) && present(&links) {
                    let label = out.labels.iter().any(|l| l.name == table.name);
                    let track_label = format!("{}-tracks", table.name);
                    let track_label = out.labels.iter().any(|l| l.name == track_label);
                    plans.push((
                        table.name.clone(),
                        TrackingExtension {
                            version: 1,
                            role: "detections".into(),
                            track_column: Some("track_id".into()),
                            time_column: Some("t_index".into()),
                            elapsed_column: Some("elapsed_seconds".into()),
                            tracks: Some(format!("../{tracks}")),
                            links: Some(format!("../{links}")),
                            label: label.then(|| format!("../../labels/{}", table.name)),
                            track_label: track_label
                                .then(|| format!("../../labels/{}-tracks", table.name)),
                            ..TrackingExtension::default()
                        },
                        Some(summary),
                    ));
                }
            }
        }
    }
    let mut hidden: BTreeSet<String> = BTreeSet::new();
    let mut sets = Vec::new();
    for (name, extension, summary_path) in plans {
        match build_tracking(root, out, &name, &extension, summary_path.as_deref()) {
            Ok((set, tracks, links)) => {
                hidden.extend(tracks);
                hidden.extend(links);
                let set = Arc::new(set);
                if let Some(table) = out.objects.iter_mut().find(|t| t.name == name) {
                    table.tracking = Some(set.clone());
                }
                sets.push(set);
            }
            Err(message) => eprintln!("tracking result {name} in {}: {message}", root.display()),
        }
    }
    // Tables that declare themselves tracks or links are lineage even when their detections
    // table failed to load.
    for table in &out.objects {
        if table
            .extension
            .as_ref()
            .is_some_and(|extension| extension.role == "tracks" || extension.role == "links")
        {
            hidden.insert(table.name.clone());
        }
    }
    out.objects.retain(|table| !hidden.contains(&table.name));
    out.tracking = sets;
}

#[allow(clippy::type_complexity)]
fn build_tracking(
    root: &Path,
    out: &DatasetFeatures,
    name: &str,
    extension: &crate::features::tracking::TrackingExtension,
    summary_path: Option<&Path>,
) -> Result<
    (
        crate::features::tracking::TrackingSet,
        Option<String>,
        Option<String>,
    ),
    String,
> {
    use crate::features::tracking::{TrackingInput, TrackingSet};
    let table = out
        .objects
        .iter()
        .find(|t| t.name == name)
        .ok_or("detections table vanished")?;
    let ids = table
        .ids
        .as_ref()
        .ok_or("detections table has no identity column")?;
    let track_column = extension
        .track_column
        .clone()
        .unwrap_or_else(|| "track_id".into());
    let track_ids = table
        .columns
        .iter()
        .find(|(column, _)| *column == track_column)
        .and_then(|(_, values)| values.as_numbers())
        .ok_or_else(|| format!("detections table has no numeric `{track_column}` column"))?;
    let times = table.times.clone().unwrap_or_else(|| vec![0; ids.len()]);
    let numbers = |table: &ObjectTable, column: &str| -> Option<Vec<f64>> {
        if table.identity_column.as_deref() == Some(column) {
            return table
                .ids
                .as_ref()
                .map(|ids| ids.iter().map(|id| *id as f64).collect());
        }
        table
            .columns
            .iter()
            .find(|(name, _)| name == column)
            .and_then(|(_, values)| values.as_numbers())
            .map(<[f64]>::to_vec)
    };
    let tracks_name = extension.tracks.as_deref().and_then(reference_name);
    let links_name = extension.links.as_deref().and_then(reference_name);
    let mut links = Vec::new();
    if let Some(links_table) = links_name
        .as_ref()
        .and_then(|n| out.objects.iter().find(|t| &t.name == n))
    {
        let from = numbers(links_table, "from_id").ok_or("links table has no from_id")?;
        let to = numbers(links_table, "to_id").ok_or("links table has no to_id")?;
        let kind = numbers(links_table, "kind").unwrap_or_else(|| vec![0.0; from.len()]);
        let link_ids = links_table
            .ids
            .clone()
            .map(|ids| ids.into_iter().map(Some).collect())
            .unwrap_or_else(|| vec![None; from.len()]);
        for (((link_id, from), to), kind) in link_ids.into_iter().zip(from).zip(to).zip(kind) {
            if from.is_finite() && to.is_finite() {
                links.push((link_id, from as u64, to as u64, kind as u8));
            }
        }
    }
    let mut reasons = HashMap::new();
    let mut declared_lineages = BTreeMap::new();
    let mut names = BTreeMap::new();
    if let Some(tracks_table) = tracks_name
        .as_ref()
        .and_then(|n| out.objects.iter().find(|t| &t.name == n))
    {
        if let Some(declared) = tracks_table.extension.as_ref().map(|e| &e.names) {
            names.extend(
                declared
                    .iter()
                    .filter_map(|(track, name)| Some((track.parse::<u64>().ok()?, name.clone()))),
            );
        }
        if let (Some(id), Some(start), Some(end)) = (
            numbers(tracks_table, "track_id"),
            numbers(tracks_table, "start_reason"),
            numbers(tracks_table, "end_reason"),
        ) {
            for ((id, start), end) in id.into_iter().zip(start).zip(end) {
                reasons.insert(id as u64, (start as u8, end as u8));
            }
        }
        if let (Some(ids), Some(lineages)) = (
            numbers(tracks_table, "track_id"),
            numbers(tracks_table, "lineage_id"),
        ) {
            for (track, lineage) in ids.into_iter().zip(lineages) {
                if track.is_finite() && lineage.is_finite() && track > 0.0 && lineage > 0.0 {
                    declared_lineages.insert(track as u64, lineage as u64);
                }
            }
        }
    }
    let summary: Option<serde_json::Value> = summary_path
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let linker = summary
        .as_ref()
        .and_then(|s| s.pointer("/tracking/linker"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let drift_voxels = summary
        .as_ref()
        .and_then(|s| s.pointer("/tracking/drift_offsets_physical"))
        .and_then(serde_json::Value::as_array)
        .and_then(|offsets| {
            // Physical offsets to level-0 voxels; without image metadata the scale is 1.
            let scale = level0_physical_transform(root).map_or([1.0; 3], |(scale, _, _)| scale);
            offsets
                .iter()
                .map(|o| {
                    let dy = o.get(0)?.as_f64()?;
                    let dx = o.get(1)?.as_f64()?;
                    Some([dy / scale[1], dx / scale[0]])
                })
                .collect::<Option<Vec<_>>>()
        });
    let label = extension
        .label
        .as_deref()
        .and_then(reference_name)
        .filter(|n| out.labels.iter().any(|l| &l.name == n));
    let track_label = extension
        .track_label
        .as_deref()
        .and_then(reference_name)
        .filter(|n| out.labels.iter().any(|l| &l.name == n));
    let mut set = TrackingSet::build(TrackingInput {
        detections: name.to_owned(),
        track_column,
        time_column: table.time_column.clone(),
        elapsed_column: extension.elapsed_column.clone(),
        label,
        track_label,
        linker,
        drift_voxels,
        ids,
        track_ids,
        times: &times,
        links,
        reasons,
    })?;
    if !declared_lineages.is_empty() {
        if set
            .tracks
            .keys()
            .any(|track| !declared_lineages.contains_key(track))
        {
            return Err("tracks table lineage_id does not cover every track".into());
        }
        for (&track, &lineage) in &declared_lineages {
            set.generation = (set.generation ^ track).wrapping_mul(0x100_0000_01b3);
            set.generation = (set.generation ^ lineage).wrapping_mul(0x100_0000_01b3);
        }
        set.lineage_of_track = declared_lineages;
    }
    set.names = names;
    Ok((set, tracks_name, links_name))
}

/// Level-zero voxel = (physical − translation) / scale, per XYZ axis, from the dataset's NGFF
/// scale/translation transforms (dataset-level, then multiscale-level), with physical values
/// expressed in each axis's declared unit (micrometres when undeclared).
/// The `overlay` attribute of a Zarr group, if it declares one.
fn overlay_attribute(root: &Path) -> Option<serde_json::Value> {
    for (file, nested) in [("zarr.json", true), (".zattrs", false)] {
        let Ok(bytes) = fs::read(root.join(file)) else {
            continue;
        };
        let Ok(metadata) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let attributes = if nested {
            metadata
                .get("attributes")
                .cloned()
                .unwrap_or(serde_json::Value::Null)
        } else {
            metadata
        };
        if let Some(overlay) = attributes.get("overlay") {
            return Some(overlay.clone());
        }
    }
    None
}

/// Whether `root` is an overlay dataset: a group with an `overlay` attribute of version 1.
pub(crate) fn declares_overlay(root: &Path) -> bool {
    overlay_attribute(root)
        .and_then(|overlay| overlay.get("version").and_then(serde_json::Value::as_u64))
        == Some(1)
}

/// The image an overlay dataset at `root` overlays: its `source`, relative to `root` unless
/// absolute, canonicalised. `None` for a group that is not an overlay or whose source does not
/// exist. Authorising the path is the caller's job.
pub(crate) fn overlay_source(root: &Path) -> Option<PathBuf> {
    if !declares_overlay(root) {
        return None;
    }
    let source = overlay_attribute(root)?
        .get("source")?
        .as_str()
        .map(PathBuf::from)?;
    let source = if source.is_absolute() {
        source
    } else {
        root.join(source)
    };
    source.canonicalize().ok()
}

/// Where a dataset's pixels and their metadata live: an overlay's source, else `root`.
pub(super) fn image_root(root: &Path) -> PathBuf {
    overlay_source(root).unwrap_or_else(|| root.to_owned())
}

fn level0_physical_transform(root: &Path) -> Result<([f64; 3], [f64; 3], [f64; 3]), String> {
    let metadata = read_dataset_metadata(&image_root(root)).map_err(|e| e.to_string())?;
    let multiscale = metadata
        .multiscales
        .first()
        .ok_or("dataset has no multiscales")?;
    let rank = multiscale.axes.len();
    let transform = newvolim_io::level_transform(multiscale, 0).map_err(|e| e.to_string())?;
    let matrix = transform.matrix();
    let mut out_scale = [1.0; 3];
    let mut out_translation = [0.0; 3];
    let mut unit_meters = [1e-6; 3];
    for (axis, name) in ["x", "y", "z"].into_iter().enumerate() {
        if let Some(index) = multiscale
            .axes
            .iter()
            .position(|item| item.name.eq_ignore_ascii_case(name))
        {
            if (0..rank).any(|other| other != index && matrix[index][other].abs() > 1e-12) {
                return Err(
                    "rotated/sheared transforms cannot convert axis-aligned physical tables".into(),
                );
            }
            out_scale[axis] = matrix[index][index];
            out_translation[axis] = matrix[index][rank];
            unit_meters[axis] = multiscale.axes[index]
                .unit
                .as_deref()
                .and_then(length_unit_meters)
                .unwrap_or(1e-6);
        }
    }
    if out_scale
        .iter()
        .any(|value| !value.is_finite() || *value == 0.0)
    {
        return Err("dataset level zero has a degenerate scale".into());
    }
    Ok((out_scale, out_translation, unit_meters))
}

/// Convert a table that declared physical positions into level-zero voxels (positions only;
/// the coordinate columns a native table keeps stay as written). A table that cannot be
/// converted is dropped from discovery rather than drawn in the wrong place.
/// Each row's timepoint from the table's time column: the declared one, else a numeric `t` or
/// `t_index` column. A column with a negative or non-finite value is not a time column, and the
/// table stays timeless rather than guessing which frame such a row belongs to.
fn assign_times(table: &mut ObjectTable) {
    let candidates = match &table.time_column {
        Some(column) => vec![column.clone()],
        None => vec!["t".to_owned(), "t_index".to_owned()],
    };
    for name in candidates {
        let Some(values) = table
            .columns
            .iter()
            .find(|(column, _)| *column == name)
            .and_then(|(_, values)| values.as_numbers())
        else {
            continue;
        };
        if values
            .iter()
            .all(|v| v.is_finite() && *v >= 0.0 && *v <= u32::MAX as f64)
        {
            table.times = Some(values.iter().map(|v| v.round() as u32).collect());
            table.time_column = Some(name);
            return;
        }
    }
    table.times = None;
    table.time_column = None;
}

fn positions_to_voxels(root: &Path, mut table: ObjectTable) -> Option<ObjectTable> {
    assign_times(&mut table);
    let Some(unit) = table.position_unit.take() else {
        return Some(table);
    };
    let (Some(meters), Ok((scale, translation, axis_meters))) =
        (length_unit_meters(&unit), level0_physical_transform(root))
    else {
        return None;
    };
    // Column units to each axis's own unit, in which NGFF scale and translation are written.
    let factor = axis_meters.map(|axis| meters / axis);
    for position in &mut table.positions {
        // Positions are ZYX; the transform is XYZ.
        for (zyx, xyz) in [(0, 2), (1, 1), (2, 0)] {
            position[zyx] = (position[zyx] * factor[xyz] - translation[xyz]) / scale[xyz];
        }
    }
    table.grid = ObjectGrid::build(&table.positions);
    Some(table)
}

fn table_identity_hint(group: &Path) -> Option<String> {
    [group.join("zarr.json"), group.join(".zattrs")]
        .into_iter()
        .filter_map(|path| fs::read(path).ok())
        .filter_map(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .find_map(|json| {
            let attrs = json.get("attributes").unwrap_or(&json);
            attrs
                .pointer("/segmentation_result/identity")
                .or_else(|| attrs.pointer("/object_table/identity"))
                .and_then(|value| value.as_str())
                .and_then(|path| Path::new(path).file_name())
                .map(|name| name.to_string_lossy().into_owned())
        })
}

pub(super) fn open_label(root: &Path, name: String) -> Result<LabelLayer, String> {
    let metadata = read_dataset_metadata(root).map_err(|e| e.to_string())?;
    let scale = metadata
        .multiscales
        .first()
        .ok_or("label has no multiscales")?;
    let axes = scale
        .axes
        .iter()
        .map(|a| a.name.to_ascii_lowercase())
        .collect::<Vec<_>>();
    let mut paths = Vec::new();
    let mut levels = Vec::new();
    for d in &scale.datasets {
        let info = read_array_info(root, &d.path).map_err(|e| e.to_string())?;
        levels.push(shape_xyz(&info.shape, &axes)?);
        paths.push(d.path.clone())
    }
    if paths.is_empty() {
        return Err("label has no arrays".into());
    }
    let timepoints = match axes.iter().position(|axis| axis == "t") {
        None => 1,
        Some(axis) => {
            let mut extent = None;
            for path in &paths {
                let shape = read_array_info(root, path)
                    .map_err(|e| e.to_string())?
                    .shape;
                let length = *shape
                    .get(axis)
                    .ok_or("label time axis is outside its array")?;
                if extent.is_some_and(|previous| previous != length) {
                    return Err("label pyramid changes its t extent between levels".into());
                }
                extent = Some(length);
            }
            u32::try_from(extent.unwrap_or(1).max(1)).map_err(|_| "label t extent is too large")?
        }
    };
    let colors = read_label_colors(root);
    let properties = read_label_properties(root);
    let segment_map = match ngff_label_map::store::discover(root) {
        Ok(found) => found.map(|store| store.dir().to_owned()),
        Err(error) => {
            eprintln!(
                "label {}: ignoring its segment map: {error}",
                root.display()
            );
            None
        }
    };
    let identity_graph = read_declared_identity_graph(root)?;
    let scoped_relations = read_scoped_relations(root, identity_graph.as_ref())?;
    Ok(LabelLayer {
        name,
        root: root.to_owned(),
        paths,
        levels,
        axes,
        timepoints,
        colors,
        properties,
        segment_map,
        region_graph: discover_region_graph(root),
        identity_graph,
        scoped_relations,
    })
}

pub(super) fn open_staged_label(root: &Path) -> Result<LabelLayer, String> {
    if let Ok(label) = open_label(root, "job preview".into()) {
        return Ok(label);
    }
    // A streaming whole-image writer creates level zero before it writes group multiscale
    // metadata. Reading that one array is enough for a bounded live preview; the completed review
    // path above discovers the full pyramid once it exists.
    let info = read_array_info(root, "0").map_err(|error| error.to_string())?;
    let axes = vec!["z".into(), "y".into(), "x".into()];
    let level = shape_xyz(&info.shape, &axes)?;
    Ok(LabelLayer {
        name: "job preview".into(),
        root: root.to_owned(),
        paths: vec!["0".into()],
        levels: vec![level],
        axes,
        timepoints: 1,
        colors: HashMap::new(),
        properties: HashMap::new(),
        segment_map: None,
        region_graph: None,
        identity_graph: None,
        scoped_relations: BTreeMap::new(),
    })
}
fn shape_xyz(shape: &[u64], axes: &[String]) -> Result<[u32; 3], String> {
    let axis = |name: &str| axes.iter().position(|v| v == name);
    let get = |name: &str, default: u64| {
        axis(name)
            .and_then(|i| shape.get(i).copied())
            .unwrap_or(default)
    };
    Ok([
        u32::try_from(get("x", 1)).map_err(|_| "label x dimension is too large")?,
        u32::try_from(get("y", 1)).map_err(|_| "label y dimension is too large")?,
        u32::try_from(get("z", 1)).map_err(|_| "label z dimension is too large")?,
    ])
}

pub(super) fn read_label_region(
    label: &LabelLayer,
    level: usize,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    z: u32,
    t: u32,
) -> Result<(Vec<u64>, u32, u32), String> {
    read_label_plane_region(label, level, OrthogonalPlane::Xy, x, y, width, height, z, t)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn read_label_plane_region(
    label: &LabelLayer,
    level: usize,
    plane: OrthogonalPlane,
    u: u32,
    v: u32,
    width: u32,
    height: u32,
    cut: u32,
    t: u32,
) -> Result<(Vec<u64>, u32, u32), String> {
    let info = read_array_info(&label.root, &label.paths[level]).map_err(|e| e.to_string())?;
    let mut start = vec![0; info.shape.len()];
    let mut shape = vec![1; info.shape.len()];
    let (h_axis, v_axis, cut_axis) = plane.axes();
    for (i, axis) in label.axes.iter().enumerate() {
        let spatial_axis = match axis.as_str() {
            "x" => Some(0),
            "y" => Some(1),
            "z" => Some(2),
            "t" => {
                start[i] = t.min(label.timepoints.saturating_sub(1)) as u64;
                None
            }
            _ => None,
        };
        if spatial_axis == Some(h_axis) {
            start[i] = u as u64;
            shape[i] = width as u64;
        } else if spatial_axis == Some(v_axis) {
            start[i] = v as u64;
            shape[i] = height as u64;
        } else if spatial_axis == Some(cut_axis) {
            start[i] = cut.min(label.levels[level][cut_axis].saturating_sub(1)) as u64;
        }
    }
    let bytes = read_array_region(&label.root, &label.paths[level], &start, &shape)?;
    let values = decode_ids(&bytes, &info.dtype)?;
    Ok((values, width, height))
}
pub(super) fn decode_ids(bytes: &[u8], dtype: &str) -> Result<Vec<u64>, String> {
    let little = !dtype.starts_with('>');
    let width = if dtype.contains("uint8") || dtype.ends_with("u1") {
        1
    } else if dtype.contains("uint16") || dtype.ends_with("u2") {
        2
    } else if dtype.contains("uint32") || dtype.ends_with("u4") {
        4
    } else if dtype.contains("uint64") || dtype.ends_with("u8") {
        8
    } else {
        return Err(format!("label dtype {dtype} is not an unsigned integer"));
    };
    if bytes.len() % width != 0 {
        return Err("label byte length is not a whole number of values".into());
    }
    Ok(bytes
        .chunks_exact(width)
        .map(|b| {
            let mut a = [0u8; 8];
            a[..width].copy_from_slice(b);
            if little {
                u64::from_le_bytes(a)
            } else {
                a[..width].reverse();
                u64::from_le_bytes(a)
            }
        })
        .collect())
}
pub(super) fn hashed_color(id: u64) -> [u8; 4] {
    hashed_seed_color(id)
}

pub(super) fn hashed_domain_color(domain: &DomainId, id: u64) -> [u8; 4] {
    let salt = domain
        .as_str()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        });
    hashed_seed_color(id ^ salt.rotate_left(17))
}

fn hashed_seed_color(seed: u64) -> [u8; 4] {
    let mut x = seed.wrapping_mul(0x9E3779B97F4A7C15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58476D1CE4E5B9);
    x ^= x >> 27;
    [
        (80 + (x & 127)) as u8,
        (80 + ((x >> 8) & 127)) as u8,
        (80 + ((x >> 16) & 127)) as u8,
        255,
    ]
}
#[cfg(test)]
#[cfg(test)]
pub(super) fn measurement_color(value: f64) -> [u8; 4] {
    let t = value.clamp(0.0, 1.0);
    let stops = [
        [68., 1., 84.],
        [59., 82., 139.],
        [33., 145., 140.],
        [94., 201., 98.],
        [253., 231., 37.],
    ];
    let s = t * 4.;
    let i = (s.floor() as usize).min(3);
    let f = s - i as f64;
    [
        (stops[i][0] * (1. - f) + stops[i + 1][0] * f) as u8,
        (stops[i][1] * (1. - f) + stops[i + 1][1] * f) as u8,
        (stops[i][2] * (1. - f) + stops[i + 1][2] * f) as u8,
        255,
    ]
}
/// Resolve the standardized image-label object for OME-Zarr 0.5 and 0.4.
/// Keep colors and properties on the same metadata namespace.
fn image_label_metadata(json: &serde_json::Value) -> Option<&serde_json::Value> {
    let attrs = json.get("attributes").unwrap_or(json);
    attrs
        .get("ome")
        .and_then(|ome| ome.get("image-label"))
        .or_else(|| attrs.get("image-label"))
}

fn read_label_colors(root: &Path) -> HashMap<u64, [u8; 4]> {
    let path = if root.join("zarr.json").is_file() {
        root.join("zarr.json")
    } else {
        root.join(".zattrs")
    };
    let Ok(bytes) = fs::read(path) else {
        return HashMap::new();
    };
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return HashMap::new();
    };
    let colors = image_label_metadata(&json)
        .and_then(|label| label.get("colors").or_else(|| label.get("colormap")));
    let mut out = HashMap::new();
    if let Some(rows) = colors.and_then(|v| v.as_array()) {
        for row in rows {
            if let Some(a) = row.as_array() {
                if a.len() >= 4 {
                    if let (Some(id), Some(r), Some(g), Some(b)) =
                        (a[0].as_u64(), a[1].as_u64(), a[2].as_u64(), a[3].as_u64())
                    {
                        out.insert(
                            id,
                            [
                                r as u8,
                                g as u8,
                                b as u8,
                                a.get(4).and_then(|v| v.as_u64()).unwrap_or(255) as u8,
                            ],
                        );
                    }
                }
            } else if let Some(o) = row.as_object() {
                if let (Some(id), Some(c)) = (
                    o.get("label-value").and_then(|v| v.as_u64()),
                    o.get("rgba").and_then(|v| v.as_array()),
                ) {
                    if c.len() >= 3 {
                        out.insert(
                            id,
                            [
                                c[0].as_u64().unwrap_or(0) as u8,
                                c[1].as_u64().unwrap_or(0) as u8,
                                c[2].as_u64().unwrap_or(0) as u8,
                                c.get(3).and_then(|v| v.as_u64()).unwrap_or(255) as u8,
                            ],
                        );
                    }
                }
            }
        }
    }
    out
}
fn read_label_properties(root: &Path) -> HashMap<u64, AtlasEntry> {
    let path = if root.join("zarr.json").is_file() {
        root.join("zarr.json")
    } else {
        root.join(".zattrs")
    };
    let Ok(bytes) = fs::read(path) else {
        return HashMap::new();
    };
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return HashMap::new();
    };
    let Some(properties) = image_label_metadata(&json).and_then(|label| label.get("properties"))
    else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    if let Some(rows) = properties.as_array() {
        for row in rows {
            let Some(object) = row.as_object() else {
                continue;
            };
            let Some(id) = object
                .get("label-value")
                .or_else(|| object.get("id"))
                .and_then(|v| v.as_u64())
            else {
                continue;
            };
            out.insert(
                id,
                AtlasEntry {
                    name: object
                        .get("name")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned),
                    acronym: object
                        .get("acronym")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned),
                },
            );
        }
    } else if let Some(rows) = properties.as_object() {
        for (id, row) in rows {
            let Ok(id) = id.parse() else { continue };
            out.insert(
                id,
                AtlasEntry {
                    name: row.get("name").and_then(|v| v.as_str()).map(str::to_owned),
                    acronym: row
                        .get("acronym")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned),
                },
            );
        }
    }
    out
}

#[cfg(test)]
mod source_presence_tests {
    use super::source_presence;

    #[test]
    fn presence_lists_labels_and_object_tables_but_not_hidden_or_measurement_tables() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(source_presence(root.path()), (false, false));
        std::fs::create_dir_all(root.path().join("labels/.staging")).unwrap();
        std::fs::create_dir_all(root.path().join("tables/.partial")).unwrap();
        std::fs::write(root.path().join("tables/.partial/table.csv"), "x\n").unwrap();
        assert_eq!(source_presence(root.path()), (false, false));
        let measured = root.path().join("tables/measured");
        std::fs::create_dir_all(&measured).unwrap();
        std::fs::write(measured.join("table.csv"), "label,area\n1,2\n").unwrap();
        std::fs::write(
            measured.join("zarr.json"),
            r#"{"attributes":{"rozt_features":{"label":"cells"}}}"#,
        )
        .unwrap();
        let (_, objects) = source_presence(root.path());
        if super::measurement_binding(&measured).is_ok_and(|binding| binding.is_some()) {
            assert!(!objects, "measurement-only tables are not object tables");
        }
        std::fs::create_dir_all(root.path().join("labels/cells")).unwrap();
        std::fs::write(root.path().join("tables/objects.csv"), "x,y,z\n1,2,3\n").unwrap();
        assert_eq!(source_presence(root.path()), (true, true));
    }
}

#[cfg(test)]
mod image_label_metadata_tests {
    use super::{read_label_colors, read_label_properties};
    use serde_json::json;

    #[test]
    fn ome05_label_colors_and_properties_share_the_standard_namespace() {
        let root = tempfile::tempdir().unwrap();
        let label = json!({"colors":[{"label-value":1,"rgba":[255,150,0,255]}],
            "properties":[{"label-value":1,"name":"retained vessel wall"}]});
        // Exercise both actual storage layouts, including conflicting legacy
        // fields: a 0.5 label must use its canonical OME metadata consistently.
        for metadata in [
            json!({"zarr_format":3,"node_type":"group","attributes":{
                "ome":{"version":"0.5","image-label":label.clone()},
                "image-label":{"colors":[[1,0,0,0,255]],"properties":[{"label-value":1,"name":"wrong namespace"}]}}}),
            json!({"image-label":label}),
        ] {
            let path = if metadata.get("zarr_format").is_some() {
                "zarr.json"
            } else {
                ".zattrs"
            };
            std::fs::write(
                root.path().join(path),
                serde_json::to_vec(&metadata).unwrap(),
            )
            .unwrap();
            assert_eq!(
                read_label_colors(root.path()).get(&1),
                Some(&[255, 150, 0, 255])
            );
            assert_eq!(
                read_label_properties(root.path())
                    .get(&1)
                    .unwrap()
                    .name
                    .as_deref(),
                Some("retained vessel wall")
            );
            std::fs::remove_file(root.path().join(path)).unwrap();
        }
    }
}
