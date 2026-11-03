//! Measurement request lifecycles admitted against the active workspace.
//! Part of the analysis and measurement feature boundary.

use super::requests::WorkspaceRequestController;
use super::resources::MeasurementContextAuthority;
use crate::app::services::http_client::get_route;
use crate::app::services::measurement_store::LineProfileView;
use leptos::task::spawn_local;
use newvolim_protocol::OrthogonalPlane as Plane;

#[derive(Clone, Copy)]
pub(in crate::app) struct MeasurementRequestController {
    contexts: MeasurementContextAuthority,
    requests: WorkspaceRequestController,
}

impl MeasurementRequestController {
    pub(in crate::app) fn new(
        contexts: MeasurementContextAuthority,
        requests: WorkspaceRequestController,
    ) -> Self {
        Self { contexts, requests }
    }

    pub(in crate::app) fn line_profile(
        self,
        plane: Plane,
        line: [[f64; 2]; 2],
        level: u32,
        cut: f64,
        channels: Vec<u32>,
    ) {
        let context_stores = self.contexts.capture();
        let measurements = context_stores.measurements();
        if channels.is_empty() {
            measurements.apply(
                crate::app::services::measurement_store::MeasurementCommand::Profile(
                    crate::app::services::measurement_store::ProfileTransition::Open(
                        LineProfileView {
                            plane,
                            line,
                            level,
                            response: None,
                            loading: false,
                            error: Some("No enabled image channels to sample".into()),
                        },
                    ),
                ),
            );
            return;
        }
        let Some(context) = self.requests.context() else {
            return;
        };
        let generation = measurements.profile_generation().wrapping_add(1);
        measurements.apply(
            crate::app::services::measurement_store::MeasurementCommand::Profile(
                crate::app::services::measurement_store::ProfileTransition::RequestStarted {
                    generation,
                    view: LineProfileView {
                        plane,
                        line,
                        level,
                        response: None,
                        loading: true,
                        error: None,
                    },
                },
            ),
        );
        let path = newvolim_api_contracts::endpoints::DatasetPlanePath {
            dataset: context.dataset().to_owned(),
            plane: plane.route_token().into(),
        };
        let query = newvolim_api_contracts::endpoints::PlaneProfileQuery {
            level,
            u0: line[0][0],
            v0: line[0][1],
            u1: line[1][0],
            v1: line[1][1],
            cut,
            channels: channels
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(","),
        };
        spawn_local(async move {
            let result = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::DatasetPlaneProfile,
            >(context.origin(), &path, &query)
            {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            if !context.accepts() || measurements.profile_generation() != generation {
                return;
            }
            measurements.apply(
                crate::app::services::measurement_store::MeasurementCommand::Profile(
                    crate::app::services::measurement_store::ProfileTransition::RequestFinished {
                        generation,
                        result: result.map_err(|message| message.to_string()),
                    },
                ),
            );
        });
    }
}
