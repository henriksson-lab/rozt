//! Read-only bounded source-grid tracing adapter. Numerical work lives in Blockflow.
use super::*;
use blockflow::ops::vessel_trace::{
    candidate_branches, fit_paths_with_required_points, trace_with_required_points,
    wall_supported_mask, RequiredPoint, TraceConfig,
};
use newvolim_io::{level_transform, read_array_info, read_array_region, read_dataset_metadata};
use newvolim_protocol::{
    Axis3, LandmarkCoordinateSpace, LandmarkCoordinateSystem, TraceGraphData, TraceGraphEdge,
    TraceGraphNode,
};
#[derive(Clone, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreviewRequest {
    pub source_revision: String,
    #[serde(default)]
    pub source_group: Vec<[f64; 3]>,
    #[serde(default)]
    pub target_groups: Vec<Vec<[f64; 3]>>,
    #[serde(default)]
    pub required_points: Vec<[f64; 3]>,
    #[serde(default = "default_tolerance")]
    pub required_point_tolerance_voxels: f64,
    #[serde(default)]
    pub existing_graph: Option<TraceGraphData>,
    #[serde(default = "default_branch_search")]
    pub branch_search_voxels: f64,
    pub margin_voxels: [u32; 3],
    pub channel: u32,
    pub timepoint: u32,
    /// Explicit AF polarity: dark lumen or bright filament.
    pub dark_lumen: bool,
    pub allowed_intensity_floor: f64,
    pub require_wall_support: bool,
    pub wall_search_voxels: u32,
    pub intensity_range: [f64; 2],
    /// User-defined allowed-intensity gate (not a verified lumen/tissue segmentation), in raw intensity units. Dark mode <= gate.
    pub background_threshold: f64,
}
fn default_tolerance() -> f64 {
    1.
}
fn default_branch_search() -> f64 {
    16.
}
fn scalar(bytes: &[u8], dtype: &str) -> Result<Vec<f32>, String> {
    macro_rules! decode {
        ($n:expr,$t:ty) => {
            Ok(bytes
                .chunks_exact($n)
                .map(|b| <$t>::from_le_bytes(b.try_into().unwrap()) as f32)
                .collect())
        };
    }
    match dtype {
        "uint8" | "|u1" | "u1" => Ok(bytes.iter().map(|&v| v as f32).collect()),
        "uint16" | "<u2" | "u2" => decode!(2, u16),
        "int16" | "<i2" | "i2" => decode!(2, i16),
        "float32" | "<f4" | "f4" => decode!(4, f32),
        "float64" | "<f8" | "f8" => decode!(8, f64),
        _ => Err(format!("tracing does not support intensity dtype {dtype}")),
    }
}
fn run(root: &std::path::Path, dataset: &str, r: PreviewRequest) -> Result<TraceGraphData, String> {
    if (r.existing_graph.is_none()
        && (r.source_group.is_empty()
            || r.source_group.len() > 64
            || r.target_groups.is_empty()
            || r.target_groups.len() > 32
            || r.target_groups.iter().any(|g| g.is_empty() || g.len() > 64)))
        || r.required_points.len() > 4
        || !r.required_point_tolerance_voxels.is_finite()
        || !(0. ..=32.).contains(&r.required_point_tolerance_voxels)
        || !r.branch_search_voxels.is_finite()
        || !(0. ..=128.).contains(&r.branch_search_voxels)
        || (r.existing_graph.is_some() && r.required_points.is_empty())
        || r.margin_voxels.iter().any(|&v| v > 128)
        || !r.background_threshold.is_finite()
        || !r.intensity_range.iter().all(|v| v.is_finite())
        || r.intensity_range[1] <= r.intensity_range[0]
    {
        return Err("invalid endpoints, bounded margin, or intensity window".into());
    }
    let m = read_dataset_metadata(root).map_err(|e| e.to_string())?;
    let ms = m.multiscales.first().ok_or("no multiscale image")?;
    let level = ms.datasets.first().ok_or("no level-zero image")?;
    let info = read_array_info(root, &level.path).map_err(|e| e.to_string())?;
    let axes = ms.axes.iter().map(|a| a.name.as_str()).collect::<Vec<_>>();
    if axes
        .iter()
        .enumerate()
        .any(|(i, a)| *a == "t" && info.shape[i] > 1)
    {
        return Err(
            "vessel tracing currently supports static single-timepoint sources only".into(),
        );
    }
    if (!axes.contains(&"c") && r.channel != 0) || (!axes.contains(&"t") && r.timepoint != 0) {
        return Err("channel/timepoint not present in source".into());
    }
    let ids = ["x", "y", "z"].map(|a| axes.iter().position(|&v| v == a));
    if ids.iter().any(Option::is_none) || axes.len() != info.shape.len() {
        return Err("tracing requires declared XYZ axes".into());
    }
    let ids = ids.map(Option::unwrap);
    let tf = level_transform(ms, 0).map_err(|e| e.to_string())?;
    let zero = tf.apply(&vec![0.; axes.len()]).map_err(|e| e.to_string())?;
    let mut spacing = [0.; 3];
    for a in 0..3 {
        let mut p = vec![0.; axes.len()];
        p[ids[a]] = 1.;
        let v = tf.apply(&p).map_err(|e| e.to_string())?;
        spacing[a] = ids
            .iter()
            .map(|&j| (v[j] - zero[j]).powi(2))
            .sum::<f64>()
            .sqrt();
    }
    // The diagonal physical metric below is valid only for orthogonal axes.
    for a in 0..3 {
        for b in 0..a {
            let dot = ids
                .iter()
                .map(|&j| tf.matrix()[j][ids[a]] * tf.matrix()[j][ids[b]])
                .sum::<f64>();
            if dot.abs() > 1e-8 * spacing[a] * spacing[b] {
                return Err(
                    "sheared/nonorthogonal source calibration is unsupported for tracing".into(),
                );
            }
        }
    }
    // Axis units must agree for a physical path energy. Unknown all-none is voxel units.
    let units = ids.map(|i| ms.axes[i].unit.clone());
    if units[1] != units[0] || units[2] != units[0] {
        return Err("tracing requires matching spatial units; convert mixed units first".into());
    }
    let pitch = spacing.iter().copied().fold(f64::INFINITY, f64::min);
    let required = r
        .required_points
        .iter()
        .map(|&position| RequiredPoint {
            position,
            radius: r.required_point_tolerance_voxels * pitch,
        })
        .collect::<Vec<_>>();
    let all_paths = if let Some(g) = &r.existing_graph {
        if g.coordinate_system.dataset_id != dataset
            || g.coordinate_system.source_revision != r.source_revision
            || g.coordinate_system.space != LandmarkCoordinateSpace::LevelZeroVoxelCenter
            || g.coordinate_system.axes != vec![Axis3::X, Axis3::Y, Axis3::Z]
        {
            return Err("existing graph frame/revision does not match source".into());
        }
        g.edge_polylines()?
    } else {
        vec![]
    };
    let candidates = if r.existing_graph.is_some() {
        candidate_branches(
            &all_paths,
            &required,
            spacing,
            r.branch_search_voxels * pitch,
        )?
    } else {
        vec![]
    };
    if r.existing_graph.is_some() && (candidates.is_empty() || candidates.len() > 64) {
        return Err(
            "required points need 1–64 nearby candidate branches; adjust branch search".into(),
        );
    }
    let tolerance_padding = if required.is_empty() {
        0
    } else {
        r.required_point_tolerance_voxels.ceil() as usize
    };
    let mut points = r.required_points.clone();
    if r.existing_graph.is_some() {
        for &i in &candidates {
            points.extend_from_slice(&all_paths[i]);
        }
    } else {
        points.extend_from_slice(&r.source_group);
        points.extend(r.target_groups.iter().flatten().copied());
    }
    let mut lo = [0usize; 3];
    let mut hi = [0usize; 3];
    for a in 0..3 {
        if points
            .iter()
            .any(|p| !p[a].is_finite() || p[a] < 0. || p[a] > (info.shape[ids[a]] - 1) as f64)
        {
            return Err("endpoint outside source level-zero voxel-centre domain".into());
        }
        lo[a] = (points
            .iter()
            .map(|p| p[a])
            .fold(f64::INFINITY, f64::min)
            .floor() as usize)
            .saturating_sub(r.margin_voxels[a] as usize + tolerance_padding);
        hi[a] = (points
            .iter()
            .map(|p| p[a])
            .fold(f64::NEG_INFINITY, f64::max)
            .ceil() as usize
            + r.margin_voxels[a] as usize
            + tolerance_padding)
            .min(info.shape[ids[a]] as usize - 1);
    }
    let shape = std::array::from_fn(|a| hi[a] - lo[a] + 1);
    let n = shape
        .iter()
        .try_fold(1usize, |n, &v| n.checked_mul(v))
        .ok_or("ROI overflow")?;
    if n > 2_000_000 {
        return Err("ROI exceeds 2,000,000 voxels; shorten trace or reduce margin".into());
    }
    let mut start = vec![0; axes.len()];
    let mut extent = vec![1; axes.len()];
    for a in 0..3 {
        start[ids[a]] = lo[a] as u64;
        extent[ids[a]] = shape[a] as u64;
    }
    for (a, name) in axes.iter().enumerate() {
        if *name == "c" {
            start[a] = r.channel as u64;
        } else if *name == "t" {
            start[a] = r.timepoint as u64;
        } else if !["x", "y", "z"].contains(name) && info.shape[a] > 1 {
            return Err("unsupported non-spatial axis".into());
        }
        if start[a] + extent[a] > info.shape[a] {
            return Err("channel/timepoint out of bounds".into());
        }
    }
    let bytes = read_array_region(root, &level.path, &start, &extent)?;
    let values = scalar(&bytes, &info.dtype)?;
    if values.len() != n {
        return Err("decoded ROI length mismatch".into());
    }
    let mut stride = vec![1; axes.len()];
    for a in (0..axes.len() - 1).rev() {
        stride[a] = stride[a + 1] * extent[a + 1] as usize;
    }
    let mut evidence = vec![0f32; n];
    let mut allowed = vec![0u8; n];
    let mut floor_ok = vec![0u8; n];
    for z in 0..shape[2] {
        for y in 0..shape[1] {
            for x in 0..shape[0] {
                let i = x + shape[0] * (y + shape[1] * z);
                let j = x * stride[ids[0]] + y * stride[ids[1]] + z * stride[ids[2]];
                let v = values[j] as f64;
                if !v.is_finite() {
                    return Err("non-finite source intensity".into());
                }
                let q = ((v - r.intensity_range[0])
                    / (r.intensity_range[1] - r.intensity_range[0]))
                    .clamp(0., 1.);
                evidence[i] = if r.dark_lumen { 1. - q } else { q } as f32;
                floor_ok[i] = u8::from(v >= r.allowed_intensity_floor);
                allowed[i] = u8::from(if r.dark_lumen {
                    v <= r.background_threshold
                } else {
                    v >= r.background_threshold
                });
            }
        }
    }
    // Retain replay geometry/settings without recursively embedding the previous
    // JSON request string on every successive refit.
    let mut replay = r.clone();
    if let Some(g) = &mut replay.existing_graph {
        g.attributes.remove("traceRequest");
    }
    let request_provenance = serde_json::to_string(&replay).map_err(|e| e.to_string())?;
    if !r.allowed_intensity_floor.is_finite()
        || r.wall_search_voxels == 0
        || r.wall_search_voxels > 64
    {
        return Err("invalid allowed intensity floor/wall search limit".into());
    }
    if r.require_wall_support {
        allowed = wall_supported_mask(&allowed, shape, spacing, r.wall_search_voxels as usize)?;
    }
    for i in 0..n {
        allowed[i] &= floor_ok[i];
    }
    let local = |p: &[f64; 3]| std::array::from_fn(|a| p[a] - lo[a] as f64);
    let config = TraceConfig {
        shape,
        spacing,
        source_group: r.source_group.iter().map(local).collect(),
        target_groups: r
            .target_groups
            .iter()
            .map(|g| g.iter().map(local).collect())
            .collect(),
        max_voxels: 2_000_000,
        max_expansions: if required.is_empty() {
            2_000_000
        } else {
            8_000_000
        },
        image_weight: 4.,
        clearance_weight: 2.,
        refinement_iterations: 30,
        max_move: spacing.iter().copied().fold(f64::INFINITY, f64::min) * 0.75,
    };
    let local_required = required
        .iter()
        .map(|p| RequiredPoint {
            position: local(&p.position),
            radius: p.radius,
        })
        .collect::<Vec<_>>();
    let result = if r.existing_graph.is_some() {
        let paths = candidates
            .iter()
            .map(|&i| all_paths[i].iter().map(local).collect())
            .collect::<Vec<_>>();
        let fixed = all_paths
            .iter()
            .enumerate()
            .filter(|(i, _)| !candidates.contains(i))
            .map(|(_, p)| p.iter().map(local).collect())
            .collect::<Vec<_>>();
        fit_paths_with_required_points(
            &evidence,
            &allowed,
            &config,
            &paths,
            &local_required,
            &fixed,
        )?
    } else {
        trace_with_required_points(&evidence, &allowed, &config, &local_required)?
    };
    let matches = result.matches.iter().map(|m| serde_json::json!({
        "requiredIndex":m.required_index,
        "edgeId":if let Some(g)=&r.existing_graph {g.edges[candidates[m.branch_index]].id.clone()}else{format!("e{}",m.branch_index)},
        "position":std::array::from_fn::<_,3,_>(|a|m.position[a]+lo[a] as f64),
        "distance":m.distance,"distanceVoxels":m.distance/pitch
    })).collect::<Vec<_>>();
    if let Some(mut g) = r.existing_graph.clone() {
        let mut changed = Vec::new();
        for &i in &result.changed_branches {
            let edge = &mut g.edges[candidates[i]];
            // Preserve fixed endpoints bit-for-bit after ROI translation.
            let original = &all_paths[candidates[i]];
            let mut path = result.paths[i]
                .iter()
                .map(|p| std::array::from_fn(|a| p[a] + lo[a] as f64))
                .collect::<Vec<_>>();
            path[0] = original[0];
            *path.last_mut().unwrap() = *original.last().unwrap();
            edge.points = path;
            edge.radii = None;
            edge.attributes.insert(
                "traceMethod".into(),
                "required interior points; automatic branch assignment".into(),
            );
            changed.push(edge.id.clone());
        }
        g.attributes.insert(
            "changedEdgeIds".into(),
            serde_json::to_string(&changed).unwrap(),
        );
        g.attributes.insert(
            "requiredPointMatches".into(),
            serde_json::to_string(&matches).unwrap(),
        );
        g.attributes
            .insert("traceRequest".into(), request_provenance);
        g.attributes.insert(
            "traceSearchTruncated".into(),
            result.search_truncated.to_string(),
        );
        g.validate()?;
        return Ok(g);
    }
    // Only degree >=3 nodes are topology junctions; selected termini stay unverified.
    let id = format!(
        "vessel-trace-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let mut nodes = Vec::<TraceGraphNode>::new();
    let mut edges = Vec::new();
    for (i, path) in result.paths.iter().enumerate() {
        let pts = path
            .iter()
            .map(|p| std::array::from_fn(|a| p[a] + lo[a] as f64))
            .collect::<Vec<_>>();
        let mut ends = Vec::new();
        for p in [*pts.first().unwrap(), *pts.last().unwrap()] {
            let j = if let Some(j) = nodes.iter().position(|n| n.position == p) {
                j
            } else {
                let j = nodes.len();
                nodes.push(TraceGraphNode {
                    id: format!("n{j}"),
                    position: p,
                    radius: None,
                    node_type: Some("userEndpoint".into()),
                    attributes: [(
                        "terminationStatus".into(),
                        "unknown; possible ROI/acquisition censoring".into(),
                    )]
                    .into(),
                });
                j
            };
            ends.push(nodes[j].id.clone());
        }
        if ends[0] == ends[1] {
            return Err("source and target must differ".into());
        }
        edges.push(TraceGraphEdge {
            id: format!("e{i}"),
            source: ends[0].clone(),
            target: ends[1].clone(),
            points: pts,
            radii: None,
            attributes: Default::default(),
        });
    }
    for node in &mut nodes {
        let degree = edges
            .iter()
            .filter(|e| e.source == node.id || e.target == node.id)
            .count();
        if degree > 2 {
            node.node_type = Some("junction".into());
            node.attributes.remove("terminationStatus");
        }
    }
    let g=TraceGraphData{graph_id:id,coordinate_system:LandmarkCoordinateSystem{id:format!("dataset:{dataset}:level-zero-voxel-centres"),dataset_id:dataset.into(),source_revision:r.source_revision,axes:vec![Axis3::X,Axis3::Y,Axis3::Z],units:vec![None;3],space:LandmarkCoordinateSpace::LevelZeroVoxelCenter},nodes,edges,directed:false,enabled:true,show_nodes:true,show_through_volume:true,radius_unit:None,description:Some("Preview: image-guided Blockflow lumen trace; user endpoints are not verified anatomical termini".into()),attributes:[("method".into(),"blockflow/vessel_trace: image-cost Dijkstra + observed-background medial clearance + bounded fixed-endpoint relaxation".into()),("roiOriginXYZ".into(),format!("{lo:?}")),("roiShapeXYZ".into(),format!("{shape:?}")),("sourceChannel".into(),r.channel.to_string()),("sourceTimepoint".into(),r.timepoint.to_string()),("darkLumen".into(),r.dark_lumen.to_string()),("backgroundThreshold".into(),r.background_threshold.to_string())].into()};
    let mut g = g;
    g.attributes
        .insert("traceRequest".into(), request_provenance);
    g.attributes.insert(
        "calibre".into(),
        "unknown; intensity-mask clearance is only a numerical proxy".into(),
    );
    g.attributes.insert(
        "requiredPointMatches".into(),
        serde_json::to_string(&matches).unwrap(),
    );
    g.attributes.insert(
        "traceSearchTruncated".into(),
        result.search_truncated.to_string(),
    );
    g.validate()?;
    Ok(g)
}
pub async fn preview(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Json(body): Json<PreviewRequest>,
) -> Result<Json<TraceGraphData>, ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let revision = state
        .sessions
        .revision_for(&dataset, &root)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    if revision != body.source_revision {
        return Err((
            StatusCode::CONFLICT,
            "source revision changed; refresh endpoints before tracing".into(),
        ));
    }
    let graph = scoped_blocking(move || run(&root, &dataset, body))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    Ok(Json(graph))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cropped_zyx_to_xyz_curved_trace_roundtrip() {
        let root = std::env::temp_dir().join(format!("rozt-vessel-trace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut voxels = vec![5000u16; 17 * 17 * 3];
        for y in 2..=14 {
            voxels[2 + 17 * (y + 17)] = 100;
        }
        for x in 2..=14 {
            voxels[x + 17 * (14 + 17)] = 100;
        }
        newvolim_io::write_v3_raw_u16_pyramid(
            &root,
            &newvolim_io::RawV3U16Volume {
                dimensions_zyx: [3, 17, 17],
                voxels,
            },
            [4., 1., 1.],
            [3, 17, 17],
            32,
        )
        .unwrap();
        let request = PreviewRequest {
            source_revision: "fixture-v1".into(),
            required_points: vec![],
            required_point_tolerance_voxels: 1.,
            existing_graph: None,
            branch_search_voxels: 16.,
            source_group: vec![[2., 2., 1.]],
            target_groups: vec![vec![[14., 14., 1.]]],
            margin_voxels: [2; 3],
            channel: 0,
            timepoint: 0,
            dark_lumen: true,
            allowed_intensity_floor: 30.,
            require_wall_support: true,
            wall_search_voxels: 32,
            intensity_range: [100., 5000.],
            background_threshold: 500.,
        };
        let graph = run(&root, "fixture", request.clone()).unwrap();
        graph.validate().unwrap();
        assert_eq!(graph.edges.len(), 1);
        assert!(graph.edges[0]
            .points
            .iter()
            .any(|p| p[1] > 13. && p[0] < 3.));
        assert_eq!(graph.nodes[0].radius, None);
        let encoded = serde_json::to_vec(&graph).unwrap();
        let decoded: TraceGraphData = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(graph, decoded);
        let mut constrained = request.clone();
        constrained.required_points = vec![[2., 10.25, 1.]];
        constrained.required_point_tolerance_voxels = 0.;
        let fitted = run(&root, "fixture", constrained.clone()).unwrap();
        let hits: serde_json::Value =
            serde_json::from_str(&fitted.attributes["requiredPointMatches"]).unwrap();
        assert!(hits[0]["distance"].as_f64().unwrap() < 1e-8);
        constrained.existing_graph = Some(graph.clone());
        constrained.source_group.clear();
        constrained.target_groups.clear();
        let refitted = run(&root, "fixture", constrained.clone()).unwrap();
        assert_eq!(refitted.nodes, graph.nodes);
        assert_eq!(refitted.graph_id, graph.graph_id);
        assert_eq!(refitted.edges.len(), graph.edges.len());
        assert_eq!(refitted.edges[0].source, graph.edges[0].source);
        assert_eq!(refitted.edges[0].target, graph.edges[0].target);
        constrained
            .existing_graph
            .as_mut()
            .unwrap()
            .coordinate_system
            .source_revision = "stale".into();
        assert!(run(&root, "fixture", constrained)
            .unwrap_err()
            .contains("frame/revision"));
        let mut bad = request.clone();
        bad.source_group[0] = [8., 8., 1.];
        assert!(run(&root, "fixture", bad)
            .unwrap_err()
            .contains("forbidden"));
        let mut bad = request;
        bad.channel = 1;
        assert!(run(&root, "fixture", bad).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    #[ignore = "read-only actual source AF diagnostic; requires local 6a source"]
    fn actual_6a_af_preview() {
        let root = std::path::Path::new(
            "/husky/otherdataset/teresa/ahlgren/stitched/ahlgren_6a_tissue_v5_hard_down.ome.zarr",
        );
        let mut records = Vec::new();
        for (name, a, b, threshold) in [
            ("tiny-upper", [448., 256., 70.], [448., 256., 74.], 700.),
            (
                "broad-vertical",
                [116.895, 150.974, 80.],
                [116.895, 150.974, 90.],
                900.,
            ),
            (
                "curved-raw345",
                [281.01211351005895, 224.97197154017258, 72.54819384878796],
                [285.771, 220.502, 59.768],
                700.,
            ),
        ] {
            let request = PreviewRequest {
                source_revision: "diagnostic-only".into(),
                required_points: vec![],
                required_point_tolerance_voxels: 1.,
                existing_graph: None,
                branch_search_voxels: 16.,
                source_group: vec![a],
                target_groups: vec![vec![b]],
                margin_voxels: if name == "broad-vertical" {
                    [24; 3]
                } else {
                    [8; 3]
                },
                channel: 0,
                timepoint: 0,
                dark_lumen: true,
                allowed_intensity_floor: 30.,
                require_wall_support: true,
                wall_search_voxels: 32,
                intensity_range: [100., 4000.],
                background_threshold: threshold,
            };
            let result = run(
                root,
                "ahlgren-stitched-ahlgren_6a_tissue_v5_hard_down",
                request.clone(),
            );
            records.push(serde_json::json!({"name":name,"request":request,"preview":result.as_ref().ok(),"error":result.err()}));
        }
        std::fs::write(
            "/tmp/rozt_vessel_trace_actual6a.json",
            serde_json::to_vec_pretty(&records).unwrap(),
        )
        .unwrap();
        assert!(
            records.iter().any(|r| !r["preview"].is_null()),
            "at least one actual AF positive control must trace"
        );
    }
}
