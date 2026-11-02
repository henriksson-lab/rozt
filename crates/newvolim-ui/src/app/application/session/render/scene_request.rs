use newvolim_protocol::{MovieLayerState, TileDisplayRecipe};

pub(super) struct SceneRequestBuilder;

impl SceneRequestBuilder {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn plan(
        origin: &str,
        dataset: &str,
        width: u32,
        height: u32,
        zoom: f32,
        orientation: [f32; 4],
        focus_xyz: Option<[f32; 3]>,
        excluded_channels: &[(u64, usize)],
        isosurfaces: &[(u64, usize, f32)],
        levels: Option<&[u32]>,
        recipe: &TileDisplayRecipe,
        authorities: &[newvolim_protocol::LayerSourceAuthority],
        timepoint: u32,
    ) -> Result<
        (
            crate::transport::core::RouteTarget<newvolim_api_contracts::endpoints::PortablePlan>,
            newvolim_protocol::ScenePlanRequest,
        ),
        String,
    > {
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::PortablePlan,
        >(
            origin,
            &newvolim_api_contracts::endpoints::DatasetPath {
                dataset: dataset.to_owned(),
            },
            &newvolim_protocol::NoParameters {},
        )?;
        let body =
            newvolim_protocol::ScenePlanRequest::new(newvolim_protocol::ScenePlanParameters {
                authorities: authorities.to_vec(),
                recipe: Some(recipe.clone()),
                width,
                height,
                timepoint: Some(timepoint),
                orbit_x: 0,
                orbit_y: 0,
                zoom,
                orientation: Some(orientation),
                focus_xyz,
                levels: levels.map(<[u32]>::to_vec),
                excluded_channels: (!excluded_channels.is_empty())
                    .then(|| excluded_channels.to_vec()),
                isosurfaces: (!isosurfaces.is_empty()).then(|| isosurfaces.to_vec()),
            })?;
        Ok((target, body))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn annotation_projection(
        origin: &str,
        dataset: &str,
        width: u32,
        height: u32,
        zoom: f32,
        orientation: [f32; 4],
        focus_xyz: Option<[f32; 3]>,
        recipe: &TileDisplayRecipe,
        layers: &[MovieLayerState],
    ) -> Result<
        crate::transport::core::RouteTarget<
            newvolim_api_contracts::endpoints::AnnotationsProjection,
        >,
        String,
    > {
        crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::AnnotationsProjection,
        >(
            origin,
            &newvolim_api_contracts::endpoints::DatasetPath {
                dataset: dataset.to_owned(),
            },
            &newvolim_protocol::AnnotationSceneQuery {
                annotation_visibility: Some(newvolim_protocol::QueryValueV1(layers.to_vec())),
                recipe: Some(newvolim_protocol::QueryValueV1(recipe.clone())),
                width,
                height,
                orbit_x: 0,
                orbit_y: 0,
                zoom,
                orientation: Some(newvolim_protocol::QueryValueV1(orientation)),
                focus_xyz: focus_xyz.map(newvolim_protocol::QueryValueV1),
            },
        )
    }
}
