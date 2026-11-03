//! Measurement-gate request lifecycle and gate-state transitions.
//! Part of the analysis and measurement feature boundary.

use super::requests::WorkspaceRequestController;
use super::resources::MeasurementContextAuthority;
use crate::app::services::http_client::post_route_abortable;
use crate::app::services::measurement_store::{GateTransition, MeasurementCommand};
use crate::measurement_gate::GatePlotSpec;
use crate::measurement_gate::MeasurementLut;
use leptos::prelude::GetUntracked;
use leptos::task::spawn_local;
use newvolim_protocol::{GatePlotKind, GatePlotRequest};

/// Owns gate editing and its latest-request-wins lifecycle.
///
/// Pane selection and feature visibility remain Session orchestration; plot requests and gate
/// transitions need only the measurement store plus workspace request authority.
#[derive(Clone, Copy)]
pub(in crate::app) struct GateController {
    requests: WorkspaceRequestController,
    contexts: MeasurementContextAuthority,
}

impl GateController {
    pub(in crate::app) fn new(
        requests: WorkspaceRequestController,
        contexts: MeasurementContextAuthority,
    ) -> Self {
        Self { requests, contexts }
    }

    pub(in crate::app) fn request_plot(self) {
        let store = self.contexts.capture().measurements();
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let Some(editor) = store.gate_editor().get_untracked() else {
            return;
        };
        let generation = store.gate_generation().wrapping_add(1);
        let controller = match web_sys::AbortController::new() {
            Ok(controller) => controller,
            Err(_) => return,
        };
        store.apply(MeasurementCommand::Gate(GateTransition::RequestStarted {
            generation,
            abort: Some(controller.clone()),
        }));
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::ObjectGatePlot,
        >(
            &identity.origin,
            &newvolim_api_contracts::endpoints::DatasetObjectsPath {
                dataset: identity.route_name.clone(),
                objects: editor.object_name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        );
        let (kind, x, y, color) = match editor.plot {
            GatePlotSpec::Histogram { x } => (GatePlotKind::Histogram, x, None, None),
            GatePlotSpec::Scatter { x, y, color } => (GatePlotKind::Scatter, x, Some(y), color),
        };
        let request = GatePlotRequest {
            kind,
            x,
            y,
            color,
            x_range: None,
            bins: 64,
            gate: editor.gate,
        };
        spawn_local(async move {
            let result = match target {
                Ok(target) => post_route_abortable(&target, &request, &controller.signal()).await,
                Err(error) => Err(error.into()),
            };
            if !self.requests.accepts(&identity) || store.gate_generation() != generation {
                return;
            }
            store.apply(MeasurementCommand::Gate(GateTransition::RequestFinished {
                generation,
                result: result.map_err(|message| message.to_string()),
            }));
        });
    }

    pub(in crate::app) fn schedule_plot(self) {
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let store = self.contexts.capture().measurements();
        let generation = store.gate_generation().wrapping_add(1);
        store.apply(MeasurementCommand::Gate(GateTransition::RequestScheduled(
            generation,
        )));
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(100).await;
            if self.requests.accepts(&identity) && store.gate_generation() == generation {
                self.request_plot();
            }
        });
    }

    pub(in crate::app) fn set_kind(self, kind: GatePlotKind) {
        self.contexts
            .capture()
            .measurements()
            .apply(MeasurementCommand::Gate(GateTransition::KindSelected(kind)));
        self.request_plot();
    }

    pub(in crate::app) fn set_axis(self, axis: usize, column: String) {
        self.contexts
            .capture()
            .measurements()
            .apply(MeasurementCommand::Gate(GateTransition::AxisSelected {
                axis,
                column,
            }));
        self.request_plot();
    }

    pub(in crate::app) fn set_color(self, column: String) {
        self.contexts
            .capture()
            .measurements()
            .apply(MeasurementCommand::Gate(GateTransition::ColorSelected(
                (!column.is_empty()).then_some(column),
            )));
        self.request_plot();
    }

    pub(in crate::app) fn set_lut(self, lut: MeasurementLut) {
        self.contexts
            .capture()
            .measurements()
            .apply(MeasurementCommand::Gate(GateTransition::LutSelected(lut)));
    }

    pub(in crate::app) fn set_range(self, endpoint: usize, value: f64, additive: bool) {
        self.contexts
            .capture()
            .measurements()
            .apply(MeasurementCommand::Gate(GateTransition::RangeSet {
                endpoint,
                value,
                additive,
            }));
        self.schedule_plot();
    }

    pub(in crate::app) fn set_polygon(self, vertices: Vec<[f64; 2]>, additive: bool) {
        self.contexts
            .capture()
            .measurements()
            .apply(MeasurementCommand::Gate(GateTransition::PolygonSet {
                vertices,
                additive,
            }));
        self.schedule_plot();
    }

    pub(in crate::app) fn remove_clause(self, index: usize) {
        self.contexts
            .capture()
            .measurements()
            .apply(MeasurementCommand::Gate(GateTransition::ClauseRemoved(
                index,
            )));
        self.schedule_plot();
    }
}
