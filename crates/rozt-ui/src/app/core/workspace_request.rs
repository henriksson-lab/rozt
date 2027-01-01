//! Immutable authority proof carried by asynchronous workspace requests.

use crate::dataset_workspace::{DatasetTabId, DatasetWorkspaceIdentity};
use crate::lifecycle::CancellationToken;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::app) struct WorkspaceRequestIdentity {
    pub(in crate::app) connection_generation: u64,
    pub(in crate::app) origin: String,
    pub(in crate::app) route_name: String,
    pub(in crate::app) workspace: DatasetWorkspaceIdentity,
    pub(in crate::app) tab_id: DatasetTabId,
    pub(in crate::app) owner_token: CancellationToken,
}
