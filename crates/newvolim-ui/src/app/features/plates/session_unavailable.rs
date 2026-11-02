//! Feature-off projection for persisted plate routes.

use crate::app::services::session::Session;
use crate::workspace_route::update_workspace_url;
use crate::workspace_route::WorkspacePage;

impl Session {
    pub(in crate::app) fn show_plates(self) {
        self.route
            .apply(crate::app::RouteCommand::PageOpened(WorkspacePage::Plates));
        update_workspace_url(WorkspacePage::Plates, None, None);
    }

    pub(in crate::app) fn open_plate(self, id: String) {
        self.route
            .apply(crate::app::RouteCommand::PageOpened(WorkspacePage::Plates));
        update_workspace_url(WorkspacePage::Plates, Some(&id), None);
    }

    pub(in crate::app) fn move_plate_well(self, _: i32, _: i32) {}
}
