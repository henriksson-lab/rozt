//! Feature-off projection for persisted analysis routes.

use crate::app::services::session::Session;
use crate::workspace_route::update_workspace_url;
use crate::workspace_route::WorkspacePage;

impl Session {
    pub(in crate::app) fn show_analysis(self) {
        self.route.apply(crate::app::RouteCommand::PageOpened(
            WorkspacePage::Analysis,
        ));
        update_workspace_url(WorkspacePage::Analysis, None, None);
    }

    pub(in crate::app) fn open_collection(self, id: String) {
        self.route.apply(crate::app::RouteCommand::PageOpened(
            WorkspacePage::Analysis,
        ));
        update_workspace_url(WorkspacePage::Analysis, Some(&id), None);
    }
}
