//! Dataset-workspace identity and typed command boundary.

use newvolim_protocol::{DatasetId, OrthogonalPlane, PinnedDatasetVersion};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct DatasetWorkspaceIdentity {
    pub token: u64,
    pub dataset_id: DatasetId,
    pub publication: PinnedDatasetVersion,
    pub source_revision: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DatasetCommand {
    SetFocus([f64; 3]),
    SetCrosshair([u32; 3]),
    SetTimepoint(u32),
    SetPlaneZoom { plane: OrthogonalPlane, zoom: f64 },
    InvalidateTiles,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceCommand {
    pub workspace: DatasetWorkspaceIdentity,
    pub command: DatasetCommand,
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
        dataset_id: DatasetId,
        publication: PinnedDatasetVersion,
        source_revision: String,
    ) -> DatasetWorkspaceIdentity {
        self.next_token = self.next_token.wrapping_add(1).max(1);
        let identity = DatasetWorkspaceIdentity {
            token: self.next_token,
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

    /// Replace the provisional catalog fingerprint with the source revision returned by image
    /// metadata.  The publication identity must still match, so a late response from a replaced
    /// dataset cannot silently retarget the workspace.
    pub fn rebind_source_revision(
        &mut self,
        dataset_id: &DatasetId,
        publication: PinnedDatasetVersion,
        source_revision: String,
    ) -> Option<DatasetWorkspaceIdentity> {
        let active = self.active.as_mut()?;
        if &active.dataset_id != dataset_id || active.publication != publication {
            return None;
        }
        active.source_revision = source_revision;
        Some(active.clone())
    }

    pub fn accepts(&self, command: &WorkspaceCommand) -> bool {
        self.active.as_ref() == Some(&command.workspace)
    }

    pub fn command(&self, command: DatasetCommand) -> Option<WorkspaceCommand> {
        Some(WorkspaceCommand {
            workspace: self.active.clone()?,
            command,
        })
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
            DatasetId(id.into()),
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
            command: DatasetCommand::SetTimepoint(4),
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
            command: DatasetCommand::InvalidateTiles,
        }));
    }

    #[test]
    fn bus_cannot_emit_an_unscoped_command() {
        let bus = DatasetCommandBus::default();
        assert!(bus.command(DatasetCommand::InvalidateTiles).is_none());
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
            command: DatasetCommand::InvalidateTiles,
        };
        let replacement = activate(&mut bus, "stable-id", 5);
        assert_eq!(replacement.dataset_id, stale.workspace.dataset_id);
        assert_ne!(replacement.publication, stale.workspace.publication);
        assert!(!bus.accepts(&stale));
    }

    #[test]
    fn source_revision_rebind_requires_the_same_published_dataset() {
        let mut bus = DatasetCommandBus::default();
        let original = activate(&mut bus, "cells", 7);
        assert!(bus
            .rebind_source_revision(
                &original.dataset_id,
                original.publication,
                "array-r2".into(),
            )
            .is_some());
        assert!(bus
            .rebind_source_revision(
                &DatasetId("other".into()),
                original.publication,
                "bad".into()
            )
            .is_none());
    }
}
