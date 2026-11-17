#[cfg(test)]
use crate::features::discovery::measurement_color;

use std::{collections::BTreeMap, path::Path, sync::Arc};

#[cfg(test)]
use std::collections::{BTreeSet, HashMap};

use newvolim_io::{read_array_info, LocalArrayReader};
#[cfg(test)]
use newvolim_protocol::GateDefinition;
use newvolim_protocol::{LabelInspection, OrthogonalPlane};
#[cfg(test)]
use ngff_label_map::RelationKind;
use ngff_label_map::{DomainId, EntityKey, IdScope, IdentityResolver, ScopedId};

use self::{identity_segment_maps::IdentitySegmentMaps, state::LabelFeatureStore};
use super::catalog::FeatureCatalog;
#[cfg(test)]
use crate::features::discovery::hashed_domain_color;
use crate::features::discovery::{
    decode_ids, hashed_color, open_staged_label, read_label_plane_region,
};
use crate::features::label_map_adapter::entity_to_wire;
use crate::features::model::LabelLayer;
#[cfg(test)]
use crate::features::model::{ObjectTable, ReviewDisk};
#[cfg(test)]
use crate::features::operations::logical_review_flags;
#[cfg(test)]
use crate::features::review::ReviewFeatures;
use identity::LabelIdentityResolver;
use state::CachedLabelArray;

pub(in crate::features) mod plane_sampling;

pub(super) mod identity;
pub(super) mod identity_segment_maps;
pub(super) mod proofreading_context;
pub(super) mod region_graph;
pub(in crate::features) mod segment_map;
pub(super) mod state;

#[cfg(test)]
enum LabelReviewFilter<'a> {
    Objects(
        &'a ObjectTable,
        ReviewDisk,
        bool,
        Option<Vec<bool>>,
        Option<Vec<bool>>,
    ),
    Labels(ReviewDisk, bool),
}

#[allow(clippy::too_many_arguments)]
fn render_staged_label_plane_tile(
    label: &LabelLayer,
    plane: OrthogonalPlane,
    level: usize,
    cut: u32,
    tile_u: u32,
    tile_v: u32,
    edge: u32,
    outline: bool,
    opacity: f32,
) -> Result<Vec<u8>, String> {
    let level = level.min(label.paths.len().saturating_sub(1));
    let shape = label.levels[level];
    let (h_axis, v_axis, cut_axis) = plane.axes();
    let x0 = tile_u.saturating_mul(edge);
    let y0 = tile_v.saturating_mul(edge);
    if x0 >= shape[h_axis] || y0 >= shape[v_axis] {
        return Err("label tile lies outside the staged array".into());
    }
    let width = edge.min(shape[h_axis] - x0);
    let height = edge.min(shape[v_axis] - y0);
    let halo_x0 = x0.saturating_sub(1);
    let halo_y0 = y0.saturating_sub(1);
    let halo_x1 = (x0 + width + 1).min(shape[h_axis]);
    let halo_y1 = (y0 + height + 1).min(shape[v_axis]);
    let scaled_cut =
        ((cut as u64 * shape[cut_axis] as u64) / label.levels[0][cut_axis].max(1) as u64) as u32;
    let (ids, halo_width, _) = read_label_plane_region(
        label,
        level,
        plane,
        halo_x0,
        halo_y0,
        halo_x1 - halo_x0,
        halo_y1 - halo_y0,
        scaled_cut,
        0,
    )?;
    let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut rgba = vec![0_u8; width as usize * height as usize * 4];
    for y in 0..height {
        for x in 0..width {
            let hx = (x0 + x - halo_x0) as usize;
            let hy = (y0 + y - halo_y0) as usize;
            let id = ids[hy * halo_width as usize + hx];
            if id == 0 {
                continue;
            }
            if outline {
                let at = |xx: isize, yy: isize| -> u64 {
                    if xx < 0 || yy < 0 || xx >= halo_width as isize {
                        0
                    } else {
                        ids.get(yy as usize * halo_width as usize + xx as usize)
                            .copied()
                            .unwrap_or(0)
                    }
                };
                if at(hx as isize - 1, hy as isize) == id
                    && at(hx as isize + 1, hy as isize) == id
                    && at(hx as isize, hy as isize - 1) == id
                    && at(hx as isize, hy as isize + 1) == id
                {
                    continue;
                }
            }
            let color = label
                .colors
                .get(&id)
                .copied()
                .unwrap_or_else(|| hashed_color(id));
            let out = (y as usize * width as usize + x as usize) * 4;
            rgba[out..out + 3].copy_from_slice(&color[..3]);
            rgba[out + 3] = ((alpha as u16 * color[3] as u16) / 255) as u8;
        }
    }
    let frame =
        palace_png::RgbaFrame::new(width, height, rgba).map_err(|error| error.to_string())?;
    Ok(palace_png::encode_rgba(&frame))
}

#[derive(Clone)]
pub(crate) struct LabelFeatures {
    catalog: FeatureCatalog,
    labels: LabelFeatureStore,
    identity_maps: IdentitySegmentMaps,
    /// Needed only by the legacy PNG-rendering regression helpers. Production label tiles
    /// carry raw identities to the browser and do not depend on review state.
    #[cfg(test)]
    reviews: ReviewFeatures,
}

