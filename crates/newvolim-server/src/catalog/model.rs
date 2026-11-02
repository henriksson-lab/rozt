use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{
    catalog::discovery::{
        facts_declare_multiscales, facts_declare_overlay, facts_overlay_source, read_group_facts,
    },
    plates::model::PlateRecord,
};

/// Everything discoverable during one filesystem pass. Paths, rather than browser IDs, are
/// cached so naming and authorization remain deterministic when configuration changes.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct UnifiedCatalogDiscovery {
    pub(crate) datasets: Vec<PathBuf>,
    pub(crate) overlays: Vec<DiscoveredOverlay>,
    pub(crate) plates: Vec<PlateRecord>,
    pub(crate) collection_manifests: Vec<PathBuf>,
}

impl UnifiedCatalogDiscovery {
    pub(crate) fn append(&mut self, mut other: Self) {
        self.datasets.append(&mut other.datasets);
        self.overlays.append(&mut other.overlays);
        self.plates.append(&mut other.plates);
        self.collection_manifests
            .append(&mut other.collection_manifests);
    }

    pub(crate) fn sort(&mut self) {
        self.datasets.sort_unstable();
        self.datasets.dedup();
        self.overlays.sort_unstable_by(|a, b| a.root.cmp(&b.root));
        self.overlays.dedup_by(|a, b| a.root == b.root);
        self.plates
            .sort_by(|a, b| a.summary.path.cmp(&b.summary.path));
        self.plates.dedup_by(|a, b| a.directory == b.directory);
        self.collection_manifests.sort_unstable();
        self.collection_manifests.dedup();
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct DiscoveredOverlay {
    pub(crate) root: PathBuf,
    pub(crate) source: PathBuf,
}

#[derive(Debug)]
pub(crate) struct GroupFacts {
    pub(crate) attributes: serde_json::Value,
    pub(crate) node_type: Option<String>,
}

#[derive(Debug)]
pub(crate) struct NgffNodeClassification {
    pub(crate) kind: NgffNodeKind,
    pub(crate) plate: Option<serde_json::Value>,
    pub(crate) ome_container: bool,
}

#[derive(Debug)]
pub(crate) enum NgffNodeKind {
    Image,
    Overlay { source: Option<PathBuf> },
    Array,
    Container,
}

pub(crate) struct NgffNodeClassifier;

impl NgffNodeClassifier {
    pub(crate) fn classify(
        directory: &Path,
    ) -> Result<NgffNodeClassification, Box<dyn std::error::Error>> {
        let facts = read_group_facts(directory)?;
        let plate = facts.as_ref().and_then(|facts| {
            facts
                .attributes
                .pointer("/ome/plate")
                .or_else(|| facts.attributes.get("plate"))
                .cloned()
        });
        let ome_container = facts
            .as_ref()
            .is_some_and(|facts| facts.attributes.get("ome").is_some());
        let kind = if facts.as_ref().is_some_and(facts_declare_multiscales) {
            NgffNodeKind::Image
        } else if facts.as_ref().is_some_and(facts_declare_overlay) {
            NgffNodeKind::Overlay {
                source: facts
                    .as_ref()
                    .and_then(|facts| facts_overlay_source(directory, facts)),
            }
        } else if directory.join(".zarray").is_file()
            || facts
                .as_ref()
                .is_some_and(|facts| facts.node_type.as_deref() == Some("array"))
        {
            NgffNodeKind::Array
        } else {
            NgffNodeKind::Container
        };
        Ok(NgffNodeClassification {
            kind,
            plate,
            ome_container,
        })
    }
}
