use std::{
    io::BufReader,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::plates::model::PlateRecord;
use crate::{catalog::identity_index::CatalogIdentityIndex, collections::store::CollectionCatalog};
use newvolim_protocol::DatasetListEntry;
use std::collections::HashMap;

use crate::plates::model::PlateCatalog;

/// One immutable, atomically installed catalog generation.
#[derive(Clone, Debug, Default)]
pub(crate) struct LiveCatalogSnapshot {
    pub(crate) identity: CatalogIdentityIndex,
    pub(crate) datasets: HashMap<String, PathBuf>,
    pub(crate) overlays: HashMap<String, PathBuf>,
    /// Metadata/publication identity observed when this generation was installed. Controlled
    /// publications still bump the monotonic dataset version even when this digest is unchanged.
    pub(crate) fingerprints: HashMap<String, String>,
    pub(crate) entries: Vec<DatasetListEntry>,
    pub(crate) plates: PlateCatalog,
    /// Collection manifests belong to the same immutable generation as datasets and metadata.
    /// A rescan constructs a detached catalogue and installs both owners in one pointer swap.
    pub(crate) collections: CollectionCatalog,
    pub(crate) revision: u64,
}

/// Everything discoverable during one filesystem pass. Paths, rather than browser IDs, are
/// cached so naming and authorization remain deterministic when configuration changes.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct UnifiedCatalogDiscovery {
    pub(crate) datasets: Vec<PathBuf>,
    /// Folders below a source root that could not be read (e.g. another user's private folder), with
    /// the reason. They are skipped; the catalog keeps its previous entries below them.
    #[serde(default)]
    pub(crate) unreadable: Vec<(PathBuf, String)>,
    pub(crate) overlays: Vec<DiscoveredOverlay>,
    pub(crate) plates: Vec<PlateRecord>,
    pub(crate) collection_manifests: Vec<PathBuf>,
}

impl UnifiedCatalogDiscovery {
    pub(crate) fn append(&mut self, mut other: Self) {
        self.datasets.append(&mut other.datasets);
        self.unreadable.append(&mut other.unreadable);
        self.overlays.append(&mut other.overlays);
        self.plates.append(&mut other.plates);
        self.collection_manifests
            .append(&mut other.collection_manifests);
    }

    pub(crate) fn sort(&mut self) {
        self.datasets.sort_unstable();
        self.datasets.dedup();
        self.unreadable.sort_unstable();
        self.unreadable.dedup_by(|a, b| a.0 == b.0);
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

pub(crate) fn read_group_facts(
    directory: &Path,
) -> Result<Option<GroupFacts>, Box<dyn std::error::Error>> {
    for (file, nested) in [("zarr.json", true), (".zattrs", false)] {
        let path = directory.join(file);
        if !path.is_file() {
            continue;
        }
        let document: serde_json::Value =
            serde_json::from_reader(BufReader::new(std::fs::File::open(path)?))?;
        let node_type = document
            .get("node_type")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let attributes = if nested {
            document
                .get("attributes")
                .cloned()
                .unwrap_or(serde_json::Value::Null)
        } else {
            document
        };
        return Ok(Some(GroupFacts {
            attributes,
            node_type,
        }));
    }
    Ok(None)
}

pub(crate) fn facts_declare_multiscales(facts: &GroupFacts) -> bool {
    facts
        .attributes
        .get("multiscales")
        .or_else(|| {
            facts
                .attributes
                .get("ome")
                .and_then(|ome| ome.get("multiscales"))
        })
        .and_then(serde_json::Value::as_array)
        .is_some_and(|items| !items.is_empty())
}

pub(crate) fn facts_declare_overlay(facts: &GroupFacts) -> bool {
    facts
        .attributes
        .get("overlay")
        .and_then(|overlay| overlay.get("version"))
        .and_then(serde_json::Value::as_u64)
        == Some(1)
}

pub(crate) fn facts_overlay_source(directory: &Path, facts: &GroupFacts) -> Option<PathBuf> {
    let overlay = facts.attributes.get("overlay")?;
    if overlay.get("version").and_then(serde_json::Value::as_u64) != Some(1) {
        return None;
    }
    let source = PathBuf::from(overlay.get("source")?.as_str()?);
    let source = if source.is_absolute() {
        source
    } else {
        directory.join(source)
    };
    source.canonicalize().ok()
}

pub(crate) fn is_dataset_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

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
