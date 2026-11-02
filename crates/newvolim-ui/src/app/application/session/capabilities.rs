//! Typed feature actions composed by the browser session.
//!
//! Analysis and plate workflows are addressed explicitly through their action owners. Optional
//! workflows expose enabled/unavailable action ports instead of installing feature-dependent
//! behavior on `Session`. This avoids a `Deref` proxy that could silently turn the session
//! composition root into a broad capability service locator.

use crate::app::application::session::requests::SessionRequestAuthority;
use crate::app::application::session::shell_controller::SessionShellController;
use crate::app::core::route_store::{RouteCommand, RouteStore};
use crate::app::services::analysis_store::AnalysisDomainStore;
use crate::app::services::plate_store::PlateDomainStore;
use crate::workspace_route::{update_workspace_url, WorkspacePage};
use leptos::prelude::ReadSignal;

mod analysis;
mod plates;
mod sam;
mod tracking;

pub(in crate::app) use sam::SamActions;
pub(in crate::app) use tracking::TrackingActions;

#[derive(Clone, Copy)]
pub(in crate::app) struct AnalysisController {
    route: RouteStore,
    store: AnalysisDomainStore,
    origin: ReadSignal<String>,
    requests: SessionRequestAuthority,
    shell: SessionShellController,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct PlateController {
    route: RouteStore,
    store: PlateDomainStore,
    origin: ReadSignal<String>,
    requests: SessionRequestAuthority,
    install_plates: leptos::prelude::Callback<Vec<newvolim_protocol::PlateListEntry>>,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct AnalysisActions {
    analysis: AnalysisController,
}

impl AnalysisActions {
    pub(in crate::app) fn new(
        route: RouteStore,
        store: AnalysisDomainStore,
        origin: ReadSignal<String>,
        requests: SessionRequestAuthority,
        shell: SessionShellController,
    ) -> Self {
        Self {
            analysis: AnalysisController {
                route,
                store,
                origin,
                requests,
                shell,
            },
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct PlateActions {
    plates: PlateController,
}

impl PlateActions {
    pub(in crate::app) fn new(
        route: RouteStore,
        store: PlateDomainStore,
        origin: ReadSignal<String>,
        requests: SessionRequestAuthority,
        install_plates: leptos::prelude::Callback<Vec<newvolim_protocol::PlateListEntry>>,
    ) -> Self {
        Self {
            plates: PlateController {
                route,
                store,
                origin,
                requests,
                install_plates,
            },
        }
    }
}
