//! Authority-bound controller for per-well measurement statistics.
//! Part of the analysis and measurement feature boundary.

use super::identity_store::SessionIdentityStore;
use super::requests::SessionRequestAuthority;
use crate::app::core::browser_error::js_error;
use crate::app::core::request_authority::{RequestAuthority, RequestTicket};
use crate::app::services::http_client::{get_route_abortable, post_route_abortable};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{
    GateDefinition, GatePlotKind, GatePlotRequest, GatePlotResponse, PlateDetail,
};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, Eq, PartialEq)]
struct PlateStatisticCatalogKey {
    origin: String,
    connection_generation: u64,
    plate_id: String,
    sources: Vec<(String, String, String)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PlateStatisticPlotKey {
    catalog: PlateStatisticCatalogKey,
    column: String,
    x_range: Option<[u64; 2]>,
}

pub(in crate::app) enum PlateStatisticsCommand {
    Activate,
    SelectColumn(String),
    Suspend,
    Retire,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct PlateStatisticsController {
    identity: SessionIdentityStore,
    session_requests: SessionRequestAuthority,
    plate_id: StoredValue<String>,
    sources: StoredValue<Vec<(String, String, String)>, LocalStorage>,
    well_count: usize,
    catalog_authority: RequestAuthority<PlateStatisticCatalogKey>,
    plot_authority: RequestAuthority<PlateStatisticPlotKey>,
    columns: RwSignal<Vec<String>>,
    column: RwSignal<String>,
    ranges: RwSignal<HashMap<String, [f64; 2]>>,
    plots: RwSignal<HashMap<String, GatePlotResponse>>,
    loading: RwSignal<bool>,
    catalog_loading: RwSignal<bool>,
    error: RwSignal<Option<String>>,
}

impl PlateStatisticsController {
    pub(in crate::app) fn new(
        identity: SessionIdentityStore,
        session_requests: SessionRequestAuthority,
        plate: &PlateDetail,
    ) -> Self {
        let sources = plate
            .wells
            .iter()
            .flat_map(|well| {
                well.fields.iter().flat_map(|field| {
                    field.tracking.iter().map(|tracking| {
                        (
                            plate_well_key(&well.row, &well.column),
                            tracking.dataset.clone(),
                            tracking.objects.clone(),
                        )
                    })
                })
            })
            .collect::<Vec<_>>();
        let well_count = sources
            .iter()
            .map(|(well, _, _)| well)
            .collect::<HashSet<_>>()
            .len();
        Self {
            identity,
            session_requests,
            plate_id: StoredValue::new(plate.id.clone()),
            sources: StoredValue::new_local(sources),
            well_count,
            catalog_authority: RequestAuthority::new(),
            plot_authority: RequestAuthority::new(),
            columns: RwSignal::new(Vec::new()),
            column: RwSignal::new(String::new()),
            ranges: RwSignal::new(HashMap::new()),
            plots: RwSignal::new(HashMap::new()),
            loading: RwSignal::new(false),
            catalog_loading: RwSignal::new(false),
            error: RwSignal::new(None),
        }
    }

    pub(in crate::app) fn columns(self) -> ReadSignal<Vec<String>> {
        self.columns.read_only()
    }

    pub(in crate::app) fn column(self) -> ReadSignal<String> {
        self.column.read_only()
    }

    pub(in crate::app) fn plots(self) -> ReadSignal<HashMap<String, GatePlotResponse>> {
        self.plots.read_only()
    }

    pub(in crate::app) fn loading(self) -> ReadSignal<bool> {
        self.loading.read_only()
    }

    pub(in crate::app) fn catalog_loading(self) -> ReadSignal<bool> {
        self.catalog_loading.read_only()
    }

    pub(in crate::app) fn error(self) -> ReadSignal<Option<String>> {
        self.error.read_only()
    }

    pub(in crate::app) fn well_count(self) -> usize {
        self.well_count
    }

    pub(in crate::app) fn dispatch(self, command: PlateStatisticsCommand) {
        match command {
            PlateStatisticsCommand::Activate => self.activate(),
            PlateStatisticsCommand::SelectColumn(column) => {
                self.column.set(column.clone());
                self.load_plots(column);
            }
            PlateStatisticsCommand::Suspend => self.suspend(),
            PlateStatisticsCommand::Retire => {
                self.suspend();
                self.columns.set(Vec::new());
                self.column.set(String::new());
                self.ranges.set(HashMap::new());
                self.plots.set(HashMap::new());
            }
        }
    }

    fn activate(self) {
        if self.catalog_loading.get_untracked() {
            return;
        }
        if self.columns.get_untracked().is_empty() {
            self.load_catalog();
            return;
        }
        let column = self.column.get_untracked();
        if !column.is_empty() {
            self.load_plots(column);
        }
    }

