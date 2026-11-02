//! Immutable source-publication identities used by render and feature requests.

use crate::objects::collection::CanonicalDatasetId;
use crate::sources::version::PinnedDatasetVersion;
use serde::{Deserialize, Serialize};

/// Immutable identity of source pixels. Every chunk request must carry this complete value;
/// omitting a revision or timepoint would make its meaning depend on mutable session state.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceIdentity {
    pub dataset_id: CanonicalDatasetId,
    pub publication: PinnedDatasetVersion,
    pub source_revision: String,
    pub layer_instance: String,
    pub timepoint: u32,
}

/// One layer and the exact immutable source publication the client planned to render.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayerSourceAuthority {
    pub layer_id: u64,
    pub source: SourceIdentity,
}

/// Immutable authority for dataset-local feature content such as a raw label pyramid.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabelContentAuthority {
    pub dataset_id: CanonicalDatasetId,
    pub publication: PinnedDatasetVersion,
    pub source_revision: String,
    pub label: String,
    pub content_revision: String,
}

impl SourceIdentity {
    /// Unambiguous local cache/debug key. The HTTP wire remains the typed object above.
    pub fn cache_key(&self) -> String {
        format!(
            "{}\0{}\0{}\0{}\0{}",
            self.dataset_id.as_str(),
            self.publication.get(),
            self.source_revision,
            self.layer_instance,
            self.timepoint
        )
    }
}
