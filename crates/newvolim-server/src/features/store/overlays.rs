use std::{
    collections::HashMap,
    path::Path,
    sync::{atomic::Ordering, Arc},
};

use newvolim_protocol::{ObjectOverlayRequest, OrthogonalPlane, SelectedLabel3dRequest};
use newvolim_residency::points::{
    MarkerLayerStats, MarkerPoint, MarkerSegment, MarkerSet, MaskVolume,
};
use ngff_label_map::{EntityKey, IdScope, IdentityResolver, ScopedId};

use crate::features::{
    discovery::{hashed_color, hashed_domain_color},
    label_map_adapter::{domain_to_engine, entity_to_engine, generation_to_engine},
    model::{DatasetFeatures, ObjectTable},
    object_io::trail_event_color,
    operations::{decimation_key, decimation_threshold, object_measurement_color},
    overlay_loader,
};

use super::{
    catalog::FeatureCatalog,
    labels::{
        identity::LabelIdentityResolver, identity_segment_maps::IdentitySegmentMaps,
        state::LabelFeatureStore, LabelFeatures,
    },
    query_store::ObjectQueryStore,
    tracking::TrackingFeatures,
};
use crate::features::review::ReviewFeatures;

/// Stable only for this server process, exactly matching the lifetime of Palace's GPU caches.
/// Zero remains reserved for masks decoded from an external wire payload without cache identity.
static NEXT_MASK_CACHE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Builds cacheable 3D object, trail, and categorical-label overlay resources.
///
/// The service borrows no request/session state. Its explicit collaborators share the
/// authoritative discovery, identity, review, label-array, and marker caches owned by
/// [`super::FeatureStore`].
pub(crate) struct OverlayFeatures {
    catalog: FeatureCatalog,
    labels: LabelFeatures,
    label_store: LabelFeatureStore,
    identity_maps: IdentitySegmentMaps,
    reviews: ReviewFeatures,
    queries: ObjectQueryStore,
    tracking: TrackingFeatures,
    render_extensions: Arc<newvolim_render::RenderExtensions>,
}

impl OverlayFeatures {
    pub(super) fn new(
        catalog: FeatureCatalog,
        labels: LabelFeatures,
        label_store: LabelFeatureStore,
        identity_maps: IdentitySegmentMaps,
        reviews: ReviewFeatures,
        queries: ObjectQueryStore,
        tracking: TrackingFeatures,
        render_extensions: Arc<newvolim_render::RenderExtensions>,
    ) -> Self {
        Self {
            catalog,
            labels,
            label_store,
            identity_maps,
            reviews,
            queries,
            tracking,
            render_extensions,
        }
    }

    fn table<'a>(data: &'a DatasetFeatures, name: &str) -> Result<&'a ObjectTable, String> {
        data.objects
            .iter()
            .find(|table| table.name == name)
            .ok_or_else(|| "unknown object table".into())
    }

    fn validate_feature_name(name: &str) -> Result<(), String> {
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
            Err("invalid segmentation name".into())
        } else {
            Ok(())
        }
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
        let data = self.catalog.dataset(root)?;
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
            key.push_str(&format!("|{}", self.reviews.review(root, table)?.revision));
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
        let set = Arc::new(overlay_loader::load_marker_payloads(
            self.render_extensions.as_ref(),
            set,
        )?);
        self.queries
            .markers
            .lock()
            .map_err(|_| "marker cache lock was poisoned")?
            .insert(root.to_owned(), (key, set.clone()));
        Ok(set)
    }

    fn push_selected_label_volume(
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
            segment_maps: self.identity_maps.clone(),
            root,
            data,
            label,
        };
        let metadata = resolver.graph().metadata();
        let display_domain = &metadata.default_display_domain;
        let requested_color_domain = request.color_domain.as_ref().map(domain_to_engine);
        let color_domain = requested_color_domain.as_ref().unwrap_or(display_domain);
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
            let target = selection
                .entity
                .clone()
                .map(entity_to_engine)
                .unwrap_or_else(|| EntityKey {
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
                if generation_to_engine(expected) != members.generation {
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
                .labels
                .read_label_region(label, level, 0, 0, shape[0], shape[1], z, request.t)?;
            if width != shape[0] || height != shape[1] || ids.len() != plane_len {
                return Err("selected label plane has an unexpected shape".into());
            }
            if label.segment_map.is_none() && label.region_graph.is_none() {
                self.label_store.dense_edits.apply_plane(
                    self.catalog.state_dataset_dir(root),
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
        // Newly authored layers and fully erased selections have no renderable support.
        // Do not pass an inverted occupied box or empty palette to native mask upload.
        if occupied_max_xyz == [0; 3] {
            return Ok(());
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

    fn build_object_markers(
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
            let mut rows = self.reviews.matching_rows(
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
            let color_column = request
                .color_by
                .map(usize::try_from)
                .transpose()
                .map_err(|_| "color column index exceeds this platform")?;
            let size_column = request
                .size_by
                .map(usize::try_from)
                .transpose()
                .map_err(|_| "size column index exceeds this platform")?;
            let marker_values = color_column.and_then(|column| table.columns.get(column)).map(|(_, values)| values);
            let color_values = color_column
                .and_then(|column| table.columns.get(column))
                .and_then(|(_, values)| values.as_numbers());
            let categorical_domain = color_column.and_then(|column| {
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
            let size_values = size_column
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
                    .then_some(marker_values)
                    .flatten()
                    .and_then(|values| values.marker_value(row))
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
    fn push_trail_segments(
        &self,
        root: &Path,
        request: &ObjectOverlayRequest,
        trails: &newvolim_protocol::TrailOverlay,
        t: u32,
        spacing_xyz: [f64; 3],
        set: &mut MarkerSet,
    ) -> Result<(), String> {
        let response = self.tracking.tracking_trails(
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
}

#[cfg(test)]
mod surface_annotation_tests {
    use super::*;
    use crate::features::store::FeatureStore;

    #[test]
    fn empty_authored_layer_has_no_native_mask_payload() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("image.ome.zarr");
        std::fs::create_dir_all(root.join("0")).unwrap();
        std::fs::write(root.join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
        std::fs::write(root.join(".zattrs"), r#"{"multiscales":[{"axes":[{"name":"z","type":"space"},{"name":"y","type":"space"},{"name":"x","type":"space"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[3,2,4]}]}]}]}"#).unwrap();
        std::fs::write(root.join("0/.zarray"), r#"{"zarr_format":2,"shape":[3,4,5],"chunks":[3,4,5],"dtype":"|u1","compressor":null,"fill_value":0,"order":"C","filters":null}"#).unwrap();
        let store = FeatureStore::with_state_root(Some(temporary.path().join("state")));
        store
            .create_authored_label(
                &root,
                "paint",
                &crate::features::store::AuthoredLabelSource {
                    locator: newvolim_protocol::CanonicalDatasetId::new("empty-layer-test".into())
                        .unwrap(),
                    revision: "test-source-v1".into(),
                },
            )
            .unwrap();
        let request = SelectedLabel3dRequest {
            name: "paint".into(),
            all: true,
            selections: vec![],
            color_domain: None,
            shaded: false,
            opacity: 1.0,
            surface_only: false,
            exclude_volume_boundary: false,
            t: 0,
            segment_map_revision: Some(0),
        };
        let markers = store
            .overlays()
            .scene_markers(&root, &[], &[request], [4., 2., 3.], 100)
            .unwrap();
        assert!(
            markers.masks.is_empty(),
            "empty annotations must not allocate native mask resources"
        );
    }
}
