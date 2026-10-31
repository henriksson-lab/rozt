use super::{
    decimation_key, decimation_threshold, decode_ids, dense_label_edits, discover, hashed_color,
    hashed_domain_color, logical_review_flags, normalize_review_overlay,
    object_measurement_color, open_staged_label, point_in_polygon, read_array_info,
    rebuild_review_bitsets, render_staged_label_plane_tile, segment_map, segmentation_summaries,
    splitmix64, trail_event_color, Arc, BTreeMap, BTreeSet, BoundedLru, CachedLabelArray,
    ColumnValues, DatasetFeatureSlot, DatasetFeatures, DaughterOutcome, DivisionAnnotation,
    DivisionOutcome, DomainId, Duration, EntityKey, EvaluatedGate, ExportPopulation, ExportRequest,
    FeatureManifest, File, FileExt, GateClause, GateDefinition, GateEvaluateRequest,
    GateEvaluateResponse, GatePlotRequest, GatePlotResponse, GateReviewMutation,
    GateReviewOperation, HashMap, HashSet, HistogramBin, IdScope, Instant, LabelIdentityResolver,
    LabelInspection, LabelLayer, LabelSummary, LineageAnnotationMutation,
    LineageAnnotationOperation, LineageAnnotationSnapshot, LineagePropertyTarget, LocalArrayReader,
    MarkerLayerStats, MarkerPoint, MarkerSegment, MarkerSet, MaskVolume, MeasurementTable, Mutex,
    ObjectOverlayRequest, ObjectPoint, ObjectQueryResult, ObjectTable, OpenOptions, Ordering,
    OrthogonalPlane, Path, PathBuf, RegionCount, ReviewDisk, ReviewFlags,
    ReviewMutation, ReviewOperation, ReviewSummary, ScatterPoint, ScopedId, SelectedLabel3dRequest,
    SystemTime, TrackingEditRequest, TrackingEditResponse, TrackingIdentityState, TrashEntry,
    TypedPopulation, NEXT_MASK_CACHE_ID, UNIX_EPOCH,
};
#[cfg(test)]
use super::{measurement_color, LabelReviewFilter, RelationKind};
use newvolim_protocol::GatePlotKind;
use ngff_label_map::IdentityResolver;
use std::{fs, io::Write};

#[derive(Clone)]
pub struct FeatureStore {
    /// Complete parsed object/measurement tables can be hundreds of MiB per dataset. Retain a
    /// modest active working set rather than every dataset visited since server start.
    pub(super) datasets: Arc<Mutex<BoundedLru<PathBuf, DatasetFeatureSlot>>>,
    pub(super) reviews: Arc<Mutex<HashMap<(PathBuf, String), ReviewDisk>>>,
    pub(super) lineage_annotations:
        Arc<Mutex<HashMap<(PathBuf, String), LineageAnnotationSnapshot>>>,
    pub(super) gates: Arc<Mutex<HashMap<String, EvaluatedGate>>>,
    /// Parsed array metadata and codec pipelines for interactive label tiles. The old free
    /// helper reopened the same Zarr array for every 512-pixel tile.
    pub(super) label_arrays: Arc<Mutex<BoundedLru<(PathBuf, String), Arc<CachedLabelArray>>>>,
    pub(super) state_root: Option<Arc<PathBuf>>,
    /// The last 3D marker set per dataset, keyed by everything it was built from: a camera
    /// move re-renders with the same overlays, so only the first frame pays for the build.
    pub(super) markers: Arc<Mutex<BoundedLru<PathBuf, (String, Arc<MarkerSet>)>>>,
    /// Loaded segment maps, refreshed from disk on use.
    pub(super) segment_maps: segment_map::SegmentMapCache,
    /// Region graphs of label layers, loaded once (they can be gigabytes) and kept.
    pub(super) region_graphs: segment_map::RegionGraphCache,
    /// Sparse level-zero corrections for ordinary dense label images.
    pub(super) dense_label_edits: dense_label_edits::DenseLabelEdits,
}

impl Default for FeatureStore {
    fn default() -> Self {
        Self {
            datasets: Arc::new(Mutex::new(BoundedLru::new(8))),
            reviews: Arc::default(),
            lineage_annotations: Arc::default(),
            gates: Arc::default(),
            label_arrays: Arc::new(Mutex::new(BoundedLru::new(128))),
            state_root: None,
            markers: Arc::new(Mutex::new(BoundedLru::new(8))),
            segment_maps: Default::default(),
            region_graphs: Default::default(),
            dense_label_edits: Default::default(),
        }
    }
}

impl FeatureStore {
    pub fn invalidate_discovery(&self) -> Result<(), String> {
        self.datasets
            .lock()
            .map_err(|_| "feature cache lock was poisoned")?
            .clear();
        self.markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .clear();
        self.gates
            .lock()
            .map_err(|_| "gate cache lock was poisoned")?
            .clear();
        self.label_arrays
            .lock()
            .map_err(|_| "label array cache lock was poisoned")?
            .clear();
        self.segment_maps.clear()?;
        Ok(())
    }

    /// Invalidate only datasets whose catalog identity or feature root changed. An ordinary
    /// no-change rescan must not evict gigabyte-scale tables, marker sets, or label readers for
    /// unrelated open images.
    pub fn invalidate_roots(&self, roots: &HashSet<PathBuf>) -> Result<(), String> {
        if roots.is_empty() {
            return Ok(());
        }
        self.datasets
            .lock()
            .map_err(|_| "feature cache lock was poisoned")?
            .retain(|root| !roots.contains(root));
        self.markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .retain(|root| !roots.contains(root));
        self.gates
            .lock()
            .map_err(|_| "gate cache lock was poisoned")?
            .retain(|_, gate| !roots.contains(&gate.dataset));
        self.label_arrays
            .lock()
            .map_err(|_| "label array cache lock was poisoned")?
            .retain(|(root, _)| !roots.contains(root));
        self.segment_maps.remove_roots(roots)?;
        self.region_graphs.remove_roots(roots)?;
        Ok(())
    }

    /// The 3D markers of every requested object overlay.
    ///
    /// Every object matching an overlay's bounds, review mode and gate counts towards its total.
    /// When the overlays together match more than `budget` objects, one keep fraction shared by
    /// all overlays selects the objects whose identity hash falls below it (see
    /// [`decimation_threshold`]): an unbiased, deterministic subset that is stable from frame to
    /// frame and nested as filters narrow. Positions are full-precision level-zero voxels scaled
    /// by `spacing_xyz` into the camera's local physical ZYX frame.
    pub fn object_markers(
        &self,
        root: &Path,
        requests: &[ObjectOverlayRequest],
        spacing_xyz: [f64; 3],
        budget: usize,
    ) -> Result<Arc<MarkerSet>, String> {
        self.scene_markers(root, requests, &[], spacing_xyz, budget)
    }

    /// The requested object markers and voxel volumes of selected label masks.
    ///
    /// Selected labels are packed as bit volumes from the finest bounded pyramid level. Camera
    /// moves then ray cast the cached occupancy without rereading or expanding it into markers.
    pub fn scene_markers(
        &self,
        root: &Path,
        requests: &[ObjectOverlayRequest],
        selected_labels: &[SelectedLabel3dRequest],
        spacing_xyz: [f64; 3],
        budget: usize,
    ) -> Result<Arc<MarkerSet>, String> {
        if selected_labels.len() > 4 {
            return Err("at most four bounded categorical label previews per source".into());
        }
        let data = self.dataset(root)?;
        // Everything the set depends on: the discovered tables (a rediscovery replaces the
        // Arc), each table's review revision, the requests, spacing and budget.
        let mut key = format!(
            "{:p}|{budget}|{:?}|{}",
            Arc::as_ptr(&data),
            spacing_xyz.map(f64::to_bits),
            serde_json::to_string(&(requests, selected_labels))
                .map_err(|error| error.to_string())?
        );
        for request in requests {
            let table = Self::table(&data, &request.name)?;
            key.push_str(&format!("|{}", self.review(root, table)?.revision));
        }
        if let Some((cached_key, set)) = self
            .markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .get_cloned(&root.to_owned())
        {
            if cached_key == key {
                return Ok(set);
            }
        }
        let mut set = MarkerSet::default();
        for request in selected_labels {
            self.push_selected_label_volume(root, &data, request, spacing_xyz, &mut set)?;
        }
        let mut objects = self.build_object_markers(root, &data, requests, spacing_xyz, budget)?;
        set.layers.append(&mut objects.layers);
        set.points.append(&mut objects.points);
        set.segments.append(&mut objects.segments);
        set.masks.append(&mut objects.masks);
        let set = Arc::new(set);
        self.markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .insert(root.to_owned(), (key, set.clone()));
        Ok(set)
    }

