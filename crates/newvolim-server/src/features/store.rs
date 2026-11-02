use super::discovery::{hashed_color, hashed_domain_color};
use super::review::ReviewFeatures;
use super::trash::SegmentationTrash;
use super::{
    model::{DatasetFeatures, MeasurementTable, ObjectTable},
    object_io::trail_event_color,
    operations::{decimation_key, decimation_threshold, object_measurement_color},
    segmentation_summary::segmentation_summaries,
};
use fs2::FileExt;
use newvolim_protocol::{
    FeatureManifest, LabelSummary, ObjectOverlayRequest, OrthogonalPlane, SelectedLabel3dRequest,
    TrackingEditRequest, TrackingEditResponse,
};
use newvolim_residency::points::{
    MarkerLayerStats, MarkerPoint, MarkerSegment, MarkerSet, MaskVolume,
};
#[cfg(test)]
use ngff_label_map::DomainId;
use ngff_label_map::{EntityKey, IdScope, IdentityResolver, ScopedId, TrackingIdentityState};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
};

/// Stable only for this server process, exactly matching the lifetime of Palace's GPU caches.
/// Zero remains reserved for masks decoded from an external wire payload without cache identity.
static NEXT_MASK_CACHE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[derive(Clone)]
pub(crate) struct FeatureStore {
    catalog: FeatureCatalog,
    labels: LabelFeatureStore,
    tracking: TrackingFeatureStore,
    queries: ObjectQueryStore,
    review_service: ReviewFeatures,
    trash: SegmentationTrash,
}

impl Default for FeatureStore {
    fn default() -> Self {
        let catalog = FeatureCatalog::default();
        let queries = ObjectQueryStore::with_marker_capacity(8);
        let review_gates = review_gate_store::ReviewGateStore::default();
        let reviews = ReviewFeatures::new(catalog.clone(), review_gates);
        Self {
            trash: SegmentationTrash::new(catalog.clone(), queries.clone(), reviews.clone()),
            review_service: reviews,
            catalog,
            labels: LabelFeatureStore::default(),
            tracking: TrackingFeatureStore::default(),
            queries,
        }
    }
}

mod catalog;
pub(super) use catalog::FeatureCatalog;

mod cache;

mod labels;
use labels::identity::LabelIdentityResolver;
use labels::identity_segment_maps::IdentitySegmentMaps;
use labels::proofreading_context::ProofreadingContext;
use labels::state::LabelFeatureStore;
use labels::LabelFeatures;

mod query_store;
pub(super) use query_store::ObjectQueryStore;

mod read_context;
use read_context::FeatureReadContext;

mod review_gate_store;
pub(super) use review_gate_store::ReviewGateStore;

pub(super) use labels::segment_map;

mod tracking;
use tracking::state::TrackingFeatureStore;
use tracking::TrackingFeatures;

impl FeatureStore {
    fn read_context(&self) -> FeatureReadContext {
        FeatureReadContext {
            catalog: self.catalog.clone(),
            labels: self.labels.clone(),
            identity_maps: self.identity_segment_maps(),
            reviews: self.review_service.clone(),
            tracking: self.tracking.clone(),
        }
    }

    fn identity_segment_maps(&self) -> IdentitySegmentMaps {
        IdentitySegmentMaps::new(
            self.labels.segment_maps.clone(),
            self.catalog.state_root.clone(),
        )
    }

    pub(crate) fn labels(&self) -> LabelFeatures {
        LabelFeatures::new(self.read_context())
    }

    pub(crate) fn tracking(&self) -> TrackingFeatures {
        TrackingFeatures::new(self.read_context())
    }

    pub(crate) fn reviews(&self) -> ReviewFeatures {
        self.review_service.clone()
    }

    pub(crate) fn trash(&self) -> SegmentationTrash {
        self.trash.clone()
    }

