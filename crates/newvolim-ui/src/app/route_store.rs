//! Browser-route lifecycle owner.

use crate::workspace_route::{WorkspacePage, WorkspaceRoute};
use leptos::prelude::*;

#[derive(Clone, Copy)]
pub(super) struct RouteStore {
    pub(super) page: ReadSignal<WorkspacePage>,
    write_page: WriteSignal<WorkspacePage>,
    pub(super) current: ReadSignal<WorkspaceRoute>,
    write_current: WriteSignal<WorkspaceRoute>,
}
pub(super) enum RouteCommand {
    PageOpened(WorkspacePage),
    RouteSynchronized(WorkspaceRoute),
    Restored(WorkspaceRoute),
}

impl RouteStore {
    pub fn new(route: WorkspaceRoute) -> Self {
        let (page, write_page) = signal(route.page);
        let (current, write_current) = signal(route);
        Self {
            page,
            write_page,
            current,
            write_current,
        }
    }
    pub(super) fn apply(self, command: RouteCommand) {
        match command {
            RouteCommand::PageOpened(page) => self.write_page.set(page),
            RouteCommand::RouteSynchronized(route) => self.write_current.set(route),
            RouteCommand::Restored(route) => {
                self.write_page.set(route.page);
                self.write_current.set(route);
            }
        }
    }
    pub fn restore(self, route: WorkspaceRoute) {
        self.apply(RouteCommand::Restored(route));
    }
}
