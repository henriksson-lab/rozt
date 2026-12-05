use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::Arc,
    time::Instant,
};

use newvolim_protocol::{
    FeatureMetadata, GateDefinition, GeneGroup, MeasurementSummary, ObjectColumn, ObjectSummary,
};
use ngff_label_map::{DomainId, IdentityGraph, ScopedId, ScopedRelation};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug)]
pub(super) struct LabelLayer {
    pub(super) name: String,
    pub(super) root: PathBuf,
    pub(super) paths: Vec<String>,
    pub(super) levels: Vec<[u32; 3]>,
    pub(super) axes: Vec<String>,
    /// Extent of the `t` axis, equal at every level; 1 when the label has none.
    pub(super) timepoints: u32,
    pub(super) colors: HashMap<u64, [u8; 4]>,
    pub(super) properties: HashMap<u64, AtlasEntry>,
    /// The fragment -> segment map store the label group declares, if any.
    pub(super) segment_map: Option<PathBuf>,
    /// The supervoxel region adjacency graph (`attributes.region_graph`), if declared.
    pub(super) region_graph: Option<PathBuf>,
    pub(super) identity_graph: Option<IdentityGraph>,
    /// Explicit compound-key relations for timepoint-scoped external IDs.
    pub(super) scoped_relations: BTreeMap<String, ScopedRelation>,
}

#[derive(Clone, Debug)]
pub(super) enum ColumnValues {
    Number(Vec<f64>),
    Text(Vec<String>),
}