impl LabelFeatures {
    pub(super) fn new(
        catalog: FeatureCatalog,
        labels: LabelFeatureStore,
        identity_maps: IdentitySegmentMaps,
        #[cfg(test)] reviews: ReviewFeatures,
    ) -> Self {
        Self {
            catalog,
            labels,
            identity_maps,
            #[cfg(test)]
            reviews,
        }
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
        let data = self.catalog.dataset(root)?;
        let label = data
            .labels
            .iter()
            .find(|label| label.name == name)
            .ok_or_else(|| format!("unknown label layer {name}"))?;
        let resolver = LabelIdentityResolver {
            segment_maps: self.identity_maps.clone(),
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
}

impl LabelFeatures {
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
    /// Raw IDs on an IMAGE-aligned virtual grid. The slice is image-level0;
    /// source label coordinates are derived from calibrated NGFF transforms.
    pub fn image_aligned_label_plane_id_tile_at(
        &self,
        root: &Path,
        image_root: &Path,
        name: &str,
        plane: OrthogonalPlane,
        level: usize,
        cut: plane_sampling::ImageBaseSlice,
        tile_u: u32,
        tile_v: u32,
        edge: u32,
        t: u32,
        color_domain: Option<&DomainId>,
    ) -> Result<newvolim_protocol::BinaryLabelTile, String> {
        let data = self.catalog.dataset(root)?;
        let label = data
            .labels
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown label layer")?;
        let level = level.min(label.paths.len().saturating_sub(1));
        let shape = label.levels[level];
        let (h_axis, v_axis, _) = plane.axes();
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
        let image_grid = plane_sampling::CalibratedGrid::read(image_root, 0)?;
        let label_grid = plane_sampling::CalibratedGrid::read(&label.root, level)?;
        let plan = plane_sampling::SamplingPlan::new(
            &image_grid,
            &label_grid,
            plane,
            cut,
            [halo_x0, halo_y0],
            [halo_x1 - halo_x0, halo_y1 - halo_y0],
        )?;
        let mut ids = if let (Some([u, v, w, h]), Some(source_cut)) = (plan.source_roi, plan.cut) {
            let (ids, _, _) =
                self.read_label_plane_region(label, level, plane, u, v, w, h, source_cut.0, t)?;
            let mut ids = plane_sampling::plane_row_major(ids, &label.axes, plane, w, h)?;
            // Authored edits use stored label coordinates. Apply them before
            // resampling to the image-aligned transport grid.
            if label.segment_map.is_none() && label.region_graph.is_none() {
                self.labels.dense_edits.apply_plane(
                    self.catalog.state_dataset_dir(root),
                    label,
                    plane,
                    level,
                    [u, v],
                    [w, h],
                    source_cut.0,
                    t,
                    &mut ids,
                )?;
            }
            ids
        } else {
            Vec::new()
        };
        let resolver = LabelIdentityResolver {
            segment_maps: self.identity_maps.clone(),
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
        let ids = plan.sample(&ids)?;
        Ok(newvolim_protocol::BinaryLabelTile {
            texture_width: halo_x1 - halo_x0,
            texture_height: halo_y1 - halo_y0,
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
    pub(in crate::features) fn label_plane_rgba_at(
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
        let data = self.catalog.dataset(root)?;
        let label = data
            .labels
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown label layer")?;
        let identity_resolver = LabelIdentityResolver {
            segment_maps: self.identity_maps.clone(),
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
            self.labels.dense_edits.apply_plane(
                self.catalog.state_dataset_dir(root),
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
            self.identity_maps.with_segment_map(root, label, |map| {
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
                        let review = self.reviews.load_sparse_review(
                            root,
                            &ReviewFeatures::label_review_name(label_name),
                        )?;
                        return Ok(LabelReviewFilter::Labels(review, toggled_only));
                    }
                    let table = ReviewFeatures::table(&data, name)?;
                    let review = self.reviews.review(root, table)?;
                    let gate = gate
                        .map(|gate| ReviewFeatures::gate_mask(table, gate))
                        .transpose()?;
                    let highlight_gate = highlight_gate
                        .map(|gate| ReviewFeatures::gate_mask(table, gate))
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
        let data = self.catalog.dataset(root)?;
        let label = data
            .labels
            .iter()
            .find(|item| item.name == name)
            .ok_or("unknown label layer")?;
        let (values, _, _) = self.read_label_region(label, 0, x, y, 1, 1, z, t)?;
        let fragment = if label.segment_map.is_none() && label.region_graph.is_none() {
            self.labels.dense_edits.value(
                self.catalog.state_dataset_dir(root),
                label,
                t,
                [x, y, z],
                values[0],
            )?
        } else {
            values[0]
        };
        let resolver = LabelIdentityResolver {
            segment_maps: self.identity_maps.clone(),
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
        let segment_map_revision = self
            .identity_maps
            .with_segment_map(root, label, |map| map.revision())?;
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
            stored_entity: stored_entity.map(entity_to_wire),
            display_entity: display_entity.map(entity_to_wire),
            related_entities: related_entities
                .into_iter()
                .map(|(role, entity)| (role, entity_to_wire(entity)))
                .collect(),
            name: atlas.and_then(|v| v.name.clone()),
            acronym: atlas.and_then(|v| v.acronym.clone()),
        })
    }

    pub(in crate::features) fn label_array(
        &self,
        label: &LabelLayer,
        level: usize,
    ) -> Result<Arc<CachedLabelArray>, String> {
        let path = label.paths[level].clone();
        let key = (label.root.clone(), path.clone());
        if let Some(array) = self
            .labels
            .arrays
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
            .labels
            .arrays
            .lock()
            .map_err(|_| "label array cache lock was poisoned")?;
        if let Some(existing) = arrays.get_cloned(&key) {
            return Ok(existing);
        }
        arrays.insert(key, opened.clone());
        Ok(opened)
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::features) fn read_label_plane_region(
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
    pub(in crate::features) fn read_label_region(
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
