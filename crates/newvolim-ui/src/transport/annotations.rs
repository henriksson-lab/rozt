use crate::transport::core::{
    dataset_label_route_path, dataset_layer_route_path, dataset_objects_route_path,
    dataset_route_path, encode_path, route_path, route_target, RouteTarget,
};
use newvolim_api_contracts::endpoints;
use newvolim_protocol::{
    GateDefinition, ObjectOverlayRequest, ObjectsQuery, OrthogonalPlane, SelectedLabel3dRequest,
};
use newvolim_scene::authoring::Annotation;

pub(crate) fn label_paint_url(origin: &str, dataset: &str, label: &str) -> String {
    dataset_label_route_path::<endpoints::LabelsPaint>(origin, dataset, label)
}

pub(crate) fn annotation_snapshots_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::AnnotationSnapshotsList>(origin, dataset)
}

pub(crate) fn sam_preview_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::SamPreview>(origin, dataset)
}

pub(crate) fn sam_work_areas_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::SamWorkAreaList>(origin, dataset)
}

pub(crate) fn sam_work_area_url(origin: &str, dataset: &str, id: &str) -> String {
    format!(
        "{}/{id}",
        sam_work_areas_url(origin, dataset),
        id = encode_path(id)
    )
}

pub(crate) fn sam_work_area_preview_url(origin: &str, dataset: &str, id: &str) -> String {
    format!("{}/preview", sam_work_area_url(origin, dataset, id))
}

pub(crate) fn sam_work_area_prompts_url(origin: &str, dataset: &str, id: &str) -> String {
    format!("{}/prompts", sam_work_area_url(origin, dataset, id))
}

pub(crate) fn sam_accept_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::SamAccept>(origin, dataset)
}

pub(crate) fn sam_mask_sessions_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::SamMaskSessionCreate>(origin, dataset)
}

pub(crate) fn sam_mask_session_url(origin: &str, dataset: &str, id: &str) -> String {
    format!(
        "{}/{}",
        sam_mask_sessions_url(origin, dataset),
        encode_path(id)
    )
}

pub(crate) fn sam_propagations_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::SamPropagationStart>(origin, dataset)
}

pub(crate) fn sam_propagation_url(origin: &str, dataset: &str, id: &str) -> String {
    format!(
        "{}/{id}",
        sam_propagations_url(origin, dataset),
        id = encode_path(id)
    )
}

pub(crate) fn sam_propagation_slice_url(origin: &str, dataset: &str, id: &str, z: u32) -> String {
    format!("{}/slices/{z}", sam_propagation_url(origin, dataset, id))
}

pub(crate) fn sam_propagation_correct_url(origin: &str, dataset: &str, id: &str) -> String {
    format!("{}/correct", sam_propagation_url(origin, dataset, id))
}

pub(crate) fn sam_propagation_commit_url(origin: &str, dataset: &str, id: &str) -> String {
    format!("{}/commit", sam_propagation_url(origin, dataset, id))
}

pub(crate) type AnnotationLayer = newvolim_protocol::AnnotationLayerWire<Vec<Annotation>>;

pub(crate) fn physical_objects_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::PhysicalObjectsList>(origin, dataset)
}

pub(crate) fn annotation_layers_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::AnnotationsLayers>(origin, dataset)
}

pub(crate) fn annotation_layer_url(origin: &str, dataset: &str, layer: u64) -> String {
    format!("{}/{layer}", annotation_layers_url(origin, dataset))
}

pub(crate) fn landmark_surface_pick_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::LandmarksSurfacePick>(origin, dataset)
}