    pub(super) fn push_selected_label_volume(
        &self,
        root: &Path,
        data: &DatasetFeatures,
        request: &SelectedLabel3dRequest,
        spacing_xyz: [f64; 3],
        set: &mut MarkerSet,
    ) -> Result<(), String> {
        const MAX_SCAN_VOXELS: u64 = 16 * 1024 * 1024;
        if !request.all && request.selections.is_empty() {
            return Ok(());
        }
        Self::validate_feature_name(&request.name)?;
        let label = data
            .labels
            .iter()
            .find(|label| label.name == request.name)
            .ok_or_else(|| format!("unknown label layer {}", request.name))?;
        let resolver = LabelIdentityResolver {
            store: self,
            root,
            data,
            label,
        };
        let metadata = resolver.graph().metadata();
        let display_domain = &metadata.default_display_domain;
        let color_domain = request.color_domain.as_ref().unwrap_or(display_domain);
        resolver
            .graph()
            .path(display_domain, color_domain)
            .map_err(|error| error.to_string())?;
        let alpha = (request.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        let mut stored_to_palette = HashMap::<u64, u32>::new();
        let mut display_to_palette = HashMap::<u64, u32>::new();
        let mut palette = Vec::<[u8; 4]>::with_capacity(request.selections.len());
        for selection in &request.selections {
            if selection.id == 0 && selection.entity.is_none() {
                continue;
            }
            let target = selection.entity.clone().unwrap_or_else(|| EntityKey {
                domain: metadata.default_display_domain.clone(),
                id: match metadata.domains[&metadata.default_display_domain].scope {
                    IdScope::Dataset => ScopedId::dataset(selection.id),
                    IdScope::Timepoint => ScopedId::at_time(request.t, selection.id),
                },
            });
            let surface_color = if let Some(color) = selection.color {
                color
            } else {
                let display = if &target.domain == display_domain {
                    Some(target.clone())
                } else {
                    resolver
                        .resolve(target.clone(), display_domain)
                        .map_err(|error| error.to_string())?
                };
                display
                    .and_then(|display| {
                        let display_id = display.id.local_id;
                        if color_domain == display_domain {
                            return Some(label.colors.get(&display_id).copied().unwrap_or_else(
                                || hashed_domain_color(display_domain, display_id),
                            ));
                        }
                        resolver
                            .resolve(display, color_domain)
                            .ok()
                            .flatten()
                            .map(|colored| hashed_domain_color(color_domain, colored.id.local_id))
                    })
                    .unwrap_or_else(|| hashed_domain_color(display_domain, selection.id))[..3]
                    .try_into()
                    .expect("an RGBA label colour has three RGB components")
            };
            let members = resolver
                .members(target, &metadata.stored_domain)
                .map_err(|error| error.to_string())?;
            if let Some(expected) = &selection.identity_generation {
                if expected != &members.generation {
                    return Err(format!(
                        "selected label identity generation changed: supplied {}, current {}",
                        serde_json::to_string(expected).unwrap_or_default(),
                        serde_json::to_string(&members.generation).unwrap_or_default()
                    ));
                }
            }
            let palette_index =
                u32::try_from(palette.len() + 1).map_err(|_| "label palette exceeds u32")?;
            palette.push([surface_color[0], surface_color[1], surface_color[2], alpha]);
            for member in members.members {
                if member.id.timepoint.is_none_or(|time| time == request.t) {
                    // Overlapping typed identities use the first selected identity's colour.
                    stored_to_palette
                        .entry(member.id.local_id)
                        .or_insert(palette_index);
                }
            }
        }
        if !request.all && stored_to_palette.is_empty() {
            return Ok(());
        }
        let level = label
            .levels
            .iter()
            .position(|shape| {
                shape
                    .iter()
                    .try_fold(1_u64, |total, extent| total.checked_mul(u64::from(*extent)))
                    .is_some_and(|total| total <= MAX_SCAN_VOXELS)
            })
            .ok_or("selected label preview exceeds the sixteen-million-voxel budget even at the coarsest level; build a label pyramid")?;
        let shape = label.levels[level];
        let plane_len = (shape[0] as usize)
            .checked_mul(shape[1] as usize)
            .ok_or("selected label plane is too large")?;
        let volume_len = plane_len
            .checked_mul(shape[2] as usize)
            .ok_or("selected label volume is too large")?;
        let mut palette_indices = vec![0_u32; volume_len];
        let mut occupied_min_xyz = shape;
        let mut occupied_max_xyz = [0_u32; 3];
        for z in 0..shape[2] {
            let (mut ids, width, height) =
                self.read_label_region(label, level, 0, 0, shape[0], shape[1], z, request.t)?;
            if width != shape[0] || height != shape[1] || ids.len() != plane_len {
                return Err("selected label plane has an unexpected shape".into());
            }
            if label.segment_map.is_none() && label.region_graph.is_none() {
                self.dense_label_edits.apply_plane(
                    self,
                    root,
                    label,
                    OrthogonalPlane::Xy,
                    level,
                    [0, 0],
                    [shape[0], shape[1]],
                    z,
                    request.t,
                    &mut ids,
                )?;
            }
            // Resolve the complete plane against one refreshed segment-map snapshot. The old
            // per-new-ID path re-statted the map for every distinct supervoxel and could spend
            // minutes preparing an otherwise bounded 3-D preview.
            let display_ids = if request.all && &metadata.stored_domain != display_domain {
                let mut display = ids.clone();
                resolver.resolve_tile_ids(&mut display, display_domain, request.t)?;
                Some(display)
            } else {
                None
            };
            let start = z as usize * plane_len;
            for (offset, id) in ids.into_iter().enumerate() {
                let palette_index = if request.all && id != 0 {
                    if let Some(index) = stored_to_palette.get(&id) {
                        *index
                    } else {
                        let display_id = display_ids.as_ref().map_or(id, |display| display[offset]);
                        let index = if display_id != 0 {
                            if let Some(index) = display_to_palette.get(&display_id) {
                                *index
                            } else {
                                let color = if color_domain == display_domain {
                                    label.colors.get(&display_id).copied().unwrap_or_else(|| {
                                        hashed_domain_color(display_domain, display_id)
                                    })
                                } else {
                                    let display = EntityKey {
                                        domain: display_domain.clone(),
                                        id: match metadata.domains[display_domain].scope {
                                            IdScope::Dataset => ScopedId::dataset(display_id),
                                            IdScope::Timepoint => {
                                                ScopedId::at_time(request.t, display_id)
                                            }
                                        },
                                    };
                                    resolver
                                        .resolve(display.clone(), color_domain)
                                        .map_err(|error| error.to_string())?
                                        .map(|colored| {
                                            hashed_domain_color(color_domain, colored.id.local_id)
                                        })
                                        .unwrap_or_else(|| {
                                            hashed_domain_color(display_domain, display_id)
                                        })
                                };
                                let index = u32::try_from(palette.len() + 1)
                                    .map_err(|_| "label palette exceeds u32")?;
                                palette.push([color[0], color[1], color[2], alpha]);
                                display_to_palette.insert(display_id, index);
                                index
                            }
                        } else {
                            0
                        };
                        index
                    }
                } else {
                    stored_to_palette.get(&id).copied().unwrap_or(0)
                };
                if palette_index != 0 {
                    palette_indices[start + offset] = palette_index;
                    let xyz = [offset as u32 % shape[0], offset as u32 / shape[0], z];
                    for axis in 0..3 {
                        occupied_min_xyz[axis] = occupied_min_xyz[axis].min(xyz[axis]);
                        occupied_max_xyz[axis] = occupied_max_xyz[axis].max(xyz[axis] + 1);
                    }
                }
            }
        }
        let scale_xyz = [
            label.levels[0][0] as f64 / shape[0].max(1) as f64,
            label.levels[0][1] as f64 / shape[1].max(1) as f64,
            label.levels[0][2] as f64 / shape[2].max(1) as f64,
        ];
        set.masks.push(MaskVolume {
            cache_id: NEXT_MASK_CACHE_ID.fetch_add(1, Ordering::Relaxed).max(1),
            placement: newvolim_protocol::RigidPlacement::new(
                [0., 0., 0., 1.],
                std::array::from_fn(|d| -0.5 * scale_xyz[d] * spacing_xyz[d]),
            )?,
            dimensions_xyz: shape,
            occupied_min_xyz,
            occupied_max_xyz,
            voxel_size_xyz: std::array::from_fn(|axis| {
                (scale_xyz[axis] * spacing_xyz[axis]) as f32
            }),
            occupancy: Vec::new().into(),
            palette_indices: palette_indices.into(),
            rgba: palette.first().copied().unwrap_or([255, 255, 255, 220]),
            palette: palette.into(),
            shaded: request.shaded,
            surface_only: request.surface_only,
            exclude_volume_boundary: request.exclude_volume_boundary,
        });
        Ok(())
    }

    pub(super) fn build_object_markers(
        &self,
        root: &Path,
        data: &DatasetFeatures,
        requests: &[ObjectOverlayRequest],
        spacing_xyz: [f64; 3],
        budget: usize,
    ) -> Result<MarkerSet, String> {
        let mut selections = Vec::with_capacity(requests.len());
        for request in requests {
            let table = Self::table(data, &request.name)?;
            let mut rows = self.matching_rows(
                root,
                table,
                request.bounds,
                request.toggled_only,
                request.gate.as_ref(),
                request.t,
            )?;
            if let Some(selected_id) = request.selected_id {
                match table.rows_by_id.get(&selected_id).copied() {
                    Some(selected_row) => rows.retain(|row| *row == selected_row),
                    None => rows.clear(),
                }
            }
            selections.push((table, rows));
        }
        let total: usize = selections.iter().map(|(_, rows)| rows.len()).sum();
        let threshold = decimation_threshold(total, budget);
        let voxel_volume = spacing_xyz[0] * spacing_xyz[1] * spacing_xyz[2];
        let mut set = MarkerSet::default();
        for ((table, rows), request) in selections.into_iter().zip(requests) {
            let opacity = request.opacity.clamp(0.0, 1.0);
            let color_values = request
                .color_by
                .and_then(|column| table.columns.get(column))
                .and_then(|(_, values)| values.as_numbers());
            let categorical_domain = request.color_by.and_then(|column| {
                let column_name = &table.columns.get(column)?.0;
                let tracking = table.tracking.as_ref()?;
                let role = if column_name == &tracking.track_column {
                    "track"
                } else if column_name == "lineage_id" {
                    "lineage"
                } else {
                    return None;
                };
                let label_name = tracking.label.as_deref()?;
                data.labels
                    .iter()
                    .find(|label| label.name == label_name)?
                    .identity_graph
                    .as_ref()?
                    .metadata()
                    .domains
                    .iter()
                    .find_map(|(domain, description)| {
                        (description.role == role).then_some(domain.clone())
                    })
            });
            let size_values = request
                .size_by
                .and_then(|column| table.columns.get(column))
                .and_then(|(_, values)| values.as_numbers());
            let radius_pixels = request
                .radius_pixels
                .filter(|radius| radius.is_finite() && *radius >= 0.0)
                .unwrap_or(3.0);
            let before = set.points.len();
            for &row in &rows {
                if threshold.is_some_and(|threshold| decimation_key(table, row) >= threshold) {
                    continue;
                }
                if set.points.len() >= budget {
                    break;
                }
                let categorical = request
                    .categorical
                    .then_some(color_values)
                    .flatten()
                    .map(|values| values[row])
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .map(|value| {
                        let [r, g, b, _] = categorical_domain.as_ref().map_or_else(
                            || hashed_color(value as u64),
                            |domain| hashed_domain_color(domain, value as u64),
                        );
                        [r, g, b]
                    });
                let color = categorical
                    .or_else(|| {
                        color_values
                            .and_then(|values| request.color_range.zip(Some(values[row])))
                            .filter(|(_, value)| value.is_finite())
                            .map(|([lo, hi], value)| {
                                object_measurement_color(if hi > lo {
                                    (value - lo) / (hi - lo)
                                } else {
                                    0.5
                                })
                            })
                    })
                    .unwrap_or(request.color);
                let radius_world = size_values
                    .map(|values| values[row])
                    .filter(|count| count.is_finite() && *count > 0.0)
                    .map(|count| (3.0 * count * voxel_volume / (4.0 * std::f64::consts::PI)).cbrt())
                    .unwrap_or(0.0);
                let [z, y, x] = table.positions[row];
                set.points.push(MarkerPoint {
                    position_zyx: [
                        (z * spacing_xyz[2]) as f32,
                        (y * spacing_xyz[1]) as f32,
                        (x * spacing_xyz[0]) as f32,
                    ],
                    radius_world: radius_world as f32,
                    radius_pixels: if size_values.is_some() {
                        radius_pixels.min(1.0)
                    } else {
                        radius_pixels
                    },
                    rgba: [
                        color[0],
                        color[1],
                        color[2],
                        (opacity * 255.0).round() as u8,
                    ],
                });
            }
            set.layers.push(MarkerLayerStats {
                total: rows.len() as u64,
                shown: (set.points.len() - before) as u64,
            });
        }
        for request in requests {
            if let (Some(trails), Some(t)) = (&request.trails, request.t) {
                self.push_trail_segments(root, request, trails, t, spacing_xyz, &mut set)?;
            }
        }
        Ok(set)
    }

    /// The trails of one tracking overlay as 3D segments, coloured like its categorical track
    /// markers and fading with distance in time from `t`, as the 2D overlay draws them.
    pub(super) fn push_trail_segments(
        &self,
        root: &Path,
        request: &ObjectOverlayRequest,
        trails: &newvolim_protocol::TrailOverlay,
        t: u32,
        spacing_xyz: [f64; 3],
        set: &mut MarkerSet,
    ) -> Result<(), String> {
        let response = self.tracking_trails(
            root,
            &request.name,
            t,
            trails.back,
            trails.forward,
            request.bounds,
            trails.drift,
            trails.max_tracks as usize,
            trails.only.as_deref(),
            trails.any_time,
        )?;
        let window = f64::from(trails.back.max(trails.forward) + 1);
        let place = |p: &[f64; 4]| {
            [
                (p[1] * spacing_xyz[2]) as f32,
                (p[2] * spacing_xyz[1]) as f32,
                (p[3] * spacing_xyz[0]) as f32,
            ]
        };
        let fade = |times: &[f64]| {
            let distance = times
                .iter()
                .map(|time| (time - f64::from(t)).abs())
                .fold(0.0, f64::max);
            (1.0 - distance / window).clamp(0.15, 1.0)
        };
        let width_pixels = trails.width_pixels.clamp(0.5, 16.0);
        for segment in &response.segments {
            let [r, g, b, _] = hashed_color(segment.track);
            for pair in segment.points.windows(2) {
                let rgba = [
                    r,
                    g,
                    b,
                    (fade(&[pair[0][0], pair[1][0]])
                        * f64::from(request.opacity.clamp(0.0, 1.0))
                        * 255.0)
                        .round() as u8,
                ];
                // Gaps are dashed, as in 2D: an odd number of pieces, every other one drawn,
                // about two voxels each.
                let pieces = if segment.kind == Some(3) {
                    let length = ((pair[1][1] - pair[0][1]).powi(2)
                        + (pair[1][2] - pair[0][2]).powi(2)
                        + (pair[1][3] - pair[0][3]).powi(2))
                    .sqrt();
                    ((length / 2.0).round() as usize).clamp(3, 21) | 1
                } else {
                    1
                };
                let (from, to) = (place(&pair[0]), place(&pair[1]));
                let lerp = |f: f32| std::array::from_fn(|i| from[i] + (to[i] - from[i]) * f);
                for piece in (0..pieces).step_by(2) {
                    set.segments.push(MarkerSegment {
                        from_zyx: lerp(piece as f32 / pieces as f32),
                        to_zyx: lerp((piece + 1) as f32 / pieces as f32),
                        width_pixels,
                        rgba,
                    });
                }
            }
        }
        // Divisions and merges as fixed-size dots after the overlay's markers (they are not
        // counted in its marker stats).
        for event in &response.events {
            let [r, g, b] = trail_event_color(event.kind);
            set.points.push(MarkerPoint {
                position_zyx: place(&event.at),
                radius_world: 0.0,
                radius_pixels: (width_pixels * 2.5).max(4.0),
                rgba: [
                    r,
                    g,
                    b,
                    (fade(&[event.at[0]]) * f64::from(request.opacity.clamp(0.0, 1.0)) * 255.0)
                        .round() as u8,
                ],
            });
        }
        Ok(())
    }

    /// Rows of one table inside `bounds` that pass review mode and gate, in grid order. With
    /// `time` set, a timed table contributes only that timepoint's rows; a timeless table is
    /// unaffected.
    pub(super) fn matching_rows(
        &self,
        root: &Path,
        table: &ObjectTable,
        bounds: [f64; 6],
        toggled_only: bool,
        gate: Option<&GateDefinition>,
        time: Option<u32>,
    ) -> Result<Vec<usize>, String> {
        let frame = time.zip(table.times.as_deref());
        let review = self.review(root, table)?;
        let gate = gate.map(|gate| Self::gate_mask(table, gate)).transpose()?;
        let mut rows = Vec::new();
        for row in table
            .grid
            .candidates(bounds[2], bounds[3], bounds[0], bounds[1])
            .map(|v| v as usize)
        {
            let p = &table.positions[row];
            if frame.is_some_and(|(t, times)| times[row] != t) {
                continue;
            }
            let (toggled, deleted) = logical_review_flags(table, &review, row);
            if deleted || (toggled_only && !toggled) || gate.as_ref().is_some_and(|mask| !mask[row])
            {
                continue;
            }
            if p[2] >= bounds[0]
                && p[2] <= bounds[1]
                && p[1] >= bounds[2]
                && p[1] <= bounds[3]
                && (!table.has_z || (p[0] >= bounds[4] && p[0] <= bounds[5]))
            {
                rows.push(row);
            }
        }
        Ok(rows)
    }

    pub(super) fn label_review_name(name: &str) -> String {
        format!("label--{name}")
    }

    pub(super) fn load_sparse_review(&self, root: &Path, name: &str) -> Result<ReviewDisk, String> {
        let directory = self.review_dir(root, name);
        if directory.join("zarr.json").is_file() {
            Self::read_review_zarr(&directory)
        } else {
            Ok(ReviewDisk::default())
        }
    }

    pub fn label_review_summary(&self, root: &Path, name: &str) -> Result<ReviewSummary, String> {
        Self::validate_feature_name(name)?;
        let data = self.dataset(root)?;
        if !data.labels.iter().any(|label| label.name == name) {
            return Err("unknown label layer".into());
        }
        let review = self.load_sparse_review(root, &Self::label_review_name(name))?;
        let deleted = review
            .states
            .values()
            .chain(review.scoped_states.values())
            .filter(|state| state.deleted == Some(true))
            .count();
        let recently_deleted = review
            .deleted_order
            .iter()
            .copied()
            .filter(|id| {
                review
                    .states
                    .get(id)
                    .is_some_and(|state| state.deleted == Some(true))
            })
            .take(20)
            .collect();
        Ok(ReviewSummary {
            revision: review.revision,
            total: 0,
            toggled: 0,
            deleted,
            reviewable: true,
            recently_deleted,
            can_undo: false,
            total_known: false,
            domain: review.domain.clone().or_else(|| {
                data.labels
                    .iter()
                    .find(|label| label.name == name)
                    .and_then(|label| label.identity_graph.as_ref())
                    .map(|graph| graph.metadata().default_display_domain.clone())
            }),
        })
    }

    pub fn label_review_item(
        &self,
        root: &Path,
        name: &str,
        id: u64,
    ) -> Result<serde_json::Value, String> {
        let review = self.load_sparse_review(root, &Self::label_review_name(name))?;
        let state = review.states.get(&id).copied().unwrap_or_default();
        Ok(
            serde_json::json!({"id": id, "toggled": state.toggled.unwrap_or(true), "deleted": state.deleted.unwrap_or(false), "revision": review.revision}),
        )
    }

    pub fn mutate_label_review(
        &self,
        root: &Path,
        name: &str,
        mutation: ReviewMutation,
    ) -> Result<ReviewSummary, String> {
        Self::validate_feature_name(name)?;
        if mutation.ids.iter().any(|id| *id == 0) {
            return Err("label ID zero is background".into());
        }
        let key = Self::label_review_name(name);
        let _lock = self.lock_review(root, &key)?;
        let current = self.load_sparse_review(root, &key)?;
        if current.revision != mutation.expected_revision {
            return Err(format!(
                "review revision conflict: expected {}, current {}",
                mutation.expected_revision, current.revision
            ));
        }
        let mut next = current;
        if matches!(mutation.operation, ReviewOperation::Undo) {
            return Err("there is no gate application to undo".into());
        }
        let label = self
            .dataset(root)?
            .labels
            .iter()
            .find(|label| label.name == name)
            .cloned()
            .ok_or("unknown label layer")?;
        let domain = label
            .identity_graph
            .as_ref()
            .expect("discovered labels have an identity graph")
            .metadata()
            .default_display_domain
            .clone();
        let scope = label.identity_graph.as_ref().unwrap().metadata().domains[&domain].scope;
        let ids: Vec<ScopedId> = if mutation.entities.is_empty() {
            if scope == IdScope::Timepoint && !mutation.ids.is_empty() {
                return Err(
                    "timepoint-scoped label reviews require typed entities with a timepoint".into(),
                );
            }
            mutation.ids.into_iter().map(ScopedId::dataset).collect()
        } else {
            mutation
                .entities
                .into_iter()
                .map(|entity| {
                    if entity.domain != domain {
                        return Err(format!(
                            "review entity domain {} does not match {}",
                            entity.domain, domain
                        ));
                    }
                    Ok(entity.id)
                })
                .collect::<Result<Vec<_>, String>>()?
        };
        next.domain = Some(domain);
        for id in ids {
            if id.local_id == 0 {
                return Err("label ID zero is background".into());
            }
            let state = if id.timepoint.is_some() {
                next.scoped_states.entry(id).or_default()
            } else {
                next.states.entry(id.local_id).or_default()
            };
            match mutation.operation {
                ReviewOperation::Include => state.toggled = Some(true),
                ReviewOperation::Exclude => state.toggled = Some(false),
                ReviewOperation::Delete => state.deleted = Some(true),
                ReviewOperation::Restore => state.deleted = Some(false),
                ReviewOperation::Undo => unreachable!(),
            }
            if matches!(mutation.operation, ReviewOperation::Delete) {
                next.deleted_order
                    .retain(|existing| *existing != id.local_id);
                next.deleted_order.insert(0, id.local_id);
            }
            if matches!(mutation.operation, ReviewOperation::Restore) {
                next.deleted_order
                    .retain(|existing| *existing != id.local_id);
            }
        }
        next.revision = next.revision.wrapping_add(1);
        self.write_review_zarr(root, &key, &next)?;
        self.label_review_summary(root, name)
    }
    pub fn with_state_root(state_root: Option<PathBuf>) -> Self {
        Self {
            state_root: state_root.map(Arc::new),
            ..Self::default()
        }
    }

    pub(super) fn dataset(&self, root: &Path) -> Result<Arc<DatasetFeatures>, String> {
        let key = root.to_owned();
        let slot = {
            let mut datasets = self
                .datasets
                .lock()
                .map_err(|_| "feature cache lock was poisoned")?;
            if let Some(slot) = datasets.get_cloned(&key) {
                slot
            } else {
                let slot = Arc::new(Mutex::new(None));
                datasets.insert(key, slot.clone());
                slot
            }
        };
        // Discovery parses complete measurement tables. Serialize only callers for this exact
        // dataset; unrelated datasets continue on their own slots. The Arc snapshot remains
        // valid if its LRU entry is evicted while an in-flight request uses it.
        let mut state = slot
            .lock()
            .map_err(|_| "dataset feature slot was poisoned")?;
        if let Some(found) = state.as_ref() {
            return Ok(found.clone());
        }
        let mut loaded = discover(root)?;
        self.apply_tracking_identity_overlays(root, &mut loaded)?;
        let loaded = Arc::new(loaded);
        *state = Some(loaded.clone());
        Ok(loaded)
    }

    pub(super) fn tracking_identity_path(&self, root: &Path, name: &str) -> PathBuf {
        self.state_dataset_dir(root)
            .map(|state| {
                state
                    .join("tracking")
                    .join(name)
                    .join("identity-state.json")
            })
            .unwrap_or_else(|| root.join("tracking").join(name).join("identity-state.json"))
    }

    pub(super) fn source_tracking_identity_path(root: &Path, name: &str) -> PathBuf {
        root.join("tracking").join(name).join("identity-state.json")
    }

    pub(super) fn apply_tracking_identity_overlays(
        &self,
        root: &Path,
        data: &mut DatasetFeatures,
    ) -> Result<(), String> {
        for set in &mut data.tracking {
            let sidecar = self.tracking_identity_path(root, &set.detections);
            let source = Self::source_tracking_identity_path(root, &set.detections);
            let path = if sidecar.is_file() { &sidecar } else { &source };
            if !path.is_file() {
                continue;
            }
            let state: TrackingIdentityState = serde_json::from_slice(
                &fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?,
            )
            .map_err(|error| format!("{}: {error}", path.display()))?;
            let table = data
                .objects
                .iter()
                .find(|table| table.name == set.detections)
                .ok_or("tracking detections table disappeared")?;
            let ids = table
                .ids
                .as_ref()
                .ok_or("tracking detections table has no IDs")?;
            Arc::make_mut(set).apply_identity_state(ids, &state)?;
        }
        for table in &mut data.objects {
            if let Some(set) = data
                .tracking
                .iter()
                .find(|set| set.detections == table.name)
            {
                table.tracking = Some(set.clone());
            }
        }
        Ok(())
    }

    pub(super) fn synthesize_tracking_identity(
        set: &crate::tracking::TrackingSet,
        ids: &[u64],
    ) -> Result<TrackingIdentityState, String> {
        let track_of_detection = ids
            .iter()
            .enumerate()
            .map(|(row, id)| {
                Ok((
                    ScopedId::at_time(set.time_of_row[row], *id),
                    *set.track_of_row.get(row).ok_or("tracking row is missing")?,
                ))
            })
            .collect::<Result<BTreeMap<_, _>, String>>()?;
        let mut links = BTreeMap::new();
        for node in set.tracks.values() {
            for pair in node.rows.windows(2) {
                links.insert(
                    (
                        ScopedId::at_time(set.time_of_row[pair[0]], ids[pair[0]]),
                        ScopedId::at_time(set.time_of_row[pair[1]], ids[pair[1]]),
                    ),
                    crate::tracking::KIND_CONTINUE,
                );
            }
            let Some(&last) = node.rows.last() else {
                continue;
            };
            for edge in &node.children {
                let Some(&first) = set
                    .tracks
                    .get(&edge.track)
                    .and_then(|child| child.rows.first())
                else {
                    continue;
                };
                links.insert(
                    (
                        ScopedId::at_time(set.time_of_row[last], ids[last]),
                        ScopedId::at_time(set.time_of_row[first], ids[first]),
                    ),
                    edge.kind,
                );
            }
        }
        TrackingIdentityState::new(track_of_detection, set.lineage_of_track.clone(), links)
            .map_err(|error| error.to_string())
    }

    pub fn mutate_tracking_identity(
        &self,
        root: &Path,
        name: &str,
        request: TrackingEditRequest,
    ) -> Result<TrackingEditResponse, String> {
        Self::validate_feature_name(name)?;
        let data = self.dataset(root)?;
        let set = data
            .tracking
            .iter()
            .find(|set| set.detections == name)
            .ok_or("unknown tracking result")?;
        let table = Self::table(&data, name)?;
        let ids = table.ids.as_ref().ok_or("tracking table has no IDs")?;
        let target = self.tracking_identity_path(root, name);
        let directory = target.parent().expect("identity state has parent");
        fs::create_dir_all(directory).map_err(|error| error.to_string())?;
        let lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(directory.join(".identity.lock"))
            .map_err(|error| error.to_string())?;
        FileExt::lock_exclusive(&lock).map_err(|error| error.to_string())?;
        let source = Self::source_tracking_identity_path(root, name);
        let mut state = if target.is_file() {
            serde_json::from_slice(&fs::read(&target).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?
        } else if source.is_file() {
            serde_json::from_slice(&fs::read(source).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?
        } else {
            Self::synthesize_tracking_identity(set, ids)?
        };
        let transaction_id = request.transaction_id;
        let mut edit = state
            .apply(request.expected_revision, request.operation)
            .map_err(|error| error.to_string())?;
        edit.transaction_id = transaction_id;
        let temporary = directory.join(".identity-state.tmp");
        fs::write(
            &temporary,
            serde_json::to_vec_pretty(&state).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        fs::rename(temporary, &target).map_err(|error| error.to_string())?;
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(directory.join("identity-edits.jsonl"))
            .map_err(|error| error.to_string())?;
        serde_json::to_writer(&mut log, &edit).map_err(|error| error.to_string())?;
        log.write_all(b"\n").map_err(|error| error.to_string())?;
        log.sync_all().map_err(|error| error.to_string())?;
        drop(data);
        self.invalidate(root)?;
        Ok(TrackingEditResponse {
            revision: state.revision,
            edit,
        })
    }

    pub fn manifest(&self, root: &Path) -> Result<FeatureManifest, String> {
        let data = self.dataset(root)?;
        let content_revision = crate::published_scientific_revision("", root)?;
        let segmentations = segmentation_summaries(root, &data);
        let labels = data
            .labels
            .iter()
            .map(|label| {
                let resolver = LabelIdentityResolver {
                    store: self,
                    root,
                    data: &data,
                    label,
                };
                let metadata = resolver.graph().metadata();
                let mut identity_generations = BTreeMap::new();
                for domain in metadata.domains.keys() {
                    let Ok(path) = resolver.graph().path(&metadata.stored_domain, domain) else {
                        continue;
                    };
                    let generation = resolver
                        .graph()
                        .generation(&path, |relation| resolver.relation_revision(relation))
                        .map_err(|error| error.to_string())?;
                    identity_generations.insert(domain.clone(), generation);
                }
                Ok(LabelSummary {
                    name: label.name.clone(),
                    content_revision: content_revision.clone(),
                    shape_xyz: label.levels[0],
                    levels: label.levels.clone(),
                    has_color_table: !label.colors.is_empty(),
                    timepoints: label.timepoints,
                    has_segment_map: label.segment_map.is_some(),
                    has_region_graph: label.region_graph.is_some(),
                    identity_graph: Some(metadata.clone()),
                    identity_generations,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(FeatureManifest {
            labels,
            objects: data
                .objects
                .iter()
                .map(|table| {
                    let mut summary = table.summary();
                    summary.content_revision = content_revision.clone();
                    for column in &mut summary.columns {
                        column.feature = data
                            .feature_metadata
                            .get(&(table.name.clone(), column.name.clone()))
                            .cloned();
                    }
                    summary
                })
                .collect(),
            tables: data.tables.iter().map(MeasurementTable::summary).collect(),
            segmentations,
            tracking: data.tracking.iter().map(|set| set.summary()).collect(),
        })
    }

    /// Refuse a tile URL whose identity generation no longer names the current relation state.
    /// The token is exact JSON rather than a hash, so diagnostics identify the changed relation.
    #[cfg(test)]
    pub fn validate_identity_generation(
        &self,
        root: &Path,
        name: &str,
        color_domain: Option<&DomainId>,
        supplied: Option<&ngff_label_map::Generation>,
    ) -> Result<(), String> {
        let Some(supplied) = supplied else {
            return Ok(());
        };
        let data = self.dataset(root)?;
        let label = data
            .labels
            .iter()
            .find(|label| label.name == name)
            .ok_or_else(|| format!("unknown label layer {name}"))?;
        let resolver = LabelIdentityResolver {
            store: self,
            root,
            data: &data,
            label,
        };
        let metadata = resolver.graph().metadata();
        let target = color_domain.unwrap_or(&metadata.default_display_domain);
        let path = resolver
            .graph()
            .path(&metadata.stored_domain, target)
            .map_err(|error| error.to_string())?;
        let current = resolver
            .graph()
            .generation(&path, |relation| resolver.relation_revision(relation))
            .map_err(|error| error.to_string())?;
        if *supplied != current {
            return Err(format!(
                "stale identity generation: supplied {}, current {}",
                serde_json::to_string(&supplied).unwrap_or_default(),
                serde_json::to_string(&current).unwrap_or_default()
            ));
        }
        Ok(())
    }

    /// This dataset's directory in the server state root, when one is configured. Edits go
    /// there instead of into the dataset (which may be read-only).
    pub(super) fn state_dataset_dir(&self, root: &Path) -> Option<PathBuf> {
        let state_root = self.state_root.as_ref()?;
        let canonical = root.canonicalize().unwrap_or_else(|_| root.to_owned());
        let mut hash = 0xcbf29ce484222325_u64;
        for byte in canonical.to_string_lossy().as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        Some(state_root.join(format!("{hash:016x}")))
    }

    pub(super) fn review_dir(&self, root: &Path, name: &str) -> PathBuf {
        if let Some(dataset) = self.state_dataset_dir(root) {
            dataset.join(name).join("default")
        } else {
            root.join("tables").join(name).join("reviews/default")
        }
    }

    pub(super) fn review_path(&self, root: &Path, name: &str) -> PathBuf {
        self.review_dir(root, name).join("review.json")
    }

    pub(super) fn lock_review(&self, root: &Path, name: &str) -> Result<File, String> {
        let directory = self.review_dir(root, name);
        let parent = directory.parent().ok_or("review path has no parent")?;
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(parent.join("default.lock"))
            .map_err(|error| error.to_string())?;
        FileExt::lock_exclusive(&lock).map_err(|error| error.to_string())?;
        Ok(lock)
    }

    pub(super) fn load_review_disk(
        &self,
        root: &Path,
        table: &ObjectTable,
    ) -> Result<ReviewDisk, String> {
        let directory = self.review_dir(root, &table.name);
        let legacy = self.review_path(root, &table.name);
        if !directory.exists() {
            if let Some(parent) = directory.parent() {
                if let Ok(children) = fs::read_dir(parent) {
                    if let Some(backup) =
                        children.flatten().map(|entry| entry.path()).find(|path| {
                            path.file_name()
                                .and_then(|name| name.to_str())
                                .is_some_and(|name| {
                                    name.starts_with(".default.") && name.ends_with(".bak")
                                })
                        })
                    {
                        fs::rename(backup, &directory).map_err(|error| error.to_string())?;
                    }
                }
            }
        }
        let mut review = if directory.join("zarr.json").is_file() {
            Self::read_review_zarr(&directory)?
        } else if legacy.is_file() {
            serde_json::from_slice(&fs::read(&legacy).map_err(|e| e.to_string())?)
                .map_err(|e| format!("read {}: {e}", legacy.display()))?
        } else if self.state_root.is_some()
            && root
                .join("tables")
                .join(&table.name)
                .join("reviews/default/zarr.json")
                .is_file()
        {
            // Preserve review state created before sidecars became the server default. The next
            // successful mutation writes it to the configured state directory.
            Self::read_review_zarr(
                &root
                    .join("tables")
                    .join(&table.name)
                    .join("reviews/default"),
            )?
        } else {
            ReviewDisk::default()
        };
        rebuild_review_bitsets(table, &mut review);
        Ok(review)
    }

    pub(super) fn read_review_zarr(path: &Path) -> Result<ReviewDisk, String> {
        let metadata: serde_json::Value = serde_json::from_slice(
            &fs::read(path.join("zarr.json")).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let revision = metadata
            .pointer("/attributes/revision")
            .and_then(|value| value.as_u64())
            .unwrap_or(0);
        let domain = metadata
            .pointer("/attributes/domain")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| format!("invalid review identity domain: {error}"))?;
        let deleted_order = metadata
            .pointer("/attributes/recently_deleted")
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or_default();
        let undo_states = metadata
            .pointer("/attributes/undo_states")
            .and_then(|value| serde_json::from_value(value.clone()).ok());
        let ids = fs::read(path.join("ids/c/0")).map_err(|error| error.to_string())?;
        let toggled = fs::read(path.join("toggled/c/0")).map_err(|error| error.to_string())?;
        let deleted = fs::read(path.join("deleted/c/0")).map_err(|error| error.to_string())?;
        let timepoints = fs::read(path.join("timepoints/c/0")).ok();
        if ids.len() % 8 != 0 || toggled.len() != ids.len() / 8 || deleted.len() != ids.len() / 8 {
            return Err("review Zarr arrays have inconsistent lengths".into());
        }
        let mut states = HashMap::with_capacity(toggled.len());
        let mut scoped_states = HashMap::new();
        for (row, bytes) in ids.chunks_exact(8).enumerate() {
            let id = u64::from_le_bytes(bytes.try_into().expect("eight-byte ID"));
            let flags = ReviewFlags {
                toggled: Some(toggled[row] != 0),
                deleted: Some(deleted[row] != 0),
            };
            let timepoint = timepoints.as_ref().and_then(|bytes| {
                bytes
                    .get(row * 4..row * 4 + 4)
                    .map(|bytes| u32::from_le_bytes(bytes.try_into().expect("four-byte time")))
                    .filter(|time| *time != u32::MAX)
            });
            if let Some(timepoint) = timepoint {
                scoped_states.insert(ScopedId::at_time(timepoint, id), flags);
            } else {
                states.insert(id, flags);
            }
        }
        Ok(ReviewDisk {
            revision,
            domain,
            states,
            scoped_states,
            deleted_order,
            undo_states,
            toggled_dense: Vec::new(),
            deleted_dense: Vec::new(),
        })
    }

    pub(super) fn write_review_zarr(
        &self,
        root: &Path,
        name: &str,
        review: &ReviewDisk,
    ) -> Result<(), String> {
        let target = self.review_dir(root, name);
        let parent = target.parent().ok_or("review path has no parent")?;
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let temporary = parent.join(format!(".default.{}.tmp", std::process::id()));
        if temporary.exists() {
            fs::remove_dir_all(&temporary).map_err(|error| error.to_string())?;
        }
        fs::create_dir_all(&temporary).map_err(|error| error.to_string())?;
        fs::write(
            temporary.join("zarr.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "zarr_format": 3,
                "node_type": "group",
                "attributes": {"revision": review.revision, "review": "default", "version": 2, "domain": review.domain, "recently_deleted": review.deleted_order, "undo_states": review.undo_states}
            }))
            .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let mut rows = review
            .states
            .iter()
            .map(|(id, flags)| (ScopedId::dataset(*id), flags))
            .chain(review.scoped_states.iter().map(|(id, flags)| (*id, flags)))
            .collect::<Vec<_>>();
        rows.sort_by_key(|(id, _)| *id);
        let ids = rows
            .iter()
            .flat_map(|(id, _)| id.local_id.to_le_bytes())
            .collect::<Vec<_>>();
        let timepoints = rows
            .iter()
            .flat_map(|(id, _)| id.timepoint.unwrap_or(u32::MAX).to_le_bytes())
            .collect::<Vec<_>>();
        let toggled = rows
            .iter()
            .map(|(_, flags)| u8::from(flags.toggled.unwrap_or(true)))
            .collect::<Vec<_>>();
        let deleted = rows
            .iter()
            .map(|(_, flags)| u8::from(flags.deleted.unwrap_or(false)))
            .collect::<Vec<_>>();
        let write_array = |name: &str, data_type: &str, bytes: &[u8]| -> Result<(), String> {
            let directory = temporary.join(name);
            fs::create_dir_all(directory.join("c")).map_err(|error| error.to_string())?;
            fs::write(
                directory.join("zarr.json"),
                serde_json::to_vec_pretty(&serde_json::json!({
                    "zarr_format": 3,
                    "node_type": "array",
                    "shape": [rows.len()],
                    "data_type": data_type,
                    "chunk_grid": {"name":"regular","configuration":{"chunk_shape":[rows.len().max(1)]}},
                    "chunk_key_encoding": {"name":"default","configuration":{"separator":"/"}},
                    "fill_value": 0,
                    "codecs": [{"name":"bytes","configuration":{"endian":"little"}}],
                    "attributes": {}
                }))
                .map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;
            fs::write(directory.join("c/0"), bytes).map_err(|error| error.to_string())
        };
        write_array("ids", "uint64", &ids)?;
        write_array("timepoints", "uint32", &timepoints)?;
        write_array("toggled", "bool", &toggled)?;
        write_array("deleted", "bool", &deleted)?;
        Self::sync_tree(&temporary)?;
        let backup = parent.join(format!(".default.{}.bak", std::process::id()));
        if backup.exists() {
            fs::remove_dir_all(&backup).map_err(|error| error.to_string())?;
        }
        if target.exists() {
            fs::rename(&target, &backup).map_err(|error| error.to_string())?;
        }
        if let Err(error) = fs::rename(&temporary, &target) {
            if backup.exists() {
                let _ = fs::rename(&backup, &target);
            }
            return Err(error.to_string());
        }
        if backup.exists() {
            fs::remove_dir_all(backup).map_err(|error| error.to_string())?;
        }
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub(super) fn sync_tree(path: &Path) -> Result<(), String> {
        for entry in fs::read_dir(path).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            if entry.path().is_dir() {
                Self::sync_tree(&entry.path())?;
            } else {
                File::open(entry.path())
                    .and_then(|file| file.sync_all())
                    .map_err(|error| error.to_string())?;
            }
        }
        File::open(path)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| error.to_string())
    }

    pub(super) fn review(&self, root: &Path, table: &ObjectTable) -> Result<ReviewDisk, String> {
        let key = (root.to_owned(), table.name.clone());
        if let Some(review) = self
            .reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?
            .get(&key)
            .cloned()
        {
            return Ok(review);
        }
        let review = self.load_review_disk(root, table)?;
        self.reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?
            .insert(key, review.clone());
        Ok(review)
    }

    pub(super) fn table<'a>(
        data: &'a DatasetFeatures,
        name: &str,
    ) -> Result<&'a ObjectTable, String> {
        data.objects
            .iter()
            .find(|table| table.name == name)
            .ok_or_else(|| "unknown object table".into())
    }

    pub(super) fn validate_feature_name(name: &str) -> Result<(), String> {
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
            Err("invalid segmentation name".into())
        } else {
            Ok(())
        }
    }

    pub(super) fn invalidate(&self, root: &Path) -> Result<(), String> {
        self.datasets
            .lock()
            .map_err(|_| "feature cache lock was poisoned")?
            .remove(&root.to_owned());
        self.markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .remove(&root.to_owned());
        self.reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?
            .retain(|(dataset, _), _| dataset != root);
        Ok(())
    }

    pub fn trash_segmentation(&self, root: &Path, name: &str) -> Result<TrashEntry, String> {
        Self::recover_trash(root)?;
        Self::validate_feature_name(name)?;
        let data = self.dataset(root)?;
        let result = segmentation_summaries(root, &data)
            .into_iter()
            .find(|result| result.name == name)
            .ok_or("segmentation result does not exist")?;
        let label_name = result.label;
        let object_name = result.objects;
        let label = label_name
            .as_ref()
            .map(|name| root.join("labels").join(name));
        let objects = object_name
            .as_ref()
            .map(|name| root.join("tables").join(name));
        if label.as_ref().is_none_or(|path| !path.exists())
            && objects.as_ref().is_none_or(|path| !path.exists())
        {
            return Err("segmentation result does not exist".into());
        }
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_millis();
        let id = format!("{stamp}-{name}");
        let temporary = root.join(".rozt-trash").join(format!(".{id}.tmp"));
        let final_path = root.join(".rozt-trash").join(&id);
        fs::create_dir_all(&temporary).map_err(|e| e.to_string())?;
        let entry = TrashEntry {
            id: id.clone(),
            name: name.into(),
            labels: label.as_ref().is_some_and(|path| path.exists()),
            objects: objects.as_ref().is_some_and(|path| path.exists()),
            label_name: label_name.clone(),
            object_name: object_name.clone(),
        };
        fs::write(
            temporary.join("entry.json"),
            serde_json::to_vec_pretty(&entry).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        let mut moved_label = false;
        if let Some(label) = label.as_ref().filter(|path| path.exists()) {
            fs::create_dir_all(temporary.join("labels")).map_err(|e| e.to_string())?;
            fs::rename(
                label,
                temporary
                    .join("labels")
                    .join(label_name.as_deref().expect("label name exists")),
            )
            .map_err(|e| e.to_string())?;
            moved_label = true;
        }
        let mut moved_objects = false;
        if let Some(objects) = objects.as_ref().filter(|path| path.exists()) {
            fs::create_dir_all(temporary.join("tables")).map_err(|e| e.to_string())?;
            if let Err(error) = fs::rename(
                objects,
                temporary
                    .join("tables")
                    .join(object_name.as_deref().expect("object name exists")),
            ) {
                if moved_label {
                    let _ = fs::rename(
                        temporary
                            .join("labels")
                            .join(label_name.as_deref().expect("label name exists")),
                        label.as_ref().expect("label path exists"),
                    );
                }
                let _ = fs::remove_dir_all(&temporary);
                return Err(error.to_string());
            }
            moved_objects = true;
        }
        let rollback = || {
            if moved_objects {
                if let (Some(source), Some(target)) = (
                    entry
                        .object_name
                        .as_ref()
                        .map(|name| temporary.join("tables").join(name)),
                    objects.as_ref(),
                ) {
                    let _ = fs::rename(source, target);
                }
            }
            if moved_label {
                if let (Some(source), Some(target)) = (
                    entry
                        .label_name
                        .as_ref()
                        .map(|name| temporary.join("labels").join(name)),
                    label.as_ref(),
                ) {
                    let _ = fs::rename(source, target);
                }
            }
            let _ = fs::remove_dir_all(&temporary);
        };
        if let Err(error) = fs::rename(&temporary, &final_path) {
            rollback();
            return Err(error.to_string());
        }
        self.invalidate(root)?;
        Ok(entry)
    }

    pub fn trash_entries(&self, root: &Path) -> Result<Vec<TrashEntry>, String> {
        Self::recover_trash(root)?;
        let directory = root.join(".rozt-trash");
        let mut entries = Vec::new();
        let Ok(children) = fs::read_dir(directory) else {
            return Ok(entries);
        };
        for child in children.flatten() {
            let path = child.path().join("entry.json");
            if let Ok(bytes) = fs::read(path) {
                if let Ok(entry) = serde_json::from_slice(&bytes) {
                    entries.push(entry);
                }
            }
        }
        entries.sort_by(|a: &TrashEntry, b| b.id.cmp(&a.id));
        Ok(entries)
    }

    pub fn restore_segmentation(&self, root: &Path, id: &str) -> Result<TrashEntry, String> {
        Self::recover_trash(root)?;
        Self::validate_feature_name(id)?;
        let source = root.join(".rozt-trash").join(id);
        let entry: TrashEntry = serde_json::from_slice(
            &fs::read(source.join("entry.json")).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        Self::validate_feature_name(&entry.name)?;
        let label_name = entry.label_name.as_deref().unwrap_or(&entry.name);
        let object_name = entry.object_name.as_deref().unwrap_or(&entry.name);
        Self::validate_feature_name(label_name)?;
        Self::validate_feature_name(object_name)?;
        let label_source = source.join("labels").join(label_name);
        let table_source = source.join("tables").join(object_name);
        let label_target = root.join("labels").join(label_name);
        let table_target = root.join("tables").join(object_name);
        if entry.labels && label_target.exists() {
            return Err("label destination already exists".into());
        }
        if entry.objects && table_target.exists() {
            return Err("object destination already exists".into());
        }
        if entry.labels {
            fs::create_dir_all(label_target.parent().unwrap()).map_err(|e| e.to_string())?;
            fs::rename(&label_source, &label_target).map_err(|e| e.to_string())?;
        }
        if entry.objects {
            fs::create_dir_all(table_target.parent().unwrap()).map_err(|e| e.to_string())?;
            if let Err(error) = fs::rename(&table_source, &table_target) {
                if entry.labels {
                    let _ = fs::rename(&label_target, &label_source);
                }
                return Err(error.to_string());
            }
        }
        fs::remove_dir_all(source).map_err(|e| e.to_string())?;
        self.invalidate(root)?;
        Ok(entry)
    }

    pub(super) fn recover_trash(root: &Path) -> Result<(), String> {
        let directory = root.join(".rozt-trash");
        let Ok(children) = fs::read_dir(&directory) else {
            return Ok(());
        };
        for child in children.flatten() {
            let temporary = child.path();
            let Some(file_name) = temporary.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !file_name.starts_with('.') || !file_name.ends_with(".tmp") {
                continue;
            }
            let Ok(bytes) = fs::read(temporary.join("entry.json")) else {
                continue;
            };
            let entry: TrashEntry =
                serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
            if entry.labels {
                let name = entry.label_name.as_deref().unwrap_or(&entry.name);
                let source = root.join("labels").join(name);
                let target = temporary.join("labels").join(name);
                if source.exists() && !target.exists() {
                    fs::create_dir_all(target.parent().expect("label trash parent"))
                        .map_err(|e| e.to_string())?;
                    fs::rename(source, target).map_err(|e| e.to_string())?;
                }
            }
            if entry.objects {
                let name = entry.object_name.as_deref().unwrap_or(&entry.name);
                let source = root.join("tables").join(name);
                let target = temporary.join("tables").join(name);
                if source.exists() && !target.exists() {
                    fs::create_dir_all(target.parent().expect("table trash parent"))
                        .map_err(|e| e.to_string())?;
                    fs::rename(source, target).map_err(|e| e.to_string())?;
                }
            }
            let final_path = directory.join(&entry.id);
            if !final_path.exists() {
                fs::rename(&temporary, final_path).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    pub fn review_summary(&self, root: &Path, name: &str) -> Result<ReviewSummary, String> {
        let data = self.dataset(root)?;
        let table = Self::table(&data, name)?;
        let review = self.load_review_disk(root, table)?;
        self.reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?
            .insert((root.to_owned(), name.to_owned()), review.clone());
        let deleted = table
            .ids
            .as_ref()
            .map(|ids| {
                ids.iter()
                    .enumerate()
                    .filter(|(row, _)| logical_review_flags(table, &review, *row).1)
                    .count()
            })
            .unwrap_or(0);
        let toggled = table
            .ids
            .as_ref()
            .map(|ids| {
                ids.iter()
                    .enumerate()
                    .filter(|(row, _)| {
                        let (toggled, deleted) = logical_review_flags(table, &review, *row);
                        !deleted && toggled
                    })
                    .count()
            })
            .unwrap_or(table.positions.len());
        let mut recently_deleted = review
            .deleted_order
            .iter()
            .copied()
            .filter(|id| {
                table
                    .rows_by_id
                    .get(id)
                    .is_some_and(|row| logical_review_flags(table, &review, *row).1)
            })
            .take(20)
            .collect::<Vec<_>>();
        if recently_deleted.len() < 20 {
            let fallback = table
                .ids
                .as_ref()
                .into_iter()
                .flatten()
                .enumerate()
                .filter(|(row, id)| {
                    logical_review_flags(table, &review, *row).1 && !recently_deleted.contains(id)
                })
                .map(|(_, id)| *id)
                .take(20 - recently_deleted.len())
                .collect::<Vec<_>>();
            recently_deleted.extend(fallback);
        }
        Ok(ReviewSummary {
            revision: review.revision,
            total: table.positions.len(),
            toggled,
            deleted,
            reviewable: table.ids.is_some(),
            recently_deleted,
            can_undo: review.undo_states.is_some(),
            total_known: true,
            domain: review
                .domain
                .clone()
                .or_else(|| table.ids.as_ref().map(|_| table.identity_domain())),
        })
    }

    pub fn mutate_review(
        &self,
        root: &Path,
        name: &str,
        mutation: ReviewMutation,
    ) -> Result<ReviewSummary, String> {
        let data = self.dataset(root)?;
        let table = Self::table(&data, name)?;
        let _disk_lock = self.lock_review(root, name)?;
        let rows = table
            .ids
            .as_ref()
            .ok_or("object table has no stable identity column")?;
        let domain = table.identity_domain();
        let ids = if mutation.entities.is_empty() {
            mutation.ids
        } else {
            mutation
                .entities
                .into_iter()
                .map(|entity| {
                    if entity.domain != domain {
                        return Err(format!(
                            "review entity domain {} does not match {}",
                            entity.domain, domain
                        ));
                    }
                    Ok(entity.id.local_id)
                })
                .collect::<Result<Vec<_>, String>>()?
        };
        if ids.len() > rows.len() {
            return Err("review mutation contains too many IDs".into());
        }
        if ids.iter().any(|id| !table.rows_by_id.contains_key(id)) {
            return Err("review mutation contains an unknown object ID".into());
        }
        let key = (root.to_owned(), name.to_owned());
        let latest = self.load_review_disk(root, table)?;
        self.reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?
            .insert(key.clone(), latest);
        let mut reviews = self
            .reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?;
        if !reviews.contains_key(&key) {
            drop(reviews);
            let _ = self.review(root, table)?;
            reviews = self
                .reviews
                .lock()
                .map_err(|_| "review lock was poisoned")?;
        }
        let review = reviews.get_mut(&key).expect("review was loaded");
        if review.revision != mutation.expected_revision {
            return Err(format!(
                "review revision conflict: expected {}, current {}",
                mutation.expected_revision, review.revision
            ));
        }
        let mut next = review.clone();
        next.domain = Some(domain);
        if matches!(mutation.operation, ReviewOperation::Undo) {
            next.states = next
                .undo_states
                .take()
                .ok_or("there is no gate application to undo")?;
        } else {
            next.undo_states = None;
            for id in ids {
                let state = next.states.entry(id).or_default();
                match mutation.operation {
                    ReviewOperation::Include => state.toggled = Some(true),
                    ReviewOperation::Exclude => state.toggled = Some(false),
                    ReviewOperation::Delete => state.deleted = Some(true),
                    ReviewOperation::Restore => state.deleted = Some(false),
                    ReviewOperation::Undo => unreachable!(),
                }
                match mutation.operation {
                    ReviewOperation::Delete => {
                        next.deleted_order.retain(|existing| *existing != id);
                        next.deleted_order.insert(0, id);
                    }
                    ReviewOperation::Restore => {
                        next.deleted_order.retain(|existing| *existing != id)
                    }
                    _ => {}
                }
            }
        }
        normalize_review_overlay(table, &mut next);
        rebuild_review_bitsets(table, &mut next);
        next.revision = next.revision.wrapping_add(1);
        self.write_review_zarr(root, name, &next)?;
        *review = next;
        drop(reviews);
        self.review_summary(root, name)
    }

    pub(super) fn numeric_column<'a>(
        table: &'a ObjectTable,
        name: &str,
    ) -> Result<&'a [f64], String> {
        table
            .columns
            .iter()
            .find_map(|(column, values)| (column == name).then_some(values))
            .ok_or_else(|| format!("unknown gate column {name}"))?
            .as_numbers()
            .ok_or_else(|| format!("gate column {name} is not numeric"))
    }

    pub(super) fn gate_mask(
        table: &ObjectTable,
        gate: &GateDefinition,
    ) -> Result<Vec<bool>, String> {
        let mut mask = vec![true; table.positions.len()];
        for clause in &gate.all {
            match clause {
                GateClause::Range { range } => {
                    let values = Self::numeric_column(table, &range.column)?;
                    let lo = range.min.min(range.max);
                    let hi = range.min.max(range.max);
                    for (included, value) in mask.iter_mut().zip(values) {
                        *included &= value.is_finite() && *value >= lo && *value <= hi;
                    }
                }
                GateClause::Polygon { polygon } => {
                    if polygon.vertices.len() < 3 {
                        return Err("polygon gate needs at least three vertices".into());
                    }
                    let xs = Self::numeric_column(table, &polygon.x)?;
                    let ys = Self::numeric_column(table, &polygon.y)?;
                    let [min_x, max_x, min_y, max_y] = polygon.vertices.iter().fold(
                        [
                            f64::INFINITY,
                            f64::NEG_INFINITY,
                            f64::INFINITY,
                            f64::NEG_INFINITY,
                        ],
                        |[min_x, max_x, min_y, max_y], [x, y]| {
                            [min_x.min(*x), max_x.max(*x), min_y.min(*y), max_y.max(*y)]
                        },
                    );
                    for ((included, x), y) in mask.iter_mut().zip(xs).zip(ys) {
                        *included &= x.is_finite()
                            && y.is_finite()
                            && *x >= min_x
                            && *x <= max_x
                            && *y >= min_y
                            && *y <= max_y
                            && point_in_polygon([*x, *y], &polygon.vertices);
                    }
                }
                GateClause::Track { track } => {
                    let set = table
                        .tracking
                        .as_ref()
                        .ok_or("a track gate needs a detections table with tracking")?;
                    let values = if track.stat == crate::tracking::TrackStat::Length {
                        vec![0.0; table.positions.len()]
                    } else {
                        Self::numeric_column(table, &track.column)?.to_vec()
                    };
                    let per_row = set.track_statistic(&values, track.stat);
                    let lo = track.min.min(track.max);
                    let hi = track.min.max(track.max);
                    for (included, value) in mask.iter_mut().zip(per_row) {
                        *included &= value.is_finite() && value >= lo && value <= hi;
                    }
                }
                GateClause::Frame { frame } => {
                    let times = table
                        .times
                        .as_ref()
                        .ok_or("a frame gate needs a table with a time column")?;
                    for (included, t) in mask.iter_mut().zip(times) {
                        *included &= *t == frame.t;
                    }
                }
            }
        }
        Ok(mask)
    }

    pub fn gate_plot(
        &self,
        root: &Path,
        name: &str,
        request: GatePlotRequest,
    ) -> Result<GatePlotResponse, String> {
        let data = self.dataset(root)?;
        let table = Self::table(&data, name)?;
        let ids = table
            .ids
            .as_ref()
            .ok_or("object table has no stable identity column")?;
        let review = self.review(root, table)?;
        let gate = Self::gate_mask(table, &request.gate)?;
        let xs = Self::numeric_column(table, &request.x)?;
        let ys = request
            .y
            .as_deref()
            .map(|name| Self::numeric_column(table, name))
            .transpose()?;
        let colors = request
            .color
            .as_deref()
            .map(|name| Self::numeric_column(table, name))
            .transpose()?;
        let finite_range = |values: &[f64]| {
            values
                .iter()
                .copied()
                .filter(|v| v.is_finite())
                .fold([f64::INFINITY, f64::NEG_INFINITY], |[lo, hi], v| {
                    [lo.min(v), hi.max(v)]
                })
        };
        let mut x_range = request
            .x_range
            .filter(|[lo, hi]| lo.is_finite() && hi.is_finite() && lo < hi)
            .unwrap_or_else(|| finite_range(xs));
        if !x_range[0].is_finite() {
            x_range = [0.0, 1.0];
        }
        if x_range[0] == x_range[1] {
            x_range[1] = x_range[0] + 1.0;
        }
        let mut y_range = ys.map(finite_range);
        if let Some(range) = &mut y_range {
            if !range[0].is_finite() {
                *range = [0.0, 1.0];
            }
            if range[0] == range[1] {
                range[1] = range[0] + 1.0;
            }
        }
        let mut color_range = colors.map(finite_range);
        if let Some(range) = &mut color_range {
            if !range[0].is_finite() {
                *range = [0.0, 1.0];
            }
            if range[0] == range[1] {
                range[1] = range[0] + 1.0;
            }
        }
        let bins = request.bins.clamp(4, 512);
        let mut histogram = (0..bins)
            .map(|index| HistogramBin {
                min: x_range[0] + (x_range[1] - x_range[0]) * index as f64 / bins as f64,
                max: x_range[0] + (x_range[1] - x_range[0]) * (index + 1) as f64 / bins as f64,
                count: 0,
                gated: 0,
            })
            .collect::<Vec<_>>();
        let mut total = 0;
        let mut matching = 0;
        let mut missing = 0;
        let mut finite_count = 0usize;
        let mut sum = 0.0;
        let eligible = (0..table.positions.len())
            .filter(|row| !logical_review_flags(table, &review, *row).1)
            .collect::<Vec<_>>();
        let stride = eligible.len().div_ceil(50_000).max(1);
        let mut points = Vec::new();
        let density_size = matches!(request.kind, GatePlotKind::Scatter).then_some([64, 64]);
        let mut density = vec![0u32; density_size.map_or(0, |[w, h]| w * h)];
        for (ordinal, row) in eligible.into_iter().enumerate() {
            total += 1;
            if gate[row] {
                matching += 1;
            }
            let x = xs[row];
            let y = ys.and_then(|values| values.get(row)).copied();
            if !x.is_finite()
                || (matches!(request.kind, GatePlotKind::Scatter) && !y.is_some_and(f64::is_finite))
            {
                missing += 1;
                continue;
            }
            finite_count += 1;
            sum += x;
            let bin = (((x - x_range[0]) / (x_range[1] - x_range[0]) * bins as f64).floor()
                as isize)
                .clamp(0, bins as isize - 1) as usize;
            histogram[bin].count += 1;
            if gate[row] {
                histogram[bin].gated += 1;
            }
            if let (Some([width, height]), Some(y), Some([y_min, y_max])) =
                (density_size, y, y_range)
            {
                let dx = (((x - x_range[0]) / (x_range[1] - x_range[0]) * width as f64).floor()
                    as isize)
                    .clamp(0, width as isize - 1) as usize;
                let dy = (((y - y_min) / (y_max - y_min) * height as f64).floor() as isize)
                    .clamp(0, height as isize - 1) as usize;
                density[dy * width + dx] = density[dy * width + dx].saturating_add(1);
            }
            if matches!(request.kind, GatePlotKind::Scatter) && ordinal % stride == 0 {
                let y = y.expect("finite scatter y was checked");
                points.push(ScatterPoint {
                    id: ids[row],
                    x,
                    y,
                    centroid: [
                        table.positions[row][2],
                        table.positions[row][1],
                        table.positions[row][0],
                    ],
                    toggled: logical_review_flags(table, &review, row).0,
                    gated: gate[row],
                    color_value: colors
                        .and_then(|values| values.get(row))
                        .copied()
                        .filter(|value| value.is_finite()),
                });
            }
        }
        Ok(GatePlotResponse {
            total,
            matching,
            missing,
            mean: (finite_count > 0).then(|| sum / finite_count as f64),
            x_range,
            y_range,
            color_range,
            histogram,
            points,
            density_size,
            density,
        })
    }

    pub fn evaluate_gate(
        &self,
        root: &Path,
        name: &str,
        request: GateEvaluateRequest,
    ) -> Result<GateEvaluateResponse, String> {
        let data = self.dataset(root)?;
        let table = Self::table(&data, name)?;
        let ids = table
            .ids
            .as_ref()
            .ok_or("object table has no stable identity column")?;
        let review = self.review(root, table)?;
        let mask = Self::gate_mask(table, &request.gate)?;
        let matching = ids
            .iter()
            .enumerate()
            .filter(|(row, _)| mask[*row] && !logical_review_flags(table, &review, *row).1)
            .count();
        let changed_if_replaced = ids
            .iter()
            .enumerate()
            .filter(|(row, _)| {
                let (toggled, deleted) = logical_review_flags(table, &review, *row);
                !deleted && toggled != mask[*row]
            })
            .count();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos();
        let token = format!("{:x}-{:x}", std::process::id(), nonce);
        let expires_in_seconds = 120;
        let evaluated = EvaluatedGate {
            dataset: root.to_owned(),
            result: name.to_owned(),
            review_revision: review.revision,
            gate: request.gate,
            expires: Instant::now() + Duration::from_secs(expires_in_seconds),
        };
        let mut gates = self
            .gates
            .lock()
            .map_err(|_| "gate token lock was poisoned")?;
        gates.retain(|_, gate| gate.expires > Instant::now());
        gates.insert(token.clone(), evaluated);
        Ok(GateEvaluateResponse {
            matching,
            changed_if_replaced,
            gate_token: token.clone(),
            review_revision: review.revision,
            expires_in_seconds,
            population: TypedPopulation {
                domain: table.identity_domain(),
                generation: table.population_generation(review.revision),
                count: matching,
                token,
            },
        })
    }

    pub fn mutate_review_from_gate(
        &self,
        root: &Path,
        name: &str,
        mutation: GateReviewMutation,
    ) -> Result<ReviewSummary, String> {
        let data = self.dataset(root)?;
        let table = Self::table(&data, name)?;
        let _disk_lock = self.lock_review(root, name)?;
        let ids = table
            .ids
            .as_ref()
            .ok_or("object table has no stable identity column")?;
        let gate = if let Some(token) = mutation.gate_token.as_deref() {
            let evaluated = self
                .gates
                .lock()
                .map_err(|_| "gate token lock was poisoned")?
                .get(token)
                .cloned()
                .ok_or("gate token is unknown or expired")?;
            if evaluated.expires <= Instant::now() {
                return Err("gate token is unknown or expired".into());
            }
            if evaluated.dataset != root || evaluated.result != name {
                return Err("gate token belongs to another segmentation result".into());
            }
            if evaluated.review_revision != mutation.expected_revision {
                return Err("gate token is stale; evaluate the gate again".into());
            }
            evaluated.gate
        } else {
            mutation.gate.ok_or("gate or gateToken is required")?
        };
        let mask = Self::gate_mask(table, &gate)?;
        let key = (root.to_owned(), name.to_owned());
        let latest = self.load_review_disk(root, table)?;
        self.reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?
            .insert(key.clone(), latest);
        let mut reviews = self
            .reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?;
        let review = reviews.get_mut(&key).expect("review was loaded");
        if review.revision != mutation.expected_revision {
            return Err(format!(
                "review revision conflict: expected {}, current {}",
                mutation.expected_revision, review.revision
            ));
        }
        let mut next = review.clone();
        next.undo_states = Some(next.states.clone());
        for (row, id) in ids.iter().copied().enumerate() {
            if logical_review_flags(table, &next, row).1 {
                continue;
            }
            let toggled = match mutation.operation {
                GateReviewOperation::Replace => mask[row],
                GateReviewOperation::Include if mask[row] => true,
                GateReviewOperation::Exclude if mask[row] => false,
                _ => continue,
            };
            next.states.entry(id).or_default().toggled = Some(toggled);
        }
        normalize_review_overlay(table, &mut next);
        rebuild_review_bitsets(table, &mut next);
        next.revision = next.revision.wrapping_add(1);
        self.write_review_zarr(root, name, &next)?;
        *review = next;
        drop(reviews);
        self.review_summary(root, name)
    }

    pub fn export_objects(
        &self,
        root: &Path,
        name: &str,
        request: ExportRequest,
    ) -> Result<Vec<u8>, String> {
        let data = self.dataset(root)?;
        let table = Self::table(&data, name)?;
        let ids = table
            .ids
            .as_ref()
            .ok_or("object table has no stable identity column")?;
        let review = self.review(root, table)?;
        let gate = request
            .gate
            .as_ref()
            .map(|definition| Self::gate_mask(table, definition))
            .transpose()?;
        if matches!(request.population, ExportPopulation::Gated) && gate.is_none() {
            return Err("gated export requires a gate".into());
        }
        let population = match request.population {
            ExportPopulation::All => "all",
            ExportPopulation::Toggled => "toggled",
            ExportPopulation::Gated => "gated",
            ExportPopulation::Deleted => "deleted",
        };
        let gate_provenance = request
            .gate
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
        let mut writer = csv::Writer::from_writer(Vec::new());
        let mut header = vec![
            "_rozt_population".to_owned(),
            "_rozt_review_revision".to_owned(),
            "_rozt_result".to_owned(),
            "_rozt_gate".to_owned(),
            table
                .identity_column
                .clone()
                .unwrap_or_else(|| "object_id".into()),
            "centroid_x".to_owned(),
            "centroid_y".to_owned(),
            "centroid_z".to_owned(),
            "toggled".to_owned(),
            "deleted".to_owned(),
        ];
        header.extend(table.columns.iter().filter_map(|(column, _)| {
            (!column.eq_ignore_ascii_case(table.identity_column.as_deref().unwrap_or(""))
                && !column.eq_ignore_ascii_case("toggled")
                && !column.eq_ignore_ascii_case("deleted"))
            .then_some(column.clone())
        }));
        writer
            .write_record(&header)
            .map_err(|error| error.to_string())?;
        for row in 0..table.positions.len() {
            let (toggled, deleted) = logical_review_flags(table, &review, row);
            let include = match request.population {
                ExportPopulation::All => !deleted,
                ExportPopulation::Toggled => !deleted && toggled,
                ExportPopulation::Gated => !deleted && gate.as_ref().is_some_and(|mask| mask[row]),
                ExportPopulation::Deleted => deleted,
            };
            if !include {
                continue;
            }
            let position = table.positions[row];
            let mut record = vec![
                population.to_owned(),
                review.revision.to_string(),
                name.to_owned(),
                gate_provenance.clone(),
                ids[row].to_string(),
                position[2].to_string(),
                position[1].to_string(),
                position[0].to_string(),
                toggled.to_string(),
                deleted.to_string(),
            ];
            for (column, values) in &table.columns {
                if column.eq_ignore_ascii_case(table.identity_column.as_deref().unwrap_or(""))
                    || column.eq_ignore_ascii_case("toggled")
                    || column.eq_ignore_ascii_case("deleted")
                {
                    continue;
                }
                record.push(match values {
                    ColumnValues::Number(values) if values[row].is_finite() => {
                        values[row].to_string()
                    }
                    ColumnValues::Number(_) => String::new(),
                    ColumnValues::Text(values) => values[row].clone(),
                });
            }
            writer
                .write_record(&record)
                .map_err(|error| error.to_string())?;
        }
        writer.into_inner().map_err(|error| error.to_string())
    }

    #[cfg(test)]
    pub fn label_tile(
        &self,
        root: &Path,
        name: &str,
        level: usize,
        tile_x: u32,
        tile_y: u32,
        edge: u32,
        outline: bool,
        selected: Option<u64>,
        opacity: f32,
        z: u32,
        measurement: Option<(&str, usize, [f64; 2])>,
        review_filter: Option<(&str, bool, Option<&GateDefinition>, Option<&GateDefinition>)>,
        color_domain: Option<&DomainId>,
    ) -> Result<Vec<u8>, String> {
        self.label_tile_at(
            root,
            name,
            level,
            tile_x,
            tile_y,
            edge,
            outline,
            false,
            selected,
            None,
            opacity,
            z,
            0,
            measurement,
            review_filter,
            color_domain,
        )
    }

    /// [`Self::label_tile`] at timepoint `t` of a label with a time axis (clamped to its extent;
    /// ignored by a label without one).
    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    pub fn label_tile_at(
        &self,
        root: &Path,
        name: &str,
        level: usize,
        tile_x: u32,
        tile_y: u32,
        edge: u32,
        outline: bool,
        fragments: bool,
        selected: Option<u64>,
        selected_entity: Option<&EntityKey>,
        opacity: f32,
        z: u32,
        t: u32,
        measurement: Option<(&str, usize, [f64; 2])>,
        review_filter: Option<(&str, bool, Option<&GateDefinition>, Option<&GateDefinition>)>,
        color_domain: Option<&DomainId>,
    ) -> Result<Vec<u8>, String> {
        self.label_plane_tile_at(
            root,
            name,
            OrthogonalPlane::Xy,
            level,
            z,
            tile_x,
            tile_y,
            edge,
            outline,
            fragments,
            selected,
            selected_entity,
            opacity,
            t,
            measurement,
            review_filter,
            color_domain,
        )
    }

    /// Render one source-aligned tile in any orthogonal label plane. `cut` is a level-zero
    /// coordinate and is scaled to the requested pyramid level here.
    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    pub fn label_plane_tile_at(
        &self,
        root: &Path,
        name: &str,
        plane: OrthogonalPlane,
        level: usize,
        cut: u32,
        tile_u: u32,
        tile_v: u32,
        edge: u32,
        outline: bool,
        fragments: bool,
        selected: Option<u64>,
        selected_entity: Option<&EntityKey>,
        opacity: f32,
        t: u32,
        measurement: Option<(&str, usize, [f64; 2])>,
        review_filter: Option<(&str, bool, Option<&GateDefinition>, Option<&GateDefinition>)>,
        color_domain: Option<&DomainId>,
    ) -> Result<Vec<u8>, String> {
        let frame = self.label_plane_rgba_at(
            root,
            name,
            plane,
            level,
            cut,
            tile_u,
            tile_v,
            edge,
            outline,
            fragments,
            selected,
            selected_entity,
            opacity,
            t,
            measurement,
            review_filter,
            color_domain,
        )?;
        Ok(palace_png::encode_rgba(&frame))
    }

    /// Raw identity tile for the WebGL renderer. A one-pixel halo is retained around the
    /// requested interior so outlines are correct at tile boundaries. IDs are resolved into the
    /// requested colour domain (the label's default display domain when omitted), but no colour,
    /// opacity, outline or selection recipe is applied here.
    #[allow(clippy::too_many_arguments)]
    pub fn label_plane_id_tile_at(
        &self,
        root: &Path,
        name: &str,
        plane: OrthogonalPlane,
        level: usize,
        cut: u32,
        tile_u: u32,
        tile_v: u32,
        edge: u32,
        t: u32,
        color_domain: Option<&DomainId>,
    ) -> Result<newvolim_protocol::BinaryLabelTile, String> {
        let data = self.dataset(root)?;
        let label = data
            .labels
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown label layer")?;
        let level = level.min(label.paths.len().saturating_sub(1));
        let shape = label.levels[level];
        let (h_axis, v_axis, cut_axis) = plane.axes();
        let x0 = tile_u.saturating_mul(edge);
        let y0 = tile_v.saturating_mul(edge);
        if x0 >= shape[h_axis] || y0 >= shape[v_axis] {
            return Err("label tile lies outside the array".into());
        }
        let width = edge.min(shape[h_axis] - x0);
        let height = edge.min(shape[v_axis] - y0);
        let halo_x0 = x0.saturating_sub(1);
        let halo_y0 = y0.saturating_sub(1);
        let halo_x1 = (x0 + width + 1).min(shape[h_axis]);
        let halo_y1 = (y0 + height + 1).min(shape[v_axis]);
        let scaled_cut = ((cut as u64 * shape[cut_axis] as u64)
            / label.levels[0][cut_axis].max(1) as u64) as u32;
        let (mut ids, texture_width, texture_height) = self.read_label_plane_region(
            label,
            level,
            plane,
            halo_x0,
            halo_y0,
            halo_x1 - halo_x0,
            halo_y1 - halo_y0,
            scaled_cut,
            t,
        )?;
        if label.segment_map.is_none() && label.region_graph.is_none() {
            self.dense_label_edits.apply_plane(
                self,
                root,
                label,
                plane,
                level,
                [halo_x0, halo_y0],
                [texture_width, texture_height],
                scaled_cut,
                t,
                &mut ids,
            )?;
        }
        let resolver = LabelIdentityResolver {
            store: self,
            root,
            data: &data,
            label,
        };
        let metadata = resolver.graph().metadata();
        let target = color_domain.unwrap_or(&metadata.default_display_domain);
        let stored = &metadata.stored_domain;
        if stored != target {
            resolver.resolve_tile_ids(&mut ids, target, t)?;
        }
        Ok(newvolim_protocol::BinaryLabelTile {
            texture_width,
            texture_height,
            interior_x: x0 - halo_x0,
            interior_y: y0 - halo_y0,
            interior_width: width,
            interior_height: height,
            ids,
        })
    }

    /// [`Self::label_plane_tile_at`] before PNG encoding.
    ///
    /// When the label has a segment map, the tile's ids (including the one-pixel halo) are
    /// translated fragment -> segment first, once per distinct id, so selection, review state,
    /// outlines and colours all see segments: an outline is drawn between segments, never
    /// between two fragments of one segment.
    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    pub(super) fn label_plane_rgba_at(
        &self,
        root: &Path,
        name: &str,
        plane: OrthogonalPlane,
        level: usize,
        cut: u32,
        tile_u: u32,
        tile_v: u32,
        edge: u32,
        outline: bool,
        fragments: bool,
        selected: Option<u64>,
        selected_entity: Option<&EntityKey>,
        opacity: f32,
        t: u32,
        measurement: Option<(&str, usize, [f64; 2])>,
        review_filter: Option<(&str, bool, Option<&GateDefinition>, Option<&GateDefinition>)>,
        color_domain: Option<&DomainId>,
    ) -> Result<palace_png::RgbaFrame, String> {
        let data = self.dataset(root)?;
        let label = data
            .labels
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown label layer")?;
        let identity_resolver = LabelIdentityResolver {
            store: self,
            root,
            data: &data,
            label,
        };
        let identity_metadata = identity_resolver.graph().metadata();
        let display_domain = &identity_metadata.default_display_domain;
        let color_domain = color_domain.unwrap_or(display_domain);
        identity_resolver
            .graph()
            .path(display_domain, color_domain)
            .map_err(|error| error.to_string())?;
        let display_scope = identity_metadata.domains[display_domain].scope;
        let has_selection = selected_entity.is_some() || selected.is_some();
        let selected_ids: BTreeSet<u64> = if let Some(entity) = selected_entity {
            if &entity.domain == display_domain {
                [entity.id.local_id].into_iter().collect()
            } else {
                identity_resolver
                    .members(entity.clone(), display_domain)
                    .map_err(|error| error.to_string())?
                    .members
                    .into_iter()
                    .filter(|member| member.id.timepoint.is_none_or(|time| time == t))
                    .map(|member| member.id.local_id)
                    .collect()
            }
        } else {
            selected.into_iter().collect()
        };
        let level = level.min(label.paths.len().saturating_sub(1));
        let shape = label.levels[level];
        let (h_axis, v_axis, cut_axis) = plane.axes();
        let x0 = tile_u.saturating_mul(edge);
        let y0 = tile_v.saturating_mul(edge);
        if x0 >= shape[h_axis] || y0 >= shape[v_axis] {
            return Err("label tile lies outside the array".into());
        }
        let width = edge.min(shape[h_axis] - x0);
        let height = edge.min(shape[v_axis] - y0);
        let halo_x0 = x0.saturating_sub(1);
        let halo_y0 = y0.saturating_sub(1);
        let halo_x1 = (x0 + width + 1).min(shape[h_axis]);
        let halo_y1 = (y0 + height + 1).min(shape[v_axis]);
        let scaled_cut = ((cut as u64 * label.levels[level][cut_axis] as u64)
            / label.levels[0][cut_axis].max(1) as u64) as u32;
        let (mut ids, halo_w, _halo_h) = self.read_label_plane_region(
            label,
            level,
            plane,
            halo_x0,
            halo_y0,
            halo_x1 - halo_x0,
            halo_y1 - halo_y0,
            scaled_cut,
            t,
        )?;
        if label.segment_map.is_none() && label.region_graph.is_none() {
            self.dense_label_edits.apply_plane(
                self,
                root,
                label,
                plane,
                level,
                [halo_x0, halo_y0],
                [halo_x1 - halo_x0, halo_y1 - halo_y0],
                scaled_cut,
                t,
                &mut ids,
            )?;
        }
        // With `fragments`, the stored ids are kept so the boundaries between fragments of one
        // segment can be drawn as well (proofreading's "show fragments").
        let fragment_ids = fragments.then(|| ids.clone());
        let stored_domain = &identity_metadata.stored_domain;
        let stored_scope = identity_metadata.domains[stored_domain].scope;
        let display_path = identity_resolver
            .graph()
            .path(stored_domain, display_domain)
            .map_err(|error| error.to_string())?;
        let is_legacy_partition = display_path.relations.len() == 1
            && identity_metadata.relations[display_path.relations[0]].kind
                == RelationKind::Partition
            && label.scoped_relations.is_empty();
        if is_legacy_partition {
            self.with_segment_map(root, label, |map| {
                ngff_label_map::remap_ids_in_place(&mut ids, &[map.map()])
            })?;
        } else if stored_domain != display_domain {
            let mut displayed = HashMap::<u64, u64>::new();
            for id in &mut ids {
                if *id == 0 {
                    continue;
                }
                let mapped = if let Some(mapped) = displayed.get(id) {
                    *mapped
                } else {
                    let source = EntityKey {
                        domain: stored_domain.clone(),
                        id: match stored_scope {
                            IdScope::Dataset => ScopedId::dataset(*id),
                            IdScope::Timepoint => ScopedId::at_time(t, *id),
                        },
                    };
                    let mapped = identity_resolver
                        .resolve(source, display_domain)
                        .map_err(|error| error.to_string())?
                        .map_or(0, |entity| entity.id.local_id);
                    displayed.insert(*id, mapped);
                    mapped
                };
                *id = mapped;
            }
        }
        let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        let mut rgba = vec![0u8; width as usize * height as usize * 4];
        let paint = measurement.and_then(|(name, column, range)| {
            data.tables
                .iter()
                .find(|v| v.name == name)
                .and_then(|table| {
                    table
                        .columns
                        .get(column)
                        .map(|(_, values)| (table, values, range))
                })
        });
        let review_filter = review_filter
            .map(
                |(name, toggled_only, gate, highlight_gate)| -> Result<_, String> {
                    if let Some(label_name) = name.strip_prefix("@label:") {
                        let review =
                            self.load_sparse_review(root, &Self::label_review_name(label_name))?;
                        return Ok(LabelReviewFilter::Labels(review, toggled_only));
                    }
                    let table = Self::table(&data, name)?;
                    let review = self.review(root, table)?;
                    let gate = gate.map(|gate| Self::gate_mask(table, gate)).transpose()?;
                    let highlight_gate = highlight_gate
                        .map(|gate| Self::gate_mask(table, gate))
                        .transpose()?;
                    Ok(LabelReviewFilter::Objects(
                        table,
                        review,
                        toggled_only,
                        gate,
                        highlight_gate,
                    ))
                },
            )
            .transpose()?;
        let display_colors = color_domain == display_domain;
        let mut projected_colors: HashMap<u64, Option<u64>> = HashMap::new();
        for y in 0..height {
            for x in 0..width {
                let hx = (x0 + x - halo_x0) as usize;
                let hy = (y0 + y - halo_y0) as usize;
                let id = ids[hy * halo_w as usize + hx];
                if id == 0 || (has_selection && !selected_ids.contains(&id)) {
                    continue;
                }
                let mut gate_highlight = false;
                if let Some(filter) = &review_filter {
                    match filter {
                        LabelReviewFilter::Objects(
                            table,
                            review,
                            toggled_only,
                            gate,
                            highlight_gate,
                        ) => {
                            let Some(&row) = table.rows_by_id.get(&id) else {
                                continue;
                            };
                            let (toggled, deleted) = logical_review_flags(table, review, row);
                            if deleted
                                || (*toggled_only && !toggled)
                                || gate.as_ref().is_some_and(|mask| !mask[row])
                            {
                                continue;
                            }
                            gate_highlight = highlight_gate.as_ref().is_some_and(|mask| mask[row]);
                        }
                        LabelReviewFilter::Labels(review, toggled_only) => {
                            let state = review.flags(id, Some(t));
                            if state.deleted == Some(true)
                                || (*toggled_only && state.toggled == Some(false))
                            {
                                continue;
                            }
                        }
                    }
                }
                let at = |xx: isize, yy: isize| -> u64 {
                    if xx < 0 || yy < 0 || xx >= halo_w as isize {
                        0
                    } else {
                        ids.get(yy as usize * halo_w as usize + xx as usize)
                            .copied()
                            .unwrap_or(0)
                    }
                };
                let boundary = at(hx as isize - 1, hy as isize) != id
                    || at(hx as isize + 1, hy as isize) != id
                    || at(hx as isize, hy as isize - 1) != id
                    || at(hx as isize, hy as isize + 1) != id;
                let fragment_id = fragment_ids
                    .as_ref()
                    .map(|stored| stored[hy * halo_w as usize + hx]);
                let fragment_edge = !boundary
                    && fragment_ids.as_ref().is_some_and(|stored| {
                        let own = fragment_id.unwrap_or(id);
                        let at = |xx: isize, yy: isize| -> u64 {
                            if xx < 0 || yy < 0 || xx >= halo_w as isize {
                                own
                            } else {
                                stored
                                    .get(yy as usize * halo_w as usize + xx as usize)
                                    .copied()
                                    .unwrap_or(own)
                            }
                        };
                        // Both sides draw the internal seam, making it two pixels thick at this
                        // pyramid level. The black/white pattern below remains visible on any
                        // segment colour.
                        [(-1, 0), (1, 0), (0, -1), (0, 1)].iter().any(|&(dx, dy)| {
                            let other = at(hx as isize + dx, hy as isize + dy);
                            other != own
                        })
                    });
                if outline && !boundary && !fragment_edge {
                    continue;
                }
                let color = if gate_highlight && boundary {
                    [255, 207, 74, 255]
                } else if let Some((table, values, [lo, hi])) = paint {
                    let Some(&row) = table.rows_by_id.get(&id) else {
                        continue;
                    };
                    let Some(value) = values[row] else { continue };
                    if value < lo || value > hi {
                        continue;
                    }
                    measurement_color((value - lo) / (hi - lo).max(f64::EPSILON))
                } else {
                    let projected = if let Some(projected) = projected_colors.get(&id) {
                        *projected
                    } else {
                        let source = EntityKey {
                            domain: display_domain.clone(),
                            id: match display_scope {
                                IdScope::Dataset => ScopedId::dataset(id),
                                IdScope::Timepoint => ScopedId::at_time(t, id),
                            },
                        };
                        let projected = identity_resolver
                            .resolve(source, color_domain)
                            .map_err(|error| error.to_string())?
                            .map(|entity| entity.id.local_id);
                        projected_colors.insert(id, projected);
                        projected
                    };
                    let Some(projected) = projected else { continue };
                    if display_colors {
                        label
                            .colors
                            .get(&id)
                            .copied()
                            .unwrap_or_else(|| hashed_domain_color(color_domain, projected))
                    } else {
                        hashed_domain_color(color_domain, projected)
                    }
                };
                // Fragment mode preserves the segment hue while making its constituent fragments
                // unambiguous. Interior fills get a stable light/dark tint; internal seams use an
                // alternating neutral pattern so they contrast with every possible label colour.
                let color = if fragment_edge {
                    if (x + y) % 4 < 2 {
                        [255, 255, 255, color[3]]
                    } else {
                        [12, 12, 12, color[3]]
                    }
                } else if let Some(fragment) = fragment_id {
                    let variant = fragment.wrapping_mul(0x9e37_79b9_7f4a_7c15) % 3;
                    let tint = |channel: u8| match variant {
                        0 => (u16::from(channel) * 3 / 4) as u8,
                        2 => ((u16::from(channel) * 3 + 255) / 4) as u8,
                        _ => channel,
                    };
                    [tint(color[0]), tint(color[1]), tint(color[2]), color[3]]
                } else {
                    color
                };
                let out = (y as usize * width as usize + x as usize) * 4;
                rgba[out..out + 3].copy_from_slice(&color[..3]);
                rgba[out + 3] = ((alpha as u16 * color[3] as u16) / 255) as u8;
            }
        }
        palace_png::RgbaFrame::new(width, height, rgba).map_err(|e| e.to_string())
    }

    /// Render a label group that is still owned by a background job and therefore deliberately
    /// absent from ordinary feature discovery. The caller must resolve and ownership-check the
    /// path; accepting a client-supplied filesystem path here would bypass dataset isolation.
    pub fn staged_label_tile(
        &self,
        staging: &Path,
        level: usize,
        tile_x: u32,
        tile_y: u32,
        edge: u32,
        outline: bool,
        opacity: f32,
        z: u32,
    ) -> Result<Vec<u8>, String> {
        self.staged_label_plane_tile(
            staging,
            OrthogonalPlane::Xy,
            level,
            z,
            tile_x,
            tile_y,
            edge,
            outline,
            opacity,
        )
    }

    /// Render one source-aligned tile from a staged job result in any orthogonal plane.
    #[allow(clippy::too_many_arguments)]
    pub fn staged_label_plane_tile(
        &self,
        staging: &Path,
        plane: OrthogonalPlane,
        level: usize,
        cut: u32,
        tile_u: u32,
        tile_v: u32,
        edge: u32,
        outline: bool,
        opacity: f32,
    ) -> Result<Vec<u8>, String> {
        let label = open_staged_label(staging)?;
        render_staged_label_plane_tile(
            &label, plane, level, cut, tile_u, tile_v, edge, outline, opacity,
        )
    }

    pub fn staged_label_levels(&self, staging: &Path) -> Result<Vec<[u32; 3]>, String> {
        Ok(open_staged_label(staging)?.levels)
    }

    #[cfg(test)]
    pub fn inspect_label(
        &self,
        root: &Path,
        name: &str,
        x: u32,
        y: u32,
        z: u32,
    ) -> Result<LabelInspection, String> {
        self.inspect_label_at(root, name, x, y, z, 0)
    }

    /// [`Self::inspect_label`] at timepoint `t`.
    pub fn inspect_label_at(
        &self,
        root: &Path,
        name: &str,
        x: u32,
        y: u32,
        z: u32,
        t: u32,
    ) -> Result<LabelInspection, String> {
        let data = self.dataset(root)?;
        let label = data
            .labels
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown label layer")?;
        let (values, _, _) = self.read_label_region(label, 0, x, y, 1, 1, z, t)?;
        let fragment = if label.segment_map.is_none() && label.region_graph.is_none() {
            self.dense_label_edits
                .value(self, root, label, t, [x, y, z], values[0])?
        } else {
            values[0]
        };
        let resolver = LabelIdentityResolver {
            store: self,
            root,
            data: &data,
            label,
        };
        let metadata = resolver.graph().metadata();
        let scoped = |scope: IdScope, local_id| match scope {
            IdScope::Dataset => ScopedId::dataset(local_id),
            IdScope::Timepoint => ScopedId::at_time(t, local_id),
        };
        let stored_entity = (fragment != 0).then(|| EntityKey {
            domain: metadata.stored_domain.clone(),
            id: scoped(metadata.domains[&metadata.stored_domain].scope, fragment),
        });
        let display_entity = stored_entity
            .clone()
            .map(|stored| {
                resolver
                    .resolve(stored, &metadata.default_display_domain)
                    .map_err(|error| error.to_string())
            })
            .transpose()?
            .flatten();
        let id = display_entity
            .as_ref()
            .map_or(0, |entity| entity.id.local_id);
        let atlas = label.properties.get(&id).or_else(|| data.atlas.get(&id));
        let segment_map_revision = self.with_segment_map(root, label, |map| map.revision())?;
        let mut related_entities = BTreeMap::new();
        if let Some(display) = display_entity.clone() {
            for (domain, description) in &metadata.domains {
                if domain == &metadata.default_display_domain
                    || resolver
                        .graph()
                        .path(&metadata.default_display_domain, domain)
                        .is_err()
                {
                    continue;
                }
                if let Some(entity) = resolver
                    .resolve(display.clone(), domain)
                    .map_err(|error| error.to_string())?
                {
                    related_entities.insert(description.role.clone(), entity);
                }
            }
        }
        Ok(LabelInspection {
            id,
            fragment: (metadata.stored_domain != metadata.default_display_domain)
                .then_some(fragment),
            segment_map_revision,
            stored_entity,
            display_entity,
            related_entities,
            name: atlas.and_then(|v| v.name.clone()),
            acronym: atlas.and_then(|v| v.acronym.clone()),
        })
    }

    #[cfg(test)]
    pub fn query_objects(
        &self,
        root: &Path,
        name: &str,
        bounds: [f64; 6],
        max: usize,
    ) -> Result<ObjectQueryResult, String> {
        self.query_objects_filtered(root, name, bounds, max, false, None, true, None)
    }

    /// Objects of one table inside `bounds`; `time` restricts a timed table to that timepoint.
    #[allow(clippy::too_many_arguments)]
    pub fn query_objects_filtered(
        &self,
        root: &Path,
        name: &str,
        bounds: [f64; 6],
        max: usize,
        toggled_only: bool,
        gate: Option<&GateDefinition>,
        include_values: bool,
        time: Option<u32>,
    ) -> Result<ObjectQueryResult, String> {
        let data = self.dataset(root)?;
        let table = data
            .objects
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown object table")?;
        let review = self.review(root, table)?;
        let mut matches = self.matching_rows(root, table, bounds, toggled_only, gate, time)?;
        let total = matches.len();
        // Above `max`, show the same deterministic, unbiased subset the 3D view uses instead of
        // nothing: an identity hash below a quantized keep fraction (see `decimation_threshold`).
        let decimated = total > max;
        if let Some(threshold) = decimation_threshold(total, max) {
            matches.retain(|&row| decimation_key(table, row) < threshold);
            matches.truncate(max);
        }
        let points = matches
            .into_iter()
            .map(|row| ObjectPoint {
                row,
                id: table.ids.as_ref().and_then(|ids| ids.get(row)).copied(),
                x: table.positions[row][2],
                y: table.positions[row][1],
                z: table.positions[row][0],
                values: if include_values {
                    table
                        .columns
                        .iter()
                        .map(|(_, values)| match values {
                            ColumnValues::Number(v) => v[row].is_finite().then_some(v[row]),
                            ColumnValues::Text(_) => None,
                        })
                        .collect()
                } else {
                    Vec::new()
                },
                toggled: logical_review_flags(table, &review, row).0,
            })
            .collect();
        Ok(ObjectQueryResult {
            points,
            total,
            too_dense: false,
            decimated,
        })
    }

    /// The detections table `name` and its tracking set.
    pub(super) fn tracked(
        &self,
        root: &Path,
        name: &str,
    ) -> Result<
        (
            Arc<DatasetFeatures>,
            usize,
            Arc<crate::tracking::TrackingSet>,
        ),
        String,
    > {
        let data = self.dataset(root)?;
        let index = data
            .objects
            .iter()
            .position(|table| table.name == name)
            .ok_or("unknown object table")?;
        let set = data.objects[index]
            .tracking
            .clone()
            .ok_or("object table has no tracking result")?;
        Ok((data, index, set))
    }

    pub(super) fn detection_point(
        table: &ObjectTable,
        set: &crate::tracking::TrackingSet,
        row: usize,
    ) -> crate::tracking::DetectionPoint {
        let [z, y, x] = table.positions[row];
        crate::tracking::DetectionPoint {
            row,
            id: table.ids.as_ref().and_then(|ids| ids.get(row)).copied(),
            t: set.time_of_row[row],
            x,
            y,
            z,
        }
    }

    /// One track: its detections in time order and its neighbours.
    pub fn tracking_track(
        &self,
        root: &Path,
        name: &str,
        track: u64,
    ) -> Result<crate::tracking::TrackDetail, String> {
        let (data, index, set) = self.tracked(root, name)?;
        let table = &data.objects[index];
        let node = set.tracks.get(&track).ok_or("unknown track")?;
        Ok(crate::tracking::TrackDetail {
            track_id: track,
            t_start: node.t_start,
            t_end: node.t_end,
            start_reason: node.start_reason,
            end_reason: node.end_reason,
            parents: node.parents.clone(),
            children: node.children.clone(),
            detections: node
                .rows
                .iter()
                .map(|&row| Self::detection_point(table, &set, row))
                .collect(),
            name: set.names.get(&track).cloned(),
        })
    }

    pub fn tracking_lineage(
        &self,
        root: &Path,
        name: &str,
        track: u64,
        up: Option<u32>,
        down: Option<u32>,
    ) -> Result<crate::tracking::LineageResponse, String> {
        let (_, _, set) = self.tracked(root, name)?;
        if !set.tracks.contains_key(&track) {
            return Err("unknown track".into());
        }
        Ok(set.lineage(track, up, down, 2_000))
    }

    pub(super) fn lineage_annotation_path(&self, root: &Path, name: &str) -> PathBuf {
        let mut hash = 0xcbf29ce484222325_u64;
        for byte in name.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        self.state_dataset_dir(root)
            .unwrap_or_else(|| root.join(".rozt-state"))
            .join("lineage-annotations")
            .join(format!("{hash:016x}.json"))
    }

    pub(super) fn read_lineage_annotations(
        &self,
        root: &Path,
        name: &str,
    ) -> Result<LineageAnnotationSnapshot, String> {
        let key = (root.to_owned(), name.to_owned());
        let mut cache = self
            .lineage_annotations
            .lock()
            .map_err(|_| "lineage annotation cache lock was poisoned")?;
        if let Some(snapshot) = cache.get(&key) {
            return Ok(snapshot.clone());
        }
        let path = self.lineage_annotation_path(root, name);
        let snapshot = if path.is_file() {
            serde_json::from_slice(&fs::read(&path).map_err(|error| error.to_string())?)
                .map_err(|error| format!("read {}: {error}", path.display()))?
        } else {
            LineageAnnotationSnapshot::default()
        };
        cache.insert(key, snapshot.clone());
        Ok(snapshot)
    }

    pub(super) fn write_lineage_annotations(
        &self,
        root: &Path,
        name: &str,
        snapshot: &LineageAnnotationSnapshot,
    ) -> Result<(), String> {
        let path = self.lineage_annotation_path(root, name);
        let parent = path
            .parent()
            .ok_or("lineage annotation path has no parent")?;
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let temporary = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(snapshot).map_err(|error| error.to_string())?;
        fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
        fs::rename(&temporary, &path).map_err(|error| error.to_string())
    }

    pub fn lineage_annotations(
        &self,
        root: &Path,
        name: &str,
    ) -> Result<LineageAnnotationSnapshot, String> {
        // Validate the table name before looking up a sidecar. This also prevents creating
        // annotation state for an arbitrary route component.
        let _ = self.tracked(root, name)?;
        self.read_lineage_annotations(root, name)
    }

    pub(super) fn division_outcome(
        daughters: &[u64],
        calls: &BTreeMap<u64, DaughterOutcome>,
    ) -> DivisionOutcome {
        if daughters
            .iter()
            .any(|daughter| !calls.contains_key(daughter))
        {
            return DivisionOutcome::Unreviewed;
        }
        if daughters.iter().any(|daughter| {
            matches!(
                calls[daughter],
                DaughterOutcome::Uncertain | DaughterOutcome::NotAssessable
            )
        }) {
            return DivisionOutcome::Uncertain;
        }
        let present = daughters
            .iter()
            .filter(|daughter| calls[daughter] == DaughterOutcome::Present)
            .count();
        if present == daughters.len() {
            DivisionOutcome::Both
        } else if present == 0 {
            DivisionOutcome::Neither
        } else {
            DivisionOutcome::One
        }
    }

    pub fn mutate_lineage_annotations(
        &self,
        root: &Path,
        name: &str,
        mutation: LineageAnnotationMutation,
    ) -> Result<LineageAnnotationSnapshot, String> {
        let (_, _, tracking) = self.tracked(root, name)?;
        let key = (root.to_owned(), name.to_owned());
        let mut cache = self
            .lineage_annotations
            .lock()
            .map_err(|_| "lineage annotation cache lock was poisoned")?;
        if !cache.contains_key(&key) {
            let path = self.lineage_annotation_path(root, name);
            let snapshot = if path.is_file() {
                serde_json::from_slice(&fs::read(&path).map_err(|error| error.to_string())?)
                    .map_err(|error| format!("read {}: {error}", path.display()))?
            } else {
                LineageAnnotationSnapshot::default()
            };
            cache.insert(key.clone(), snapshot);
        }
        let current = cache.get(&key).expect("inserted annotation snapshot");
        if current.revision != mutation.expected_revision {
            return Err(format!(
                "revision conflict: expected {}, current {}",
                mutation.expected_revision, current.revision
            ));
        }
        let mut next = current.clone();
        let validate_key = |key: &str| -> Result<String, String> {
            let key = key.trim();
            if key.is_empty() || key.len() > 128 {
                Err("property key must contain 1–128 bytes".into())
            } else {
                Ok(key.to_owned())
            }
        };
        match mutation.change {
            LineageAnnotationOperation::SetProperty { target, key, value } => {
                let key = validate_key(&key)?;
                match target {
                    LineagePropertyTarget::Track { track_id } => {
                        if !tracking.tracks.contains_key(&track_id) {
                            return Err("unknown track".into());
                        }
                        next.tracks.entry(track_id).or_default().insert(key, value);
                    }
                    LineagePropertyTarget::Lineage { lineage_id } => {
                        if !tracking
                            .lineage_of_track
                            .values()
                            .any(|id| *id == lineage_id)
                        {
                            return Err("unknown lineage".into());
                        }
                        next.lineages
                            .entry(lineage_id)
                            .or_default()
                            .insert(key, value);
                    }
                }
            }
            LineageAnnotationOperation::RemoveProperty { target, key } => {
                let key = validate_key(&key)?;
                let properties = match target {
                    LineagePropertyTarget::Track { track_id } => next.tracks.get_mut(&track_id),
                    LineagePropertyTarget::Lineage { lineage_id } => {
                        next.lineages.get_mut(&lineage_id)
                    }
                };
                if let Some(properties) = properties {
                    properties.remove(&key);
                }
                next.tracks.retain(|_, properties| !properties.is_empty());
                next.lineages.retain(|_, properties| !properties.is_empty());
            }
            LineageAnnotationOperation::SetDaughterOutcome {
                parent_track_id,
                daughter_track_id,
                outcome,
            } => {
                let parent = tracking
                    .tracks
                    .get(&parent_track_id)
                    .ok_or("unknown parent track")?;
                let daughters: Vec<u64> = parent.children.iter().map(|edge| edge.track).collect();
                if daughters.len() < 2 {
                    return Err("selected track is not a division event".into());
                }
                if !daughters.contains(&daughter_track_id) {
                    return Err("selected daughter does not belong to this division".into());
                }
                let division =
                    next.divisions
                        .entry(parent_track_id)
                        .or_insert_with(|| DivisionAnnotation {
                            parent_track_id,
                            daughters: BTreeMap::new(),
                            suggestions: BTreeMap::new(),
                            outcome: DivisionOutcome::Unreviewed,
                            suggested_outcome: None,
                        });
                division.daughters.insert(daughter_track_id, outcome);
                division
                    .daughters
                    .retain(|daughter, _| daughters.contains(daughter));
                division.outcome = Self::division_outcome(&daughters, &division.daughters);
            }
            LineageAnnotationOperation::ClearDaughterOutcome {
                parent_track_id,
                daughter_track_id,
            } => {
                let parent = tracking
                    .tracks
                    .get(&parent_track_id)
                    .ok_or("unknown parent track")?;
                let daughters: Vec<u64> = parent.children.iter().map(|edge| edge.track).collect();
                if !daughters.contains(&daughter_track_id) {
                    return Err("selected daughter does not belong to this division".into());
                }
                if let Some(division) = next.divisions.get_mut(&parent_track_id) {
                    division.daughters.remove(&daughter_track_id);
                    division.outcome = Self::division_outcome(&daughters, &division.daughters);
                    if division.daughters.is_empty() {
                        next.divisions.remove(&parent_track_id);
                    }
                }
            }
            LineageAnnotationOperation::SetDaughterSuggestion {
                parent_track_id,
                daughter_track_id,
                suggestion,
            } => {
                let parent = tracking
                    .tracks
                    .get(&parent_track_id)
                    .ok_or("unknown parent track")?;
                let daughters: Vec<u64> = parent.children.iter().map(|edge| edge.track).collect();
                if daughters.len() < 2 || !daughters.contains(&daughter_track_id) {
                    return Err("suggested daughter does not belong to this division".into());
                }
                if suggestion.model.trim().is_empty() || suggestion.model.len() > 256 {
                    return Err("suggestion model must contain 1–256 bytes".into());
                }
                if suggestion
                    .confidence
                    .is_some_and(|confidence| !(0.0..=1.0).contains(&confidence))
                {
                    return Err("suggestion confidence must be between zero and one".into());
                }
                let division =
                    next.divisions
                        .entry(parent_track_id)
                        .or_insert_with(|| DivisionAnnotation {
                            parent_track_id,
                            daughters: BTreeMap::new(),
                            suggestions: BTreeMap::new(),
                            outcome: DivisionOutcome::Unreviewed,
                            suggested_outcome: None,
                        });
                division.suggestions.insert(daughter_track_id, suggestion);
                let suggested_calls = division
                    .suggestions
                    .iter()
                    .map(|(daughter, suggestion)| (*daughter, suggestion.outcome))
                    .collect();
                division.suggested_outcome =
                    Some(Self::division_outcome(&daughters, &suggested_calls));
            }
            LineageAnnotationOperation::ClearDaughterSuggestion {
                parent_track_id,
                daughter_track_id,
            } => {
                let parent = tracking
                    .tracks
                    .get(&parent_track_id)
                    .ok_or("unknown parent track")?;
                let daughters: Vec<u64> = parent.children.iter().map(|edge| edge.track).collect();
                if let Some(division) = next.divisions.get_mut(&parent_track_id) {
                    division.suggestions.remove(&daughter_track_id);
                    let suggested_calls: BTreeMap<_, _> = division
                        .suggestions
                        .iter()
                        .map(|(daughter, suggestion)| (*daughter, suggestion.outcome))
                        .collect();
                    division.suggested_outcome = (!division.suggestions.is_empty())
                        .then(|| Self::division_outcome(&daughters, &suggested_calls));
                    if division.suggestions.is_empty() && division.daughters.is_empty() {
                        next.divisions.remove(&parent_track_id);
                    }
                }
            }
            LineageAnnotationOperation::ClearDivision { parent_track_id } => {
                if !tracking.tracks.contains_key(&parent_track_id) {
                    return Err("unknown parent track".into());
                }
                next.divisions.remove(&parent_track_id);
            }
        }
        next.revision = next.revision.wrapping_add(1);
        self.write_lineage_annotations(root, name, &next)?;
        cache.insert(key, next.clone());
        Ok(next)
    }

    pub fn tracking_overview(
        &self,
        root: &Path,
        name: &str,
        min_branch_events: usize,
        bubbles_only: bool,
        bubble_frames: u32,
        limit: usize,
    ) -> Result<Vec<crate::tracking::LineageComponent>, String> {
        let (_, _, set) = self.tracked(root, name)?;
        let annotations = self.read_lineage_annotations(root, name)?;
        let mut overview = set.overview(min_branch_events, bubbles_only, bubble_frames, limit);
        for component in &mut overview {
            let lineage_id = set.lineage_of(component.root).unwrap_or(component.root);
            component.properties = annotations
                .lineages
                .get(&lineage_id)
                .cloned()
                .unwrap_or_default();
            for (parent, annotation) in &annotations.divisions {
                if set.lineage_of(*parent) != Some(lineage_id) {
                    continue;
                }
                if annotation.outcome != DivisionOutcome::Unreviewed {
                    component.annotated_divisions += 1;
                }
                match annotation.outcome {
                    DivisionOutcome::Both => component.both += 1,
                    DivisionOutcome::One => component.one += 1,
                    DivisionOutcome::Neither => component.neither += 1,
                    DivisionOutcome::Uncertain => component.uncertain += 1,
                    DivisionOutcome::Unreviewed => {}
                }
            }
        }
        Ok(overview)
    }

    /// The track and timepoint of a detection id (an object row or a label pixel value).
    pub fn tracking_resolve(
        &self,
        root: &Path,
        name: &str,
        id: u64,
    ) -> Result<crate::tracking::Resolved, String> {
        let (data, index, set) = self.tracked(root, name)?;
        let row = *data.objects[index]
            .rows_by_id
            .get(&id)
            .ok_or("detection id is not in the table")?;
        Ok(crate::tracking::Resolved {
            id,
            row,
            track_id: set.track_of(row).ok_or("row has no track")?,
            t: set.time_of_row[row],
        })
    }

    /// Track trails around timepoint `t`: every track with a detection inside `bounds` at `t`,
    /// as a polyline through its detections from `t - back` to `t + forward`, plus connectors
    /// to parents and children whose ends fall inside that window. With `drift`, every point is
    /// moved into timepoint `t`'s stage position, so trails show cell motion and not stage
    /// motion. At most `max_tracks` tracks, chosen deterministically by id hash.
    #[allow(clippy::too_many_arguments)]
    pub fn tracking_trails(
        &self,
        root: &Path,
        name: &str,
        t: u32,
        back: u32,
        forward: u32,
        bounds: [f64; 6],
        drift: bool,
        max_tracks: usize,
        only: Option<&[u64]>,
        any_time: bool,
    ) -> Result<crate::tracking::TrailsResponse, String> {
        let (data, index, set) = self.tracked(root, name)?;
        let table = &data.objects[index];
        let lo = t.saturating_sub(back);
        let hi = t.saturating_add(forward);
        let mut tracks: BTreeSet<u64> = match only {
            Some(only) => only
                .iter()
                .copied()
                .filter(|id| set.tracks.contains_key(id))
                .collect(),
            // Every track with a detection in view anywhere in the window.
            None if any_time => self
                .matching_rows(root, table, bounds, false, None, None)?
                .into_iter()
                .filter(|&row| (lo..=hi).contains(&set.time_of_row[row]))
                .filter_map(|row| set.track_of(row))
                .collect(),
            None => self
                .matching_rows(root, table, bounds, false, None, Some(t))?
                .into_iter()
                .filter_map(|row| set.track_of(row))
                .collect(),
        };
        let total = tracks.len();
        if tracks.len() > max_tracks {
            let threshold = decimation_threshold(tracks.len(), max_tracks);
            tracks.retain(|id| threshold.is_none_or(|limit| splitmix64(*id) < limit));
            while tracks.len() > max_tracks {
                tracks.pop_last();
            }
        }
        let drift = drift.then_some(set.drift_voxels.as_ref()).flatten();
        let place = |row: usize| -> [f64; 4] {
            let [z, mut y, mut x] = table.positions[row];
            let tp = set.time_of_row[row];
            if let Some(offsets) = drift {
                let at = |time: u32| offsets.get(time as usize).copied().unwrap_or([0.0, 0.0]);
                let [dy0, dx0] = at(tp);
                let [dy1, dx1] = at(t);
                y += dy1 - dy0;
                x += dx1 - dx0;
            }
            [f64::from(tp), z, y, x]
        };
        let in_window = |row: usize| (lo..=hi).contains(&set.time_of_row[row]);
        let mut segments = Vec::new();
        // (kind, row): a division at the dividing track's last row, a merge at the merged
        // track's first row. Either side of the event being drawn is enough to show it.
        let mut events = BTreeSet::new();
        for track in &tracks {
            let node = &set.tracks[track];
            let rows: Vec<usize> = node
                .rows
                .iter()
                .copied()
                .filter(|&r| in_window(r))
                .collect();
            // The track's own path, broken where frames are missing: gap closures are drawn as
            // separate connectors, like gap links between tracks.
            let mut piece: Vec<[f64; 4]> = Vec::new();
            for (index, &row) in rows.iter().enumerate() {
                if index > 0 {
                    let previous = rows[index - 1];
                    if set.time_of_row[row] > set.time_of_row[previous] + 1 {
                        segments.push(crate::tracking::TrailSegment {
                            track: *track,
                            kind: None,
                            points: std::mem::take(&mut piece),
                        });
                        segments.push(crate::tracking::TrailSegment {
                            track: *track,
                            kind: Some(3),
                            points: vec![place(previous), place(row)],
                        });
                    }
                }
                piece.push(place(row));
            }
            if !piece.is_empty() {
                segments.push(crate::tracking::TrailSegment {
                    track: *track,
                    kind: None,
                    points: piece,
                });
            }
            let first = node.rows[0];
            let last = *node.rows.last().expect("non-empty");
            for edge in &node.parents {
                let parent_last = *set.tracks[&edge.track].rows.last().expect("non-empty");
                if in_window(first) && in_window(parent_last) {
                    segments.push(crate::tracking::TrailSegment {
                        track: *track,
                        kind: Some(edge.kind),
                        points: vec![place(parent_last), place(first)],
                    });
                }
                if edge.kind == 1 {
                    events.insert((1u8, parent_last, edge.track));
                }
            }
            if node.parents.iter().any(|edge| edge.kind == 2) {
                events.insert((2, first, *track));
            }
            if node.children.iter().any(|edge| edge.kind == 1) {
                events.insert((1, last, *track));
            }
            for edge in node.children.iter().filter(|edge| edge.kind == 2) {
                events.insert((2, set.tracks[&edge.track].rows[0], edge.track));
            }
        }
        let events = events
            .into_iter()
            .filter(|&(_, row, _)| in_window(row))
            .map(|(kind, row, track)| crate::tracking::TrailEvent {
                track,
                kind,
                at: place(row),
            })
            .collect();
        Ok(crate::tracking::TrailsResponse {
            t,
            total_tracks: total,
            drift_applied: drift.is_some(),
            segments,
            events,
        })
    }

    /// A numeric column over time for each of `tracks`.
    pub fn tracking_series(
        &self,
        root: &Path,
        name: &str,
        tracks: &[u64],
        column: &str,
    ) -> Result<Vec<crate::tracking::TrackSeries>, String> {
        let (data, index, set) = self.tracked(root, name)?;
        let table = &data.objects[index];
        let values = Self::numeric_column(table, column)?;
        let elapsed = set
            .elapsed_column
            .as_deref()
            .and_then(|c| Self::numeric_column(table, c).ok());
        tracks
            .iter()
            .map(|track| {
                let node = set
                    .tracks
                    .get(track)
                    .ok_or_else(|| format!("unknown track {track}"))?;
                Ok(crate::tracking::TrackSeries {
                    track_id: *track,
                    points: node
                        .rows
                        .iter()
                        .map(|&row| crate::tracking::SeriesPoint {
                            t: set.time_of_row[row],
                            elapsed: elapsed.map(|e| e[row]).filter(|v| v.is_finite()),
                            value: values[row].is_finite().then_some(values[row]),
                            id: table.ids.as_ref().map(|ids| ids[row]),
                        })
                        .collect(),
                })
            })
            .collect()
    }

    /// The population band of a column over time: the tracks with a detection inside `bounds`
    /// at `t` (and passing `gate`), summarised per timepoint as quantiles, plus up to
    /// `max_lines` of their series for thin lines.
    #[allow(clippy::too_many_arguments)]
    pub fn tracking_band(
        &self,
        root: &Path,
        name: &str,
        column: &str,
        t: u32,
        bounds: [f64; 6],
        gate: Option<&GateDefinition>,
        max_lines: usize,
    ) -> Result<crate::tracking::BandResponse, String> {
        let (data, index, set) = self.tracked(root, name)?;
        let table = &data.objects[index];
        let values = Self::numeric_column(table, column)?;
        let tracks: BTreeSet<u64> = self
            .matching_rows(root, table, bounds, false, gate, Some(t))?
            .into_iter()
            .filter_map(|row| set.track_of(row))
            .collect();
        let mut by_time: BTreeMap<u32, Vec<f64>> = BTreeMap::new();
        for track in &tracks {
            for &row in &set.tracks[track].rows {
                if values[row].is_finite() {
                    by_time
                        .entry(set.time_of_row[row])
                        .or_default()
                        .push(values[row]);
                }
            }
        }
        let bins = by_time
            .into_iter()
            .map(|(t, mut v)| {
                v.sort_by(f64::total_cmp);
                let q = |p: f64| v[((p * (v.len() - 1) as f64).round() as usize).min(v.len() - 1)];
                crate::tracking::BandBin {
                    t,
                    count: v.len(),
                    p10: q(0.1),
                    p50: q(0.5),
                    p90: q(0.9),
                }
            })
            .collect();
        let mut sample: Vec<u64> = tracks.iter().copied().collect();
        sample.sort_by_key(|id| (splitmix64(*id), *id));
        sample.truncate(max_lines);
        sample.sort_unstable();
        Ok(crate::tracking::BandResponse {
            tracks: tracks.len(),
            bins,
            lines: self.tracking_series(root, name, &sample, column)?,
        })
    }

    pub fn inspect_object(
        &self,
        root: &Path,
        name: &str,
        row: usize,
    ) -> Result<serde_json::Value, String> {
        let data = self.dataset(root)?;
        let table = data
            .objects
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown object table")?;
        let p = *table
            .positions
            .get(row)
            .ok_or("object row is outside the table")?;
        let review = self.review(root, table)?;
        let id = table.ids.as_ref().and_then(|ids| ids.get(row)).copied();
        let (toggled, deleted) = logical_review_flags(table, &review, row);
        let mut columns = serde_json::Map::new();
        for (name, values) in &table.columns {
            let value = match values {
                ColumnValues::Number(v) => {
                    if v[row].is_finite() {
                        serde_json::json!(v[row])
                    } else {
                        serde_json::Value::Null
                    }
                }
                ColumnValues::Text(v) => serde_json::json!(v[row]),
            };
            columns.insert(name.clone(), value);
        }
        Ok(
            serde_json::json!({"row":row,"id":id,"x":p[2],"y":p[1],"z":p[0],"toggled":toggled,"deleted":deleted,"columns":columns}),
        )
    }

    pub fn inspect_object_id(
        &self,
        root: &Path,
        name: &str,
        id: u64,
    ) -> Result<serde_json::Value, String> {
        let data = self.dataset(root)?;
        let table = Self::table(&data, name)?;
        let row = table
            .rows_by_id
            .get(&id)
            .copied()
            .ok_or("object ID is not present in the table")?;
        self.inspect_object(root, name, row)
    }

    pub fn region_counts(
        &self,
        root: &Path,
        label_name: &str,
        object_name: &str,
    ) -> Result<Vec<RegionCount>, String> {
        let data = self.dataset(root)?;
        let label = data
            .labels
            .iter()
            .find(|v| v.name == label_name)
            .ok_or("unknown label layer")?;
        let table = data
            .objects
            .iter()
            .find(|v| v.name == object_name)
            .ok_or("unknown object table")?;
        let shape = label.levels[0];
        let mut counts = HashMap::<u64, usize>::new();
        let mut tiles = HashMap::<(u32, u32, u32), (Vec<u64>, u32)>::new();
        const EDGE: u32 = 256;
        for p in &table.positions {
            let x = p[2].round() as i64;
            let y = p[1].round() as i64;
            let z = p[0].round() as i64;
            if x < 0
                || y < 0
                || z < 0
                || x >= shape[0] as i64
                || y >= shape[1] as i64
                || z >= shape[2] as i64
            {
                continue;
            }
            let (x, y, z) = (x as u32, y as u32, z as u32);
            let key = (z, y / EDGE, x / EDGE);
            if let std::collections::hash_map::Entry::Vacant(entry) = tiles.entry(key) {
                let x0 = key.2 * EDGE;
                let y0 = key.1 * EDGE;
                let w = EDGE.min(shape[0] - x0);
                let h = EDGE.min(shape[1] - y0);
                let (ids, _, _) = self.read_label_region(label, 0, x0, y0, w, h, z, 0)?;
                entry.insert((ids, w));
            }
            let (ids, w) = &tiles[&key];
            let id = ids[((y % EDGE) * *w + (x % EDGE)) as usize];
            *counts.entry(id).or_default() += 1;
        }
        let mut result = counts
            .into_iter()
            .map(|(id, count)| {
                let atlas = label.properties.get(&id).or_else(|| data.atlas.get(&id));
                RegionCount {
                    id,
                    name: atlas.and_then(|v| v.name.clone()),
                    acronym: atlas.and_then(|v| v.acronym.clone()),
                    count,
                }
            })
            .collect::<Vec<_>>();
        result.sort_by(|a, b| b.count.cmp(&a.count).then(a.id.cmp(&b.id)));
        Ok(result)
    }

    pub(super) fn label_array(
        &self,
        label: &LabelLayer,
        level: usize,
    ) -> Result<Arc<CachedLabelArray>, String> {
        let path = label.paths[level].clone();
        let key = (label.root.clone(), path.clone());
        if let Some(array) = self
            .label_arrays
            .lock()
            .map_err(|_| "label array cache lock was poisoned")?
            .get_cloned(&key)
        {
            return Ok(array);
        }
        let opened = Arc::new(CachedLabelArray {
            info: read_array_info(&label.root, &path).map_err(|error| error.to_string())?,
            reader: LocalArrayReader::open(&label.root, &path)?,
        });
        let mut arrays = self
            .label_arrays
            .lock()
            .map_err(|_| "label array cache lock was poisoned")?;
        if let Some(existing) = arrays.get_cloned(&key) {
            return Ok(existing);
        }
        arrays.insert(key, opened.clone());
        Ok(opened)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn read_label_plane_region(
        &self,
        label: &LabelLayer,
        level: usize,
        plane: OrthogonalPlane,
        u: u32,
        v: u32,
        width: u32,
        height: u32,
        cut: u32,
        t: u32,
    ) -> Result<(Vec<u64>, u32, u32), String> {
        let array = self.label_array(label, level)?;
        let mut start = vec![0; array.info.shape.len()];
        let mut shape = vec![1; array.info.shape.len()];
        let (h_axis, v_axis, cut_axis) = plane.axes();
        for (i, axis) in label.axes.iter().enumerate() {
            let spatial_axis = match axis.as_str() {
                "x" => Some(0),
                "y" => Some(1),
                "z" => Some(2),
                "t" => {
                    start[i] = t.min(label.timepoints.saturating_sub(1)) as u64;
                    None
                }
                _ => None,
            };
            if spatial_axis == Some(h_axis) {
                start[i] = u as u64;
                shape[i] = width as u64;
            } else if spatial_axis == Some(v_axis) {
                start[i] = v as u64;
                shape[i] = height as u64;
            } else if spatial_axis == Some(cut_axis) {
                start[i] = cut.min(label.levels[level][cut_axis].saturating_sub(1)) as u64;
            }
        }
        let bytes = array.reader.read_region(&start, &shape)?;
        let values = decode_ids(&bytes, &array.info.dtype)?;
        Ok((values, width, height))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn read_label_region(
        &self,
        label: &LabelLayer,
        level: usize,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        z: u32,
        t: u32,
    ) -> Result<(Vec<u64>, u32, u32), String> {
        self.read_label_plane_region(label, level, OrthogonalPlane::Xy, x, y, width, height, z, t)
    }
}
