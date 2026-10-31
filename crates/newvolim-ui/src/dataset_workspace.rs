//! Dataset-workspace identity and typed command boundary.

use newvolim_protocol::{
    CanonicalDatasetId, LayerChannelSummary, OrthogonalPlane, PinnedDatasetVersion,
};
use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU64,
};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct DatasetAuthority {
    pub origin: String,
    pub dataset_id: CanonicalDatasetId,
    pub publication: PinnedDatasetVersion,
    pub source_revision: String,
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
    pub dataset_id: CanonicalDatasetId,
    pub publication: PinnedDatasetVersion,
    pub source_revision: String,
}

/// Stable ownership key for an inactive dataset tab. Presentation aliases and open generations
/// are deliberately excluded; a newly published replacement cannot inherit the old tab owner.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct DatasetTabKey {
    pub origin: String,
    pub dataset_id: CanonicalDatasetId,
    pub publication: PinnedDatasetVersion,
}

impl DatasetWorkspaceIdentity {
    pub fn tab_key(&self) -> DatasetTabKey {
        DatasetTabKey {
            origin: self.origin.clone(),
            dataset_id: self.dataset_id.clone(),
            publication: self.publication,
        }
    }
}

impl DatasetAuthority {
    pub fn tab_key(&self) -> DatasetTabKey {
        DatasetTabKey {
            origin: self.origin.clone(),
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
    SliceWindowsRestored(HashMap<(u64, usize), [f64; 2]>),
    VolumeRenderingChanged {
        exclusions: HashSet<(u64, usize)>,
        isosurfaces: HashMap<(u64, usize), f32>,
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
    next_token: u64,
    active: Option<DatasetWorkspaceIdentity>,
}

impl DatasetCommandBus {
    pub fn activate(
        &mut self,
        origin: String,
        dataset_id: CanonicalDatasetId,
        publication: PinnedDatasetVersion,
        source_revision: String,
    ) -> DatasetWorkspaceIdentity {
        self.next_token = self.next_token.wrapping_add(1).max(1);
        let identity = DatasetWorkspaceIdentity {
            token: self.next_token,
            origin,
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
        self.next_token = self.next_token.wrapping_add(1).max(1);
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
}
