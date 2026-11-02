//! Pending handoff from a reduced image view into the full dataset workspace.

use newvolim_protocol::LayerChannelSummary;
use crate::catalog::CatalogDatasetKey;
use crate::dataset_workspace::DatasetAuthority;
use std::collections::HashMap;

#[derive(Clone)]
pub(in crate::app) struct PendingImageView {
    pub(in crate::app) dataset: CatalogDatasetKey,
    pub(in crate::app) authority: DatasetAuthority,
    pub(in crate::app) focus: [f64; 3],
    pub(in crate::app) zoom: f64,
    pub(in crate::app) cut: u32,
    pub(in crate::app) timepoint: u32,
    pub(in crate::app) layers: Vec<LayerChannelSummary>,
    pub(in crate::app) windows: HashMap<(u64, usize), [f64; 2]>,
}
