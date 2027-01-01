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

/// Return the content/geometry fingerprint carried by a source revision.
///
/// Runtime source authorities prefix the durable fingerprint with the dataset publication
/// (`dataset-vN;...`) so caches also retire when a publication is replaced. Authored coordinate
/// systems intentionally bind to the fingerprint: adding annotations advances the publication
/// but does not move already-authored voxel coordinates. Keeping this parser here prevents each
/// annotation/render adapter from inventing a subtly different string comparison.
pub fn source_revision_fingerprint(revision: &str) -> &str {
    let Some(rest) = revision.strip_prefix("dataset-v") else {
        return revision;
    };
    let Some((version, fingerprint)) = rest.split_once(';') else {
        return revision;
    };
    if version.is_empty() || !version.bytes().all(|byte| byte.is_ascii_digit()) {
        return revision;
    }
    fingerprint
}

/// Coordinate-bearing authored data remains attached when only the dataset publication changes,
/// while a different metadata/content fingerprint is rejected.
pub fn source_revisions_share_fingerprint(left: &str, right: &str) -> bool {
    source_revision_fingerprint(left) == source_revision_fingerprint(right)
}

#[cfg(test)]
mod tests {
    use super::{source_revision_fingerprint, source_revisions_share_fingerprint};

    #[test]
    fn authored_fingerprint_matches_a_versioned_runtime_authority() {
        let fingerprint = "zarr-metadata-sha256:abc";
        assert_eq!(
            source_revision_fingerprint("dataset-v27;zarr-metadata-sha256:abc"),
            fingerprint
        );
        assert!(source_revisions_share_fingerprint(
            fingerprint,
            "dataset-v27;zarr-metadata-sha256:abc"
        ));
        assert!(source_revisions_share_fingerprint(
            "dataset-v26;zarr-metadata-sha256:abc",
            "dataset-v27;zarr-metadata-sha256:abc"
        ));
        assert!(!source_revisions_share_fingerprint(
            fingerprint,
            "dataset-v27;zarr-metadata-sha256:def"
        ));
    }

    #[test]
    fn malformed_publication_prefix_is_not_silently_stripped() {
        for revision in ["dataset-v;hash", "dataset-vx;hash", "dataset-v3hash"] {
            assert_eq!(source_revision_fingerprint(revision), revision);
        }
    }
}