    pub(crate) fn segment_maps(&self) -> segment_map::SegmentMapFeatures {
        segment_map::SegmentMapFeatures::new(ProofreadingContext {
            catalog: self.catalog.clone(),
            labels: self.labels.clone(),
            identity_maps: self.identity_segment_maps(),
        })
    }

    pub fn invalidate_discovery(&self) -> Result<(), String> {
        self.catalog
            .datasets
            .lock()
            .map_err(|_| "feature cache lock was poisoned")?
            .clear();
        self.queries
            .markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .clear();
        self.review_service.clear_gate_tokens()?;
        self.labels
            .arrays
            .lock()
            .map_err(|_| "label array cache lock was poisoned")?
            .clear();
        self.labels.segment_maps.clear()?;
        Ok(())
    }

    /// Invalidate only datasets whose catalog identity or feature root changed. An ordinary
    /// no-change rescan must not evict gigabyte-scale tables, marker sets, or label readers for
    /// unrelated open images.
    pub fn invalidate_roots(&self, roots: &HashSet<PathBuf>) -> Result<(), String> {
        if roots.is_empty() {
            return Ok(());
        }
        self.catalog
            .datasets
            .lock()
            .map_err(|_| "feature cache lock was poisoned")?
            .retain(|root| !roots.contains(root));
        self.queries
            .markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .retain(|root| !roots.contains(root));
        self.review_service.retain_gate_tokens_for_roots(roots)?;
        self.labels
            .arrays
            .lock()
            .map_err(|_| "label array cache lock was poisoned")?
            .retain(|(root, _)| !roots.contains(root));
        self.labels.segment_maps.remove_roots(roots)?;
        self.labels.region_graphs.remove_roots(roots)?;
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
            key.push_str(&format!(
                "|{}",
                self.review_service.review(root, table)?.revision
            ));
        }
        if let Some((cached_key, set)) = self
            .queries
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
        let set = Arc::new(super::overlay_loader::load_marker_payloads(set)?);
        self.queries
            .markers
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
            segment_maps: self.identity_segment_maps(),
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
            let (mut ids, width, height) = self
                .labels()
                .read_label_region(label, level, 0, 0, shape[0], shape[1], z, request.t)?;
            if width != shape[0] || height != shape[1] || ids.len() != plane_len {
                return Err("selected label plane has an unexpected shape".into());
            }
            if label.segment_map.is_none() && label.region_graph.is_none() {
                self.labels.dense_edits.apply_plane(
                    self.state_dataset_dir(root),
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
            let mut rows = self.review_service.matching_rows(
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
        let response = self.tracking().tracking_trails(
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

    pub fn with_state_root(state_root: Option<PathBuf>) -> Self {
        let mut store = Self::default();
        store.catalog.state_root = state_root.map(Arc::new);
        store.review_service = ReviewFeatures::new(
            store.catalog.clone(),
            review_gate_store::ReviewGateStore::default(),
        );
        store.trash = SegmentationTrash::new(
            store.catalog.clone(),
            store.queries.clone(),
            store.review_service.clone(),
        );
        store
    }

    pub(super) fn dataset(&self, root: &Path) -> Result<Arc<DatasetFeatures>, String> {
        self.catalog.dataset(root)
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
        let content_revision =
            crate::scientific_session_registry::get_or_default().revision_for("", root)?;
        let segmentations = segmentation_summaries(root, &data);
        let labels = data
            .labels
            .iter()
            .map(|label| {
                let resolver = LabelIdentityResolver {
                    segment_maps: self.identity_segment_maps(),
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
            segment_maps: self.identity_segment_maps(),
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
        self.catalog.state_dataset_dir(root)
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
        self.catalog
            .datasets
            .lock()
            .map_err(|_| "feature cache lock was poisoned")?
            .remove(&root.to_owned());
        self.queries
            .markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .remove(&root.to_owned());
        self.review_service.invalidate_dataset(root)?;
        Ok(())
    }
}
