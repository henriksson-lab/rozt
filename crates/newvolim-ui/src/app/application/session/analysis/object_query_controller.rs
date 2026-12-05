//! Generation-guarded measurement-object plane queries.
//! Part of the analysis and measurement feature boundary.

use super::requests::WorkspaceRequestController;
use super::resources::MeasurementContextAuthority;
use super::shell_controller::SessionShellController;
use crate::app::services::feature_store::{FeatureCommand, LayerId, ObjectCommand};
use crate::app::services::http_client::get_route;
use crate::app::services::measurement_store::MeasurementCommand;
use crate::measurement_gate::ObjectDisplayMode;
use leptos::prelude::GetUntracked;
use leptos::task::spawn_local;
use newvolim_protocol::OrthogonalPlane as Plane;
use std::collections::HashSet;

#[derive(Clone, Copy)]
pub(in crate::app) struct ObjectQueryController {
    contexts: MeasurementContextAuthority,
    requests: WorkspaceRequestController,
    shell: SessionShellController,
}

impl ObjectQueryController {
    pub(in crate::app) fn new(
        contexts: MeasurementContextAuthority,
        requests: WorkspaceRequestController,
        shell: SessionShellController,
    ) -> Self {
        Self {
            contexts,
            requests,
            shell,
        }
    }

    pub(in crate::app) fn load(
        self,
        name: String,
        bounds: [f64; 6],
        delay_ms: u32,
        plane: Plane,
        tracking_filter: Option<(usize, HashSet<u64>)>,
        dispatch: impl Fn(FeatureCommand) + 'static,
    ) {
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let context_stores = self.contexts.capture();
        let store = context_stores.measurements();
        let features = context_stores.features();
        let Some(layer) = store
            .object_layers()
            .get_untracked()
            .into_iter()
            .find(|layer| layer.visible && layer.summary.name == name)
        else {
            return;
        };
        let generation_key = format!("{name}#{}", plane.route_token());
        let generation = store
            .object_query_generations()
            .get(&generation_key)
            .copied()
            .unwrap_or(0)
            .wrapping_add(1);
        store.apply(MeasurementCommand::ObjectQueryStarted {
            key: generation_key.clone(),
            generation,
        });
        let mut gate = (layer.display_mode == ObjectDisplayMode::Gated)
            .then(|| store.gate_editor().get_untracked())
            .flatten()
            .filter(|editor| editor.object_name == name)
            .map(|editor| editor.gate);
        for clause in layer.gene_category_clause().into_iter().chain(layer.marker_category_clause()) {
            gate.get_or_insert_with(Default::default).all.push(clause);
        }
        let target = match crate::transport::annotations::objects_target(
            &identity.origin,
            &identity.route_name,
            &name,
            bounds,
            layer.display_mode == ObjectDisplayMode::Toggled,
            gate.as_ref(),
            layer.summary.columns.iter().any(|column| column.supports_categories()),
            layer
                .summary
                .timepoints
                .map(|_| context_stores.workspace().timepoint.get_untracked()),
        ) {
            Ok(target) => target,
            Err(error) => return self.shell.fail(error.to_string()),
        };
        spawn_local(async move {
            if delay_ms > 0 {
                gloo_timers::future::TimeoutFuture::new(delay_ms).await;
            }
            let current = || {
                self.requests.accepts(&identity)
                    && store
                        .object_query_generations()
                        .get(&generation_key)
                        .copied()
                        == Some(generation)
            };
            if !current() {
                return;
            }
            match get_route(&target).await {
                Ok(mut result) if current() => {
                    if let Some((index, ids)) = tracking_filter {
                        result.points.retain(|point| {
                            point
                                .values
                                .get(index)
                                .copied()
                                .flatten()
                                .is_some_and(|value| ids.contains(&(value as u64)))
                        });
                    }
                    if features.trail_settings().get_untracked().selected_only {
                        result.total = u64::try_from(result.points.len()).unwrap_or(u64::MAX);
                    }
                    dispatch(FeatureCommand::Object(ObjectCommand::SetPlaneData {
                        layer: LayerId::new(name),
                        plane,
                        points: result.points,
                        total: usize::try_from(result.total).unwrap_or(usize::MAX),
                        too_dense: result.too_dense,
                        decimated: result.decimated,
                    }));
                }
                Ok(_) => {}
                Err(error) if current() => self.shell.fail(format!("objects {name}: {error}")),
                Err(_) => {}
            }
        });
    }
}
