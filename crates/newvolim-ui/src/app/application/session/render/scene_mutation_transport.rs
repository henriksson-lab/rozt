use crate::app::services::http_client::{delete_route, post_route, put_route};
use crate::scene_requests::SceneMutation;
use newvolim_protocol::{ChannelEdit, LayerChannelSummary, LayerVisibility};

/// Typed wire adapter for ordered image-display mutations. It owns no Session or render state.
pub(super) struct SceneMutationTransport;

impl SceneMutationTransport {
    pub(super) async fn send(
        origin: &str,
        dataset: &str,
        mutation: &SceneMutation,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        let empty = newvolim_protocol::NoParameters {};
        let dataset_path = newvolim_api_contracts::endpoints::DatasetPath {
            dataset: dataset.to_owned(),
        };
        match mutation {
            SceneMutation::Channel(edit) => {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::DisplayChannelEdit,
                >(origin, &dataset_path, &empty)?;
                post_route(&target, edit)
                    .await
                    .map_err(|error| error.to_string())
            }
            SceneMutation::Visibility { layer, visible } => {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::DisplayLayerVisibility,
                >(
                    origin,
                    &newvolim_api_contracts::endpoints::DatasetLayerPath {
                        dataset: dataset.to_owned(),
                        layer: *layer,
                    },
                    &empty,
                )?;
                put_route(&target, &LayerVisibility { visible: *visible })
                    .await
                    .map_err(|error| error.to_string())
            }
            SceneMutation::Add(request) | SceneMutation::AddCompanion { request, .. } => {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::DisplayLayerAdd,
                >(origin, &dataset_path, &empty)?;
                let mut layers = post_route(&target, request)
                    .await
                    .map_err(|error| error.to_string())?;
                if matches!(
                    mutation,
                    SceneMutation::AddCompanion {
                        default_enabled: false,
                        ..
                    }
                ) {
                    let channels = layers
                        .iter()
                        .filter(|layer| layer.dataset_id == request.dataset_id)
                        .flat_map(|layer| {
                            layer
                                .channels
                                .iter()
                                .map(move |channel| (layer.layer_id, channel.clone()))
                        })
                        .collect::<Vec<_>>();
                    for (layer_id, channel) in channels {
                        let mut state = channel.to_input();
                        state.enabled = false;
                        let edit = ChannelEdit {
                            layer_id,
                            channel: channel.source_index,
                            state,
                        };
                        let target = crate::transport::core::route_target::<
                            newvolim_api_contracts::endpoints::DisplayChannelEdit,
                        >(origin, &dataset_path, &empty)?;
                        layers = post_route(&target, &edit)
                            .await
                            .map_err(|error| error.to_string())?;
                    }
                }
                Ok(layers)
            }
            SceneMutation::Remove { layer } => {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::DisplayLayerRemove,
                >(
                    origin,
                    &newvolim_api_contracts::endpoints::DatasetLayerPath {
                        dataset: dataset.to_owned(),
                        layer: *layer,
                    },
                    &empty,
                )?;
                delete_route(&target)
                    .await
                    .map_err(|error| error.to_string())
            }
            SceneMutation::Order { layer, edit } => {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::DisplayLayerOrder,
                >(
                    origin,
                    &newvolim_api_contracts::endpoints::DatasetLayerPath {
                        dataset: dataset.to_owned(),
                        layer: *layer,
                    },
                    &empty,
                )?;
                put_route(&target, edit)
                    .await
                    .map_err(|error| error.to_string())
            }
            SceneMutation::Placement { layer, edit, .. } => {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::DisplayLayerPlacement,
                >(
                    origin,
                    &newvolim_api_contracts::endpoints::DatasetLayerPath {
                        dataset: dataset.to_owned(),
                        layer: *layer,
                    },
                    &empty,
                )?;
                put_route(&target, edit)
                    .await
                    .map_err(|error| error.to_string())
            }
            SceneMutation::CompleteState(request) => {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::DisplayLayersState,
                >(origin, &dataset_path, &empty)?;
                put_route(&target, request)
                    .await
                    .map_err(|error| error.to_string())
            }
        }
    }
}