impl ColumnValues {
    pub(super) fn category(&self, row: usize) -> Option<std::borrow::Cow<'_, str>> {
        match self {
            Self::Text(values) => values.get(row).map(String::as_str).filter(|s| !s.is_empty()).map(std::borrow::Cow::Borrowed),
            Self::Number(values) => values.get(row).filter(|v| v.is_finite()).map(|v| std::borrow::Cow::Owned(v.to_string())),
        }
    }

    pub(super) fn marker_value(&self, row: usize) -> Option<f64> {
        match self {
            Self::Number(values) => values.get(row).copied().filter(|v| v.is_finite()),
            Self::Text(_) => self.category(row).map(|value| {
                let hash = value.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                    (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
                });
                (hash & ((1 << 53) - 1)) as f64
            }),
        }
    }

    pub(super) fn as_numbers(&self) -> Option<&[f64]> {
        match self {
            Self::Number(values) => Some(values),
            Self::Text(_) => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct ObjectTable {
    pub(super) name: String,
    pub(super) positions: Vec<[f64; 3]>,
    pub(super) has_z: bool,
    pub(super) columns: Vec<(String, ColumnValues)>,
    pub(super) identity_column: Option<String>,
    pub(super) identity_domain: Option<DomainId>,
    pub(super) ids: Option<Vec<u64>>,
    pub(super) rows_by_id: HashMap<u64, usize>,
    pub(super) source_toggled: Vec<bool>,
    pub(super) source_deleted: Vec<bool>,
    pub(super) grid: ObjectGrid,
    /// The length unit of `positions` as read, when the source declared physical coordinates
    /// (`x_um`-style column names, or a native coordinate column with a length unit). Discovery
    /// converts such positions to level-zero voxels and clears this.
    pub(super) position_unit: Option<String>,
    /// The column holding each row's timepoint: a native table's `t` index coordinate, or a
    /// `t` / `t_index` column of a CSV or Parquet table. Set at read time.
    pub(super) time_column: Option<String>,
    /// Each row's timepoint, derived from `time_column` by discovery ([`assign_times`]). `None`
    /// for a table without time: it is shown at every timepoint, as before.
    pub(super) times: Option<Vec<u32>>,
    /// The table's declared tracking role (`extensions["tracking"]` of a native table).
    pub(super) extension: Option<crate::features::tracking::TrackingExtension>,
    /// For a detections table: its tracks, lineage and drift, attached by discovery.
    pub(super) tracking: Option<Arc<crate::features::tracking::TrackingSet>>,
}

#[derive(Clone, Debug)]
pub(super) struct ObjectGrid {
    pub(super) origin: [f64; 2],
    pub(super) cell: [f64; 2],
    pub(super) shape: [usize; 2],
    pub(super) offsets: Vec<u32>,
    pub(super) rows: Vec<u32>,
}

impl ObjectGrid {
    pub(super) fn build(positions: &[[f64; 3]]) -> Self {
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        for p in positions {
            lo[0] = lo[0].min(p[1]);
            lo[1] = lo[1].min(p[2]);
            hi[0] = hi[0].max(p[1]);
            hi[1] = hi[1].max(p[2]);
        }
        if !lo[0].is_finite() {
            lo = [0.0; 2];
            hi = [1.0; 2]
        }
        let target = ((positions.len() as f64 / 64.0).sqrt().ceil() as usize).clamp(1, 512);
        let cell = [
            ((hi[0] - lo[0]).max(1.0)) / target as f64,
            ((hi[1] - lo[1]).max(1.0)) / target as f64,
        ];
        let shape = [target, target];
        let bucket_count = target * target;
        let mut offsets = vec![0u32; bucket_count + 1];
        for p in positions {
            let (by, bx) = Self::bucket(lo, cell, shape, p[1], p[2]);
            offsets[by * target + bx + 1] += 1;
        }
        for bucket in 0..bucket_count {
            offsets[bucket + 1] += offsets[bucket];
        }
        let mut cursor = offsets[..bucket_count].to_vec();
        let mut rows = vec![0u32; positions.len()];
        for (row, p) in positions.iter().enumerate() {
            let (by, bx) = Self::bucket(lo, cell, shape, p[1], p[2]);
            let bucket = by * target + bx;
            rows[cursor[bucket] as usize] = row as u32;
            cursor[bucket] += 1;
        }
        Self {
            origin: lo,
            cell,
            shape,
            offsets,
            rows,
        }
    }
    fn bucket(
        origin: [f64; 2],
        cell: [f64; 2],
        shape: [usize; 2],
        y: f64,
        x: f64,
    ) -> (usize, usize) {
        (
            (((y - origin[0]) / cell[0]).floor().max(0.0) as usize).min(shape[0] - 1),
            (((x - origin[1]) / cell[1]).floor().max(0.0) as usize).min(shape[1] - 1),
        )
    }
    pub(super) fn candidates(
        &self,
        y0: f64,
        y1: f64,
        x0: f64,
        x1: f64,
    ) -> impl Iterator<Item = u32> + '_ {
        let (by0, bx0) = Self::bucket(self.origin, self.cell, self.shape, y0, x0);
        let (by1, bx1) = Self::bucket(self.origin, self.cell, self.shape, y1, x1);
        (by0..=by1).flat_map(move |by| {
            (bx0..=bx1).flat_map(move |bx| {
                let bucket = by * self.shape[1] + bx;
                self.rows[self.offsets[bucket] as usize..self.offsets[bucket + 1] as usize]
                    .iter()
                    .copied()
            })
        })
    }
}

#[derive(Clone, Debug)]
pub(super) struct MeasurementTable {
    pub(super) name: String,
    pub(super) region: Option<String>,
    pub(super) ids: Vec<u64>,
    pub(super) rows_by_id: HashMap<u64, usize>,
    pub(super) columns: Vec<(String, Vec<Option<f64>>)>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct AtlasEntry {
    pub(super) name: Option<String>,
    pub(super) acronym: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct DatasetFeatures {
    pub(super) labels: Vec<LabelLayer>,
    pub(super) objects: Vec<ObjectTable>,
    pub(super) tables: Vec<MeasurementTable>,
    pub(super) atlas: HashMap<u64, AtlasEntry>,
    pub(super) feature_metadata: HashMap<(String, String), FeatureMetadata>,
    /// Tracking results, one per detections table (which also carries it).
    pub(super) tracking: Vec<Arc<crate::features::tracking::TrackingSet>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReviewDisk {
    pub(super) revision: u64,
    /// Domain of every numeric ID in this store. Missing only in legacy stores until rewritten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) domain: Option<DomainId>,
    pub(super) states: HashMap<u64, ReviewFlags>,
    #[serde(skip)]
    pub(super) scoped_states: HashMap<ScopedId, ReviewFlags>,
    #[serde(default)]
    pub(super) deleted_order: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) undo_states: Option<HashMap<u64, ReviewFlags>>,
    #[serde(skip)]
    pub(super) toggled_dense: Vec<bool>,
    #[serde(skip)]
    pub(super) deleted_dense: Vec<bool>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub(super) struct ReviewFlags {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) toggled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) deleted: Option<bool>,
}

#[derive(Clone)]
pub(super) struct EvaluatedGate {
    pub(super) dataset: PathBuf,
    pub(super) result: String,
    pub(super) review_revision: u64,
    pub(super) gate: GateDefinition,
    pub(super) expires: Instant,
}

impl ObjectTable {
    pub(super) fn identity_domain(&self) -> DomainId {
        self.identity_domain.clone().unwrap_or_else(|| {
            let safe = self
                .name
                .bytes()
                .map(|byte| {
                    if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
                        byte as char
                    } else {
                        '_'
                    }
                })
                .collect::<String>();
            DomainId::new(format!("objects.{safe}")).expect("sanitized table domain is valid")
        })
    }

    pub(super) fn population_generation(&self, review_revision: u64) -> ngff_label_map::Generation {
        let mut revision = 0xcbf2_9ce4_8422_2325_u64;
        let mut mix = |value: u64| {
            revision = (revision ^ value).wrapping_mul(0x100_0000_01b3);
        };
        for id in self.ids.iter().flatten() {
            mix(*id);
        }
        for (_, values) in &self.columns {
            match values {
                ColumnValues::Number(values) => {
                    values.iter().for_each(|value| mix(value.to_bits()))
                }
                ColumnValues::Text(values) => values
                    .iter()
                    .flat_map(|value| value.bytes())
                    .for_each(|byte| mix(u64::from(byte))),
            }
        }
        ngff_label_map::Generation(vec![
            ngff_label_map::RelationGeneration {
                relation: format!("table.{}", self.name),
                revision,
            },
            ngff_label_map::RelationGeneration {
                relation: "review".into(),
                revision: review_revision,
            },
        ])
    }

    fn gene_groups(&self) -> Vec<GeneGroup> {
        let find_column = |name| {
            self.columns
                .iter()
                .find_map(|(column, values)| (column == name).then_some(values))
        };
        let (Some(ColumnValues::Number(ids)), Some(ColumnValues::Text(names))) =
            (find_column("gene_id"), find_column("gene"))
        else {
            return Vec::new();
        };
        let mut groups = BTreeMap::<u64, (Option<&str>, bool, u64)>::new();
        for (&id, name) in ids.iter().zip(names) {
            let Some(id) = category_id(id) else {
                continue;
            };
            let (label, conflicting, count) = groups.entry(id).or_default();
            let name = name.trim();
            if !name.is_empty() {
                *conflicting |= *label.get_or_insert(name) != name;
            }
            *count += 1;
        }
        groups
            .into_iter()
            .map(|(id, (label, conflicting, count))| GeneGroup {
                id,
                name: match (label, conflicting) {
                    (Some(name), false) => name.to_owned(),
                    _ => id.to_string(),
                },
                count,
            })
            .collect()
    }

    pub(super) fn summary(&self) -> ObjectSummary {
        ObjectSummary {
            name: self.name.clone(),
            content_revision: String::new(),
            count: self.positions.len() as u64,
            has_z: self.has_z,
            gene_groups: self.gene_groups(),
            identity_column: self.identity_column.clone(),
            identity_domain: self
                .ids
                .as_ref()
                .map(|_| super::label_map_adapter::domain_to_wire(&self.identity_domain())),
            time_column: self.times.as_ref().and(self.time_column.clone()),
            timepoints: self
                .times
                .as_ref()
                .map(|times| times.iter().copied().max().map_or(0, |t| t + 1)),
            columns: self
                .columns
                .iter()
                .map(|(name, v)| match v {
                    ColumnValues::Number(values) => {
                        let mut lo = f64::INFINITY;
                        let mut hi = f64::NEG_INFINITY;
                        for n in values.iter().filter(|v| v.is_finite()) {
                            lo = lo.min(*n);
                            hi = hi.max(*n)
                        }
                        ObjectColumn {
                            feature: None,
                            name: name.clone(),
                            numeric: true,
                            range: (lo <= hi).then_some([lo, hi]),
                        }
                    }
                    ColumnValues::Text(_) => ObjectColumn {
                        feature: None,
                        name: name.clone(),
                        numeric: false,
                        range: None,
                    },
                })
                .collect(),
        }
    }
}

/// Object-table numbers pass through f64 and browser JSON numbers.
pub(super) fn category_id(value: f64) -> Option<u64> {
    if (0.0..=9_007_199_254_740_991.0).contains(&value) && value.fract() == 0.0 {
        Some(value as u64)
    } else {
        None
    }
}

impl MeasurementTable {
    pub(super) fn summary(&self) -> MeasurementSummary {
        MeasurementSummary {
            name: self.name.clone(),
            count: self.ids.len() as u64,
            region: self.region.clone(),
            columns: self
                .columns
                .iter()
                .map(|(name, values)| {
                    let mut lo = f64::INFINITY;
                    let mut hi = f64::NEG_INFINITY;
                    for v in values.iter().flatten().filter(|v| v.is_finite()) {
                        lo = lo.min(*v);
                        hi = hi.max(*v)
                    }
                    ObjectColumn {
                        feature: None,
                        name: name.clone(),
                        numeric: true,
                        range: (lo <= hi).then_some([lo, hi]),
                    }
                })
                .collect(),
        }
    }
}
