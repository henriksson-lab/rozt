use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::features::model::{DatasetFeatures, LabelLayer};

use super::{
    super::catalog::FeatureCatalog, identity_segment_maps::IdentitySegmentMaps,
    state::LabelFeatureStore,
};

/// Concrete collaborators required by proofreading operations.
///
/// This is an owned capability bundle, not a forwarding store facade: dataset discovery/state
/// paths, categorical caches, and identity-map access are represented by their actual owners.
#[derive(Clone)]
pub(in crate::features::store) struct ProofreadingContext {
    pub(in crate::features::store) catalog: FeatureCatalog,
    pub(in crate::features::store) labels: LabelFeatureStore,
    pub(in crate::features::store) identity_maps: IdentitySegmentMaps,
}

impl ProofreadingContext {
    pub(in crate::features::store) fn dataset(
        &self,
        root: &Path,
    ) -> Result<Arc<DatasetFeatures>, String> {
        self.catalog.dataset(root)
    }

    pub(in crate::features::store) fn state_dataset_dir(&self, root: &Path) -> Option<PathBuf> {
        self.catalog.state_dataset_dir(root)
    }

    pub(in crate::features::store) fn label_layer(
        &self,
        root: &Path,
        name: &str,
    ) -> Result<LabelLayer, String> {
        validate_feature_name(name)?;
        self.dataset(root)?
            .labels
            .iter()
            .find(|label| label.name == name)
            .cloned()
            .ok_or_else(|| "unknown label layer".into())
    }

    pub(in crate::features::store) fn invalidate_dataset(&self, root: &Path) -> Result<(), String> {
        self.catalog.invalidate_dataset(root)
    }
}

fn validate_feature_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
        Err("invalid segmentation name".into())
    } else {
        Ok(())
    }
}