pub(crate) fn annotation_projection_url(
    origin: &str,
    dataset: &str,
    width: u32,
    height: u32,
    zoom: f32,
    orientation: [f32; 4],
    focus_xyz: Option<[f32; 3]>,
) -> String {
    let mut url = format!(
        "{}/projection?width={width}&height={height}&zoom={zoom}&orientation={}",
        annotation_layers_url(origin, dataset),
        orientation
            .iter()
            .map(f32::to_string)
            .collect::<Vec<_>>()
            .join(",")
    );
    if let Some(focus) = focus_xyz {
        url.push_str("&focusXyz=");
        url.push_str(
            &focus
                .iter()
                .map(f32::to_string)
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    url
}

/// `GET /v1/datasets/{d}/objects-3d`: the binary 3D marker set of the given overlays
/// (`newvolim_residency::points::MarkerSet`), decimated to `budget`. `generation` only busts
/// the browser cache after review edits.
pub(crate) fn object_markers_url(
    origin: &str,
    dataset: &str,
    overlays: &[ObjectOverlayRequest],
    labels: &[SelectedLabel3dRequest],
    budget: u32,
    generation: u64,
) -> String {
    let query = serde_urlencoded::to_string(newvolim_protocol::ObjectMarkersQuery {
        render: Some("markers-v6".into()),
        overlays: newvolim_protocol::QueryValueV1(overlays.to_vec()),
        labels: (!labels.is_empty()).then(|| newvolim_protocol::QueryValueV1(labels.to_vec())),
        budget: Some(budget),
        v: Some(generation),
    })
    .expect("typed marker query serializes");
    format!(
        "{}?{query}",
        dataset_route_path::<endpoints::ObjectsMarkers3d>(origin, dataset)
    )
}

/// `PUT /v1/datasets/{d}/layers/{layer}/visibility` with `{"visible": bool}`.
pub(crate) fn layer_visibility_url(origin: &str, dataset: &str, layer_id: u64) -> String {
    dataset_layer_route_path::<endpoints::DisplayLayerVisibility>(origin, dataset, layer_id)
}

pub(crate) fn layer_url(origin: &str, dataset: &str, layer_id: u64) -> String {
    dataset_layer_route_path::<endpoints::DisplayLayerRemove>(origin, dataset, layer_id)
}

pub(crate) fn layer_order_url(origin: &str, dataset: &str, layer_id: u64) -> String {
    format!("{}/order", layer_url(origin, dataset, layer_id))
}

pub(crate) fn layer_placement_url(origin: &str, dataset: &str, layer_id: u64) -> String {
    format!("{}/placement", layer_url(origin, dataset, layer_id))
}

pub(crate) fn layer_transform_url(origin: &str, dataset: &str, layer_id: u64) -> String {
    format!("{}/transform", layer_url(origin, dataset, layer_id))
}

pub(crate) fn annotation_roi_tables_url(origin: &str, dataset: &str) -> String {
    format!("{}/roi-tables", annotation_layers_url(origin, dataset))
}

pub(crate) fn annotation_roi_import_url(origin: &str, dataset: &str, name: &str) -> String {
    format!(
        "{}/{}",
        annotation_roi_tables_url(origin, dataset),
        encode_path(name)
    )
}

/// The source manifest deliberately lists hidden channels so toggling one does not require a
/// metadata round trip. Pixel I/O is different: only channels which contribute to this frame may
/// enter the desired chunk set. Keeping this predicate shared with drawing prevents a hidden

pub(crate) fn segment_map_url(origin: &str, dataset: &str, label: &str) -> String {
    format!(
        "{origin}{}",
        newvolim_api_contracts::render_path::<endpoints::SegmentMapStatusRoute>(
            &endpoints::DatasetLabelPath {
                dataset: dataset.into(),
                label: label.into()
            }
        )
        .expect("segment-map path contract")
    )
}

pub(crate) fn features_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::DatasetFeatures>(origin, dataset)
}

pub(crate) fn features_target(
    origin: &str,
    dataset: &str,
) -> Result<RouteTarget<endpoints::DatasetFeatures>, String> {
    route_target::<endpoints::DatasetFeatures>(
        origin,
        &endpoints::DatasetPath {
            dataset: dataset.into(),
        },
        &newvolim_protocol::NoParameters {},
    )
}

pub(crate) fn segment_map_target(
    origin: &str,
    dataset: &str,
    label: &str,
) -> Result<RouteTarget<endpoints::SegmentMapStatusRoute>, String> {
    route_target::<endpoints::SegmentMapStatusRoute>(
        origin,
        &endpoints::DatasetLabelPath {
            dataset: dataset.into(),
            label: label.into(),
        },
        &newvolim_protocol::NoParameters {},
    )
}

pub(crate) fn object_review_target(
    origin: &str,
    dataset: &str,
    objects: &str,
) -> Result<RouteTarget<endpoints::ObjectsReview>, String> {
    route_target::<endpoints::ObjectsReview>(
        origin,
        &endpoints::DatasetObjectsPath {
            dataset: dataset.into(),
            objects: objects.into(),
        },
        &newvolim_protocol::NoParameters {},
    )
}

pub(crate) fn label_review_target(
    origin: &str,
    dataset: &str,
    label: &str,
) -> Result<RouteTarget<endpoints::LabelsReview>, String> {
    route_target::<endpoints::LabelsReview>(
        origin,
        &endpoints::DatasetLabelPath {
            dataset: dataset.into(),
            label: label.into(),
        },
        &newvolim_protocol::NoParameters {},
    )
}
pub(crate) fn raw_label_plane_tile_url(
    origin: &str,
    dataset: &str,
    label: &str,
    plane: OrthogonalPlane,
    level: u32,
    cut: u32,
    tile_u: u32,
    tile_v: u32,
    timepoint: u32,
    source_revision: &str,
    label_revision: u64,
) -> String {
    let query = vec![
        ("t", timepoint.to_string()),
        ("sourceRevision", source_revision.to_owned()),
        ("labelRevision", label_revision.to_string()),
    ];
    let query = serde_urlencoded::to_string(query).expect("raw label query is scalar");
    format!(
        "{}?{query}",
        route_path::<endpoints::LabelsRawPlaneTile>(
            origin,
            &endpoints::DatasetLabelTilePath {
                dataset: dataset.into(),
                label: label.into(),
                plane: plane.route_token().into(),
                level: level as usize,
                cut,
                tile_u,
                tile_v
            },
        )
    )
}
pub(crate) fn label_value_url(
    origin: &str,
    dataset: &str,
    label: &str,
    x: u32,
    y: u32,
    z: u32,
    t: u32,
) -> String {
    format!(
        "{}?x={x}&y={y}&z={z}&t={t}",
        dataset_label_route_path::<endpoints::LabelsValue>(origin, dataset, label)
    )
}
pub(crate) fn label_value_target(
    origin: &str,
    dataset: &str,
    label: &str,
    x: u32,
    y: u32,
    z: u32,
    t: u32,
) -> Result<RouteTarget<endpoints::LabelsValue>, String> {
    route_target::<endpoints::LabelsValue>(
        origin,
        &endpoints::DatasetLabelPath {
            dataset: dataset.into(),
            label: label.into(),
        },
        &endpoints::LabelValueQuery { x, y, z, t },
    )
}
pub(crate) fn objects_url(
    origin: &str,
    dataset: &str,
    objects: &str,
    b: [f64; 6],
    toggled_only: bool,
    gate: Option<&GateDefinition>,
    t: Option<u32>,
) -> String {
    let query = serde_urlencoded::to_string(ObjectsQuery {
        x0: b[0],
        x1: b[1],
        y0: b[2],
        y1: b[3],
        z0: Some(b[4]),
        z1: Some(b[5]),
        max: newvolim_protocol::DEFAULT_OBJECT_LIMIT,
        toggled_only,
        gate: gate.cloned().map(newvolim_protocol::QueryValueV1),
        include_values: gate.is_some(),
        t,
    })
    .expect("object query contains only serializable scalar values");
    format!(
        "{}?{query}",
        dataset_objects_route_path::<endpoints::ObjectsQuery>(origin, dataset, objects)
    )
}
pub(crate) fn objects_target(
    origin: &str,
    dataset: &str,
    objects: &str,
    bounds: [f64; 6],
    toggled_only: bool,
    gate: Option<&GateDefinition>,
    include_values: bool,
    t: Option<u32>,
) -> Result<RouteTarget<endpoints::ObjectsQuery>, String> {
    route_target::<endpoints::ObjectsQuery>(
        origin,
        &endpoints::DatasetObjectsPath {
            dataset: dataset.into(),
            objects: objects.into(),
        },
        &ObjectsQuery {
            x0: bounds[0],
            x1: bounds[1],
            y0: bounds[2],
            y1: bounds[3],
            z0: Some(bounds[4]),
            z1: Some(bounds[5]),
            max: newvolim_protocol::DEFAULT_OBJECT_LIMIT,
            toggled_only,
            gate: gate.cloned().map(newvolim_protocol::QueryValueV1),
            include_values: include_values || gate.is_some(),
            t,
        },
    )
}
pub(crate) fn object_row_url(origin: &str, dataset: &str, objects: &str, row: usize) -> String {
    route_path::<endpoints::ObjectsRow>(
        origin,
        &endpoints::DatasetObjectRowPath {
            dataset: dataset.into(),
            objects: objects.into(),
            row,
        },
    )
}
pub(crate) fn object_row_target(
    origin: &str,
    dataset: &str,
    objects: &str,
    row: usize,
) -> Result<RouteTarget<endpoints::ObjectsRow>, String> {
    route_target::<endpoints::ObjectsRow>(
        origin,
        &endpoints::DatasetObjectRowPath {
            dataset: dataset.into(),
            objects: objects.into(),
            row,
        },
        &newvolim_protocol::NoParameters {},
    )
}
pub(crate) fn object_item_url(origin: &str, dataset: &str, objects: &str, id: u64) -> String {
    route_path::<endpoints::ObjectsItem>(
        origin,
        &endpoints::DatasetObjectItemPath {
            dataset: dataset.into(),
            objects: objects.into(),
            id,
        },
    )
}
pub(crate) fn object_item_target(
    origin: &str,
    dataset: &str,
    objects: &str,
    id: u64,
) -> Result<RouteTarget<endpoints::ObjectsItem>, String> {
    route_target::<endpoints::ObjectsItem>(
        origin,
        &endpoints::DatasetObjectItemPath {
            dataset: dataset.into(),
            objects: objects.into(),
            id,
        },
        &newvolim_protocol::NoParameters {},
    )
}
pub(crate) fn object_review_url(origin: &str, dataset: &str, objects: &str) -> String {
    dataset_objects_route_path::<endpoints::ObjectsReview>(origin, dataset, objects)
}
pub(crate) fn label_review_url(origin: &str, dataset: &str, label: &str) -> String {
    dataset_label_route_path::<endpoints::LabelsReview>(origin, dataset, label)
}
pub(crate) fn label_review_item_url(origin: &str, dataset: &str, label: &str, id: u64) -> String {
    format!("{}/{id}", label_review_url(origin, dataset, label))
}
pub(crate) fn object_gate_plot_url(origin: &str, dataset: &str, objects: &str) -> String {
    object_contract_url::<endpoints::ObjectGatePlot>(origin, dataset, objects)
}
pub(crate) fn object_gate_evaluate_url(origin: &str, dataset: &str, objects: &str) -> String {
    object_contract_url::<endpoints::ObjectGateEvaluate>(origin, dataset, objects)
}
pub(crate) fn object_export_url(origin: &str, dataset: &str, objects: &str) -> String {
    object_contract_url::<endpoints::ObjectExport>(origin, dataset, objects)
}
pub(crate) fn object_review_from_gate_url(origin: &str, dataset: &str, objects: &str) -> String {
    object_contract_url::<endpoints::ObjectReviewFromGate>(origin, dataset, objects)
}

fn object_contract_url<R>(origin: &str, dataset: &str, objects: &str) -> String
where
    R: newvolim_api_contracts::RouteContract<Path = endpoints::DatasetObjectsPath>,
{
    let path = newvolim_api_contracts::render_path::<R>(&endpoints::DatasetObjectsPath {
        dataset: dataset.into(),
        objects: objects.into(),
    })
    .expect("object route path contract");
    format!("{origin}{path}")
}
pub(crate) fn segmentation_url(origin: &str, dataset: &str, name: &str) -> String {
    route_path::<endpoints::SegmentationsTrash>(
        origin,
        &endpoints::DatasetSegmentationPath {
            dataset: dataset.into(),
            name: name.into(),
        },
    )
}
pub(crate) fn segmentation_trash_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::SegmentationsTrashList>(origin, dataset)
}
pub(crate) fn segmentation_restore_url(origin: &str, dataset: &str, id: &str) -> String {
    route_path::<endpoints::SegmentationsRestore>(
        origin,
        &endpoints::DatasetItemPath {
            dataset: dataset.into(),
            id: id.into(),
        },
    )
}
pub(crate) fn regions_url(origin: &str, dataset: &str, label: &str, objects: &str) -> String {
    format!(
        "{}?label={}&objects={}",
        dataset_route_path::<endpoints::DatasetRegions>(origin, dataset),
        encode_path(label),
        encode_path(objects)
    )
}