    fn load_catalog(self) {
        let sources = self.sources.get_value();
        if sources.is_empty() {
            self.error
                .set(Some("This plate has no object measurements.".into()));
            return;
        }
        self.catalog_loading.set(true);
        self.error.set(None);
        let origin = self.identity.origin().get_untracked();
        let connection_generation = self.session_requests.connection_generation();
        let key = PlateStatisticCatalogKey {
            origin: origin.clone(),
            connection_generation,
            plate_id: self.plate_id.get_value(),
            sources: sources.clone(),
        };
        let ticket = match self.catalog_authority.issue(key) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.catalog_loading.set(false);
                self.error.set(Some(js_error(error)));
                return;
            }
        };
        spawn_local(async move {
            let mut common: Option<HashMap<String, [f64; 2]>> = None;
            let mut failures = 0usize;
            for (_, dataset, objects) in &sources {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::DatasetFeatures,
                >(
                    &origin,
                    &newvolim_api_contracts::endpoints::DatasetPath {
                        dataset: dataset.clone(),
                    },
                    &newvolim_protocol::NoParameters {},
                );
                let Ok(manifest) = (match target {
                    Ok(target) => get_route_abortable(&target, ticket.signal()).await,
                    Err(error) => Err(error.into()),
                }) else {
                    failures += 1;
                    continue;
                };
                if !self.accepts_catalog(connection_generation, &origin, &ticket) {
                    return;
                }
                let current = manifest
                    .objects
                    .into_iter()
                    .find(|summary| summary.name == *objects)
                    .map(|summary| {
                        summary
                            .columns
                            .into_iter()
                            .filter_map(|column| {
                                column.numeric.then_some((column.name, column.range?))
                            })
                            .collect::<HashMap<_, _>>()
                    })
                    .unwrap_or_default();
                if let Some(common) = &mut common {
                    common.retain(|name, range| {
                        let Some(next) = current.get(name) else {
                            return false;
                        };
                        range[0] = range[0].min(next[0]);
                        range[1] = range[1].max(next[1]);
                        true
                    });
                } else {
                    common = Some(current);
                }
            }
            if !self.accepts_catalog(connection_generation, &origin, &ticket) {
                return;
            }
            self.catalog_authority.finish(&ticket);
            let ranges = common.unwrap_or_default();
            let mut columns = ranges.keys().cloned().collect::<Vec<_>>();
            columns.sort();
            let preferred = columns
                .iter()
                .find(|name| {
                    let name = name.to_ascii_lowercase();
                    (name.contains("fluor") || name.contains("intensity") || name.contains("mean"))
                        && !matches!(name.as_str(), "x" | "y" | "z")
                })
                .cloned()
                .or_else(|| columns.first().cloned());
            self.ranges.set(ranges);
            self.columns.set(columns);
            self.catalog_loading.set(false);
            if let Some(column) = preferred {
                self.column.set(column.clone());
                self.load_plots(column);
            } else {
                self.error
                    .set(Some("The wells have no numeric property in common.".into()));
            }
            if failures > 0 {
                self.error.set(Some(format!(
                    "Could not read measurements from {failures} wells."
                )));
            }
        });
    }

    fn load_plots(self, column: String) {
        if column.is_empty() {
            return;
        }
        let x_range = self.ranges.get_untracked().get(&column).copied();
        self.plots.set(HashMap::new());
        self.loading.set(true);
        self.error.set(None);
        let origin = self.identity.origin().get_untracked();
        let connection_generation = self.session_requests.connection_generation();
        let sources = self.sources.get_value();
        let catalog = PlateStatisticCatalogKey {
            origin: origin.clone(),
            connection_generation,
            plate_id: self.plate_id.get_value(),
            sources: sources.clone(),
        };
        let key = PlateStatisticPlotKey {
            catalog,
            column: column.clone(),
            x_range: x_range.map(|range| range.map(f64::to_bits)),
        };
        let ticket = match self.plot_authority.issue(key) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.loading.set(false);
                self.error.set(Some(js_error(error)));
                return;
            }
        };
        spawn_local(async move {
            let mut failures = 0usize;
            for (well, dataset, objects) in &sources {
                let request = GatePlotRequest {
                    kind: GatePlotKind::Histogram,
                    x: column.clone(),
                    y: None,
                    color: None,
                    x_range,
                    bins: 48,
                    gate: GateDefinition::default(),
                };
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::ObjectGatePlot,
                >(
                    &origin,
                    &newvolim_api_contracts::endpoints::DatasetObjectsPath {
                        dataset: dataset.clone(),
                        objects: objects.clone(),
                    },
                    &newvolim_protocol::NoParameters {},
                );
                match match target {
                    Ok(target) => post_route_abortable(&target, &request, ticket.signal()).await,
                    Err(error) => Err(error.into()),
                } {
                    Ok(plot) if self.accepts_plot(connection_generation, &origin, &ticket) => {
                        self.plots.update(|plots| {
                            plots.insert(well.clone(), plot);
                        });
                    }
                    Ok(_) => return,
                    Err(_) if self.accepts_plot(connection_generation, &origin, &ticket) => {
                        failures += 1
                    }
                    Err(_) => return,
                }
            }
            if self.accepts_plot(connection_generation, &origin, &ticket) {
                self.plot_authority.finish(&ticket);
                self.loading.set(false);
                if failures > 0 {
                    self.error.set(Some(format!(
                        "{failures} well{} did not contain this property.",
                        if failures == 1 { "" } else { "s" }
                    )));
                }
            }
        });
    }

    fn accepts_catalog(
        self,
        connection: u64,
        origin: &str,
        ticket: &RequestTicket<PlateStatisticCatalogKey>,
    ) -> bool {
        self.session_requests.accepts_connection(connection)
            && self.identity.origin().get_untracked() == origin
            && self.catalog_authority.accepts(ticket)
    }

    fn accepts_plot(
        self,
        connection: u64,
        origin: &str,
        ticket: &RequestTicket<PlateStatisticPlotKey>,
    ) -> bool {
        self.session_requests.accepts_connection(connection)
            && self.identity.origin().get_untracked() == origin
            && self.plot_authority.accepts(ticket)
    }

    fn suspend(self) {
        self.catalog_authority.retire();
        self.plot_authority.retire();
        self.loading.set(false);
        self.catalog_loading.set(false);
    }
}

fn plate_well_key(row: &str, column: &str) -> String {
    format!("{row}\u{1f}{column}")
}
