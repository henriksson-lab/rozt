use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use super::super::cache::BoundedLru;
use super::identity_segment_maps::SegmentMapCache;
use super::region_graph::RegionGraphCache;
use crate::features::dense_label_edits;
use newvolim_io::{ArrayInfo, LocalArrayReader};

pub(in crate::features) struct CachedLabelArray {
    pub(in crate::features) info: ArrayInfo,
    pub(in crate::features) reader: LocalArrayReader,
}

/// Owns every cache and mutable overlay whose identity is a categorical label source.
#[derive(Clone)]
pub(in crate::features::store) struct LabelFeatureStore {
    pub(in crate::features::store) arrays:
        Arc<Mutex<BoundedLru<(PathBuf, String), Arc<CachedLabelArray>>>>,
    pub(in crate::features::store) segment_maps: SegmentMapCache,
    pub(in crate::features::store) region_graphs: RegionGraphCache,
    pub(in crate::features::store) dense_edits: dense_label_edits::DenseLabelEdits,
}

impl Default for LabelFeatureStore {
    fn default() -> Self {
        Self {
            arrays: Arc::new(Mutex::new(BoundedLru::new(128))),
            segment_maps: Default::default(),
            region_graphs: Default::default(),
            dense_edits: Default::default(),
        }
    }
}
