//! Dataset-workspace identity and typed command boundary.

use newvolim_protocol::{
    CanonicalDatasetId, LayerChannelSummary, OrthogonalPlane, PinnedDatasetVersion,
};
use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU64,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_WORKSPACE_TOKEN: AtomicU64 = AtomicU64::new(1);

fn next_workspace_token() -> u64 {
    NEXT_WORKSPACE_TOKEN.fetch_add(1, Ordering::Relaxed).max(1)
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct DatasetAuthority {
    pub origin: String,
    pub source_id: String,
    pub dataset_id: CanonicalDatasetId,
    pub publication: PinnedDatasetVersion,
    pub source_revision: String,
}

impl DatasetAuthority {
    /// Construct the one browser authority represented by a catalogue record.
    pub fn from_record(origin: String, record: &newvolim_protocol::DatasetRecord) -> Self {
        Self {
            origin,
            source_id: record.source_id.clone(),
            dataset_id: record.id.clone(),
            publication: record.publication_version,
            source_revision: record.source_revision(),
        }
    }

    pub fn catalog_key(&self) -> (String, String, CanonicalDatasetId) {
        (
            self.origin.clone(),
            self.source_id.clone(),
            self.dataset_id.clone(),
        )
    }

    /// The descriptor is a response-side proof for the immutable publication requested by this
    /// owner. Keep this comparison in one place so caches cannot accidentally validate only the
    /// human-facing dataset name.
    pub fn matches_descriptor(
        &self,
        descriptor: &newvolim_protocol::DatasetImageDescriptor,
    ) -> bool {
        self.dataset_id.as_str() == descriptor.dataset_id
            && self.source_id == descriptor.source_id
            && self.publication == descriptor.publication
            && self.source_revision == descriptor.source_revision
    }

    /// Turn the catalogue's explicitly provisional empty-fingerprint authority into the exact
    /// immutable authority proved by an image descriptor.
    ///
    /// An incremental catalogue scan publishes stable identities and publication versions before
    /// it finishes hashing metadata. Such a record has exactly `dataset-vN;` as its source
    /// revision. It is useful for opening the image immediately, but must never key decoded caches.
    /// Only that one provisional representation may be upgraded. A non-empty but different
    /// revision remains a publication conflict and must take the ordinary reconciliation path.
    pub fn exact_authority_from_descriptor(
        &self,
        descriptor: &newvolim_protocol::DatasetImageDescriptor,
    ) -> Option<Self> {
        let provisional = format!("dataset-v{};", self.publication.get());
        if self.source_revision != provisional
            || self.dataset_id.as_str() != descriptor.dataset_id
            || self.source_id != descriptor.source_id
            || self.publication != descriptor.publication
            || descriptor.source_revision == provisional
            || descriptor.source_revision.is_empty()
        {
            return None;
        }
        Some(Self {
            origin: self.origin.clone(),
            source_id: self.source_id.clone(),
            dataset_id: self.dataset_id.clone(),
            publication: self.publication,
            source_revision: descriptor.source_revision.clone(),
        })
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct DatasetTabId {
    pub authority: DatasetAuthority,
    pub tab_generation: NonZeroU64,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct DatasetWorkspaceIdentity {
    pub token: u64,
    pub origin: String,
    pub source_id: String,
    pub dataset_id: CanonicalDatasetId,
    pub publication: PinnedDatasetVersion,
    pub source_revision: String,
}

/// Stable ownership key for an inactive dataset tab. Presentation aliases and open generations
/// are deliberately excluded; a newly published replacement cannot inherit the old tab owner.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct DatasetTabKey {
    pub origin: String,
    pub source_id: String,
    pub dataset_id: CanonicalDatasetId,
    pub publication: PinnedDatasetVersion,
}

impl DatasetWorkspaceIdentity {
    pub fn tab_key(&self) -> DatasetTabKey {
        DatasetTabKey {
            origin: self.origin.clone(),
            source_id: self.source_id.clone(),
            dataset_id: self.dataset_id.clone(),
            publication: self.publication,
        }
    }
}

impl DatasetAuthority {
    pub fn tab_key(&self) -> DatasetTabKey {
        DatasetTabKey {
            origin: self.origin.clone(),
            source_id: self.source_id.clone(),
            dataset_id: self.dataset_id.clone(),
            publication: self.publication,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DatasetCommand {
    ImageLayersLoaded(Vec<LayerChannelSummary>),
    GeometryLoaded {
        voxel_shape: Option<[u32; 3]>,
        voxel_spacing: [f64; 3],
        spatial_units: [Option<String>; 3],
        pyramid_shapes_xyz: Vec<[u32; 3]>,
    },
    TimeAxisLoaded(u32),
    FocusMoved([f64; 3]),
    CrosshairMoved([u32; 3]),
    TimepointSelected(u32),
    PlaneZoomChanged {
        plane: OrthogonalPlane,
        zoom: f64,
    },
    SliceWindowsRestored(HashMap<(u64, u32), [f64; 2]>),
    VolumeRenderingChanged {
        exclusions: HashSet<(u64, u32)>,
        isosurfaces: HashMap<(u64, u32), f32>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WorkspaceCommand {
    pub(crate) workspace: DatasetWorkspaceIdentity,
    pub(crate) command: DatasetCommand,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceDomain {
    Annotation,
    Segmentation,
    Measurement,
    Presentation,
    Render,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DomainCommandIdentity {
    pub workspace: DatasetWorkspaceIdentity,
    pub domain: WorkspaceDomain,
}

#[derive(Default)]
pub struct DatasetCommandBus {
    active: Option<DatasetWorkspaceIdentity>,
}

impl DatasetCommandBus {
    pub fn activate(
        &mut self,
        origin: String,
        source_id: String,
        dataset_id: CanonicalDatasetId,
        publication: PinnedDatasetVersion,
        source_revision: String,
    ) -> DatasetWorkspaceIdentity {
        let identity = DatasetWorkspaceIdentity {
            token: next_workspace_token(),
            origin,
            source_id,
            dataset_id,
            publication,
            source_revision,
        };
        self.active = Some(identity.clone());
        identity
    }

    pub fn active(&self) -> Option<&DatasetWorkspaceIdentity> {
        self.active.as_ref()
    }

    pub fn deactivate(&mut self) {
        self.active = None;
    }

    pub(crate) fn accepts(&self, command: &WorkspaceCommand) -> bool {
        self.active.as_ref() == Some(&command.workspace)
    }

    pub fn domain(&self, domain: WorkspaceDomain) -> Option<DomainCommandIdentity> {
        Some(DomainCommandIdentity {
            workspace: self.active.clone()?,
            domain,
        })
    }

    pub fn accepts_domain(&self, command: &DomainCommandIdentity) -> bool {
        self.active.as_ref() == Some(&command.workspace)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn publication(value: u64) -> PinnedDatasetVersion {
        PinnedDatasetVersion::try_from(newvolim_protocol::DatasetVersion(value)).unwrap()
    }

    fn activate(bus: &mut DatasetCommandBus, id: &str, version: u64) -> DatasetWorkspaceIdentity {
        bus.activate(
            "http://server-a".into(),
            "datasets".into(),
            CanonicalDatasetId::new(format!("ds_{id}")).unwrap(),
            publication(version),
            format!("revision-{version}"),
        )
    }

    #[test]
    fn commands_are_isolated_by_dataset_and_activation_generation() {
        let mut bus = DatasetCommandBus::default();
        let first = activate(&mut bus, "cells", 1);
        let old = WorkspaceCommand {
            workspace: first,
            command: DatasetCommand::TimepointSelected(4),
        };
        assert!(bus.accepts(&old));
        let second = activate(&mut bus, "cells", 1);
        assert_ne!(old.workspace, second);
        assert!(!bus.accepts(&old));
        let other = activate(&mut bus, "embryo", 1);
        assert_ne!(second, other);
        bus.deactivate();
        assert!(!bus.accepts(&WorkspaceCommand {
            workspace: other,
            command: DatasetCommand::TimepointSelected(0),
        }));
    }

    #[test]
    fn cross_domain_commands_share_workspace_identity_but_not_domain() {
        let mut bus = DatasetCommandBus::default();
        activate(&mut bus, "cells", 1);
        let annotation = bus.domain(WorkspaceDomain::Annotation).unwrap();
        let render = bus.domain(WorkspaceDomain::Render).unwrap();
        assert_eq!(annotation.workspace, render.workspace);
        assert_ne!(annotation.domain, render.domain);
        activate(&mut bus, "embryo", 1);
        assert!(!bus.accepts_domain(&annotation));
        assert!(!bus.accepts_domain(&render));
    }

    #[test]
    fn same_presentation_name_cannot_hide_a_new_publication() {
        let mut bus = DatasetCommandBus::default();
        let old = activate(&mut bus, "stable-id", 4);
        let stale = WorkspaceCommand {
            workspace: old,
            command: DatasetCommand::TimepointSelected(0),
        };
        let replacement = activate(&mut bus, "stable-id", 5);
        assert_eq!(replacement.dataset_id, stale.workspace.dataset_id);
        assert_ne!(replacement.publication, stale.workspace.publication);
        assert!(!bus.accepts(&stale));
    }

    #[test]
    fn independent_workspace_owners_receive_distinct_stream_namespaces() {
        let mut first_bus = DatasetCommandBus::default();
        let mut second_bus = DatasetCommandBus::default();
        let first = activate(&mut first_bus, "cells", 1);
        let second = activate(&mut second_bus, "cells", 1);
        assert_ne!(first.token, second.token);
    }

    #[test]
    fn descriptor_proves_the_complete_dataset_authority() {
        let authority = DatasetAuthority {
            origin: "http://server-a".into(),
            source_id: "source-a".into(),
            dataset_id: CanonicalDatasetId::new("ds_cells".into()).unwrap(),
            publication: publication(7),
            source_revision: "revision-7".into(),
        };
        let descriptor = newvolim_protocol::DatasetImageDescriptor {
            source_id: "source-a".into(),
            dataset_id: "ds_cells".into(),
            publication: publication(7),
            source_revision: "revision-7".into(),
            voxel_shape_xyz: [1; 3],
            pyramid_shapes_xyz: vec![[1; 3]],
            voxel_spacing_xyz: [1.0; 3],
            spatial_units_xyz: [None, None, None],
            timepoint_count: 1,
            layers: Vec::new(),
        };
        assert!(authority.matches_descriptor(&descriptor));
        let mut wrong_source = descriptor.clone();
        wrong_source.source_id = "source-b".into();
        assert!(!authority.matches_descriptor(&wrong_source));
        let mut wrong_publication = descriptor;
        wrong_publication.publication = publication(8);
        assert!(!authority.matches_descriptor(&wrong_publication));
    }

    #[test]
    fn only_matching_empty_fingerprint_authority_upgrades_to_descriptor_revision() {
        let provisional = DatasetAuthority {
            origin: "http://server-a".into(),
            source_id: "source-a".into(),
            dataset_id: CanonicalDatasetId::new("ds_cells".into()).unwrap(),
            publication: publication(7),
            source_revision: "dataset-v7;".into(),
        };
        let descriptor = newvolim_protocol::DatasetImageDescriptor {
            source_id: "source-a".into(),
            dataset_id: "ds_cells".into(),
            publication: publication(7),
            source_revision: "dataset-v7;sha256:exact".into(),
            voxel_shape_xyz: [1; 3],
            pyramid_shapes_xyz: vec![[1; 3]],
            voxel_spacing_xyz: [1.0; 3],
            spatial_units_xyz: [None, None, None],
            timepoint_count: 1,
            layers: Vec::new(),
        };
        let exact = provisional
            .exact_authority_from_descriptor(&descriptor)
            .expect("the descriptor completes the provisional authority");
        assert_eq!(exact.origin, provisional.origin);
        assert_eq!(exact.source_revision, descriptor.source_revision);
        assert!(exact.matches_descriptor(&descriptor));

        let mut wrong_source = descriptor.clone();
        wrong_source.source_id = "source-b".into();
        assert!(provisional
            .exact_authority_from_descriptor(&wrong_source)
            .is_none());
        let mut wrong_id = descriptor.clone();
        wrong_id.dataset_id = "ds_other".into();
        assert!(provisional
            .exact_authority_from_descriptor(&wrong_id)
            .is_none());
        let mut wrong_publication = descriptor.clone();
        wrong_publication.publication = publication(8);
        assert!(provisional
            .exact_authority_from_descriptor(&wrong_publication)
            .is_none());

        let non_provisional = DatasetAuthority {
            source_revision: "dataset-v7;different-nonempty-revision".into(),
            ..provisional
        };
        assert!(non_provisional
            .exact_authority_from_descriptor(&descriptor)
            .is_none());
    }
}
