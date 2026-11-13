//! Surface-paint transport shares workspace admission with all proofreading edits.
use super::{post_route, ProofreadController, ProofreadEditFailure};
use leptos::task::spawn_local;
impl ProofreadController {
    pub(in crate::app) fn paint_surface(
        self,
        label: String,
        request: newvolim_protocol::LabelSurfacePaintRequest,
        done: impl FnOnce(Result<newvolim_protocol::LabelPaintResponse, ProofreadEditFailure>) + 'static,
    ) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let path = newvolim_api_contracts::endpoints::DatasetLabelPath {
            dataset: context.dataset().to_owned(),
            label,
        };
        let route = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::LabelsSurfacePaint,
        >(context.origin(), &path, &newvolim_protocol::NoParameters {});
        spawn_local(async move {
            let result = match route {
                Ok(route) => post_route(&route, &request)
                    .await
                    .map_err(ProofreadEditFailure::from_request),
                Err(e) => Err(ProofreadEditFailure::Contract(e)),
            };
            if context.accepts() {
                done(result);
            }
        });
    }
    pub(in crate::app) fn create_paint_layer(
        self,
        name: String,
        done: impl FnOnce(Result<newvolim_protocol::LabelSummary, ProofreadEditFailure>) + 'static,
    ) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let route = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::LabelsCreate,
        >(
            context.origin(),
            &newvolim_api_contracts::endpoints::DatasetPath {
                dataset: context.dataset().to_owned(),
            },
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let result = match route {
                Ok(route) => {
                    post_route(&route, &newvolim_protocol::LabelLayerCreateRequest { name })
                        .await
                        .map_err(ProofreadEditFailure::from_request)
                }
                Err(e) => Err(ProofreadEditFailure::Contract(e)),
            };
            if context.accepts() {
                done(result);
            }
        });
    }
}
