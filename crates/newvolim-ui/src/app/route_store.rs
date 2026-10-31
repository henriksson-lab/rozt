//! Browser-route lifecycle owner.

use crate::workspace_route::{WorkspacePage, WorkspaceRoute};
use leptos::prelude::*;

#[derive(Clone, Copy)]
pub(super) struct RouteStore {
    pub page: RwSignal<WorkspacePage>,
    pub current: RwSignal<WorkspaceRoute>,
}

impl RouteStore {
    pub fn new(route: WorkspaceRoute) -> Self {
        Self {
            page: RwSignal::new(route.page),
            current: RwSignal::new(route),
        }
    }

    pub fn restore(self, route: WorkspaceRoute) {
        self.page.set(route.page);
        self.current.set(route);
    }
}
