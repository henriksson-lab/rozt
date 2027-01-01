//! Browser-route lifecycle owner.
//! Kept in core because every workspace consumes it.

use crate::workspace_route::{WorkspacePage, WorkspaceRoute};
use leptos::prelude::*;

#[derive(Clone, Copy)]
pub(in crate::app) struct RouteStore {
    pub(in crate::app) page: ReadSignal<WorkspacePage>,
    write_page: WriteSignal<WorkspacePage>,
}
pub(in crate::app) enum RouteCommand {
    PageOpened(WorkspacePage),
    Restored(WorkspaceRoute),
}

impl RouteStore {
    pub fn new(route: WorkspaceRoute) -> Self {
        let (page, write_page) = signal(route.page);
        Self { page, write_page }
    }
    pub(in crate::app) fn apply(self, command: RouteCommand) {
        match command {
            RouteCommand::PageOpened(page) => self.write_page.set(page),
            RouteCommand::Restored(route) => self.write_page.set(route.page),
        }
    }
    pub fn restore(self, route: WorkspaceRoute) {
        self.apply(RouteCommand::Restored(route));
    }
}
