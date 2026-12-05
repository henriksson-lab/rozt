//! Camera-independent, typed primitives for high-volume orthogonal-plane overlays.
//!
//! Acquisition and filtering build this scene only when semantic object/tracking state changes.
//! Presentation projects the retained voxel positions with the current pane camera, so pan/zoom
//! does not rebuild object lists or allocate one JavaScript drawing command per object.

use super::workspace_components::measurement_color;
use crate::app::features::measurements::gating_state::object_point_matches_gate;
use crate::app::features::measurements::object_ui_state::{
    object_supports_cut, selected_object_id, ObjectUiState,
};
use crate::measurement_gate::{GateEditorState, ObjectDisplayMode};
use crate::overlay_colors::hashed_color;
use crate::tracking_state::TrackOverlay;
use newvolim_protocol::OrthogonalPlane as Plane;
use std::collections::HashMap;

pub(in crate::app) const OVERLAY_SELECTED: u8 = 1 << 0;
pub(in crate::app) const OVERLAY_GATED: u8 = 1 << 1;
pub(in crate::app) const OVERLAY_TRACK_HIGHLIGHT: u8 = 1 << 2;
pub(in crate::app) const OVERLAY_DASHED: u8 = 1 << 3;

/// Producer of one pane overlay scene. Each channel is uploaded and replaced independently and
/// drawn in this order, so a small, fast-changing tool layer never re-uploads a large one.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(in crate::app) enum OverlayChannel {
    /// Measured objects and tracks.
    Objects,
    /// Links of attached fittings (anchored to layers).
    Links,
    /// Deformation knot handles and displacement arrows.
    DeformKnots,
}

/// Point state flags for interactive handles (rings drawn by the point shader).
pub(in crate::app) const HANDLE_HOVERED: u8 = OVERLAY_SELECTED;
pub(in crate::app) const HANDLE_SELECTED: u8 = OVERLAY_GATED;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::app) enum OverlayPointShape {
    Circle,
    Diamond,
    Square,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) struct OverlayPointPrimitive {
    /// Horizontal/vertical voxel coordinates in this scene's plane.
    pub position: [f32; 2],
    pub radius_pixels: f32,
    pub rgba: [u8; 4],
    pub shape: OverlayPointShape,
    /// `Some` for measured objects; `None` for lineage events.
    pub layer: Option<u32>,
    pub flags: u8,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) struct OverlaySegmentPrimitive {
    pub from: [f32; 2],
    pub to: [f32; 2],
    pub width_pixels: f32,
    pub rgba: [u8; 4],
    pub flags: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct PlaneOverlayScene {
    pub plane: Plane,
    pub cut: u32,
    /// Stable layer names are stored once, not once per point.
    pub layer_names: Vec<String>,
    pub points: Vec<OverlayPointPrimitive>,
    pub segments: Vec<OverlaySegmentPrimitive>,
}

impl PlaneOverlayScene {
    pub(in crate::app) fn is_empty(&self) -> bool {
        self.points.is_empty() && self.segments.is_empty()
    }

    /// A retained scene is authoritative only for the plane/cut for which it was built. Camera
    /// changes deliberately are not part of this identity.
    pub(in crate::app) fn matches(&self, plane: Plane, cut: u32) -> bool {
        self.plane == plane && self.cut == cut
    }

    /// Counts are derived from the same retained primitives the GPU receives. This keeps the
    /// sidebar from maintaining a second camera-driven Canvas2D traversal whose result could
    /// disagree with the rendered scene.
    pub(in crate::app) fn layer_counts(&self) -> HashMap<String, usize> {
        let mut counts = self
            .layer_names
            .iter()
            .cloned()
            .map(|name| (name, 0))
            .collect::<HashMap<_, _>>();
        for point in &self.points {
            if let Some(name) = point
                .layer
                .and_then(|index| self.layer_names.get(index as usize))
            {
                *counts.entry(name.clone()).or_default() += 1;
            }
        }
        counts
    }
}

fn rgba(color: [u8; 3], alpha: f64) -> [u8; 4] {
    [
        color[0],
        color[1],
        color[2],
        (alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

/// Build camera-independent primitives. Screen clipping and draw counts remain presentation
/// concerns because the same scene may be shown by several panes with different cameras.
pub(in crate::app) fn build_plane_overlay_scene(
    layers: &[ObjectUiState],
    plane: Plane,
    cut: u32,
    gate: Option<&GateEditorState>,
    tracks: &TrackOverlay<'_>,
) -> PlaneOverlayScene {
    let (h_axis, v_axis, cut_axis) = plane.axes();
    let mut scene = PlaneOverlayScene {
        plane,
        cut,
        layer_names: Vec::new(),
        points: Vec::new(),
        segments: Vec::new(),
    };

    let trail_fade = |times: &[f64]| {
        let distance = times
            .iter()
            .map(|time| (time - f64::from(tracks.now)).abs())
            .fold(0.0, f64::max);
        (1.0 - distance / f64::from(tracks.window + 1)).clamp(0.15, 1.0)
    };
    for segment in &tracks.trails.segments {
        let color = hashed_color(segment.track);
        for pair in segment.points.windows(2) {
            let from = [pair[0][3], pair[0][2], pair[0][1]];
            let to = [pair[1][3], pair[1][2], pair[1][1]];
            scene.segments.push(OverlaySegmentPrimitive {
                from: [from[h_axis] as f32, from[v_axis] as f32],
                to: [to[h_axis] as f32, to[v_axis] as f32],
                width_pixels: 1.6,
                rgba: rgba(color, trail_fade(&[pair[0][0], pair[1][0]])),
                flags: if segment.kind == Some(3) {
                    OVERLAY_DASHED
                } else {
                    0
                },
            });
        }
    }
    for event in &tracks.trails.events {
        let coordinates = [event.at[3], event.at[2], event.at[1]];
        scene.points.push(OverlayPointPrimitive {
            position: [coordinates[h_axis] as f32, coordinates[v_axis] as f32],
            radius_pixels: 5.0,
            rgba: rgba(
                if event.kind == 2 {
                    [255, 80, 220]
                } else {
                    [255, 200, 40]
                },
                trail_fade(&[event.at[0]]),
            ),
            shape: if event.kind == 2 {
                OverlayPointShape::Square
            } else {
                OverlayPointShape::Diamond
            },
            layer: None,
            flags: 0,
        });
    }

    for layer in layers.iter().filter(|layer| layer.visible) {
        let layer_index = scene.layer_names.len() as u32;
        scene.layer_names.push(layer.summary.name.clone());
        let selected_row = layer
            .selected
            .as_ref()
            .and_then(|record| record.values.get("row"))
            .and_then(serde_json::Value::as_u64);
        let selected_id = selected_object_id(layer);
        let fades = layer.slab > 0.0 && object_supports_cut(layer.summary.has_z, plane);
        for point in layer.plane_points.get(plane) {
            let gated = gate.is_some_and(|gate| object_point_matches_gate(layer, point, gate));
            if layer.display_mode == ObjectDisplayMode::Toggled && !point.toggled {
                continue;
            }
            if layer.display_mode == ObjectDisplayMode::Gated && !gated {
                continue;
            }
            if !layer.filters.iter().enumerate().all(|(column, filter)| {
                filter.is_none_or(|[lo, hi]| {
                    point
                        .values
                        .get(column)
                        .copied()
                        .flatten()
                        .is_some_and(|value| value >= lo && value <= hi)
                })
            }) {
                continue;
            }
            let coordinates = [point.x, point.y, point.z];
            let fade = if fades {
                (1.0 - (coordinates[cut_axis] - f64::from(cut)).abs() / layer.slab).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let alpha = (layer.opacity * fade).clamp(0.0, 1.0);
            if alpha <= 0.0 {
                continue;
            }
            let categorical = layer
                .categorical
                .then_some(layer.color_by)
                .flatten()
                .and_then(|column| point.values.get(column).copied().flatten())
                .filter(|value| value.is_finite() && *value >= 0.0)
                .map(|value| hashed_color(value as u64));
            let color = categorical
                .or_else(|| {
                    layer
                        .color_by
                        .and_then(|column| {
                            layer
                                .summary
                                .columns
                                .get(column)
                                .and_then(|metadata| metadata.range)
                                .zip(point.values.get(column).copied().flatten())
                        })
                        .map(|([lo, hi], value)| {
                            measurement_color(if hi > lo {
                                (value - lo) / (hi - lo)
                            } else {
                                0.5
                            })
                        })
                })
                .unwrap_or(layer.color);
            let mut flags = 0;
            if selected_row == Some(point.row) || selected_id.is_some_and(|id| point.id == Some(id))
            {
                flags |= OVERLAY_SELECTED;
            }
            if gated {
                flags |= OVERLAY_GATED;
            }
            if tracks.highlight.is_some_and(|(name, ids)| {
                name == layer.summary.name && point.id.is_some_and(|id| ids.contains(&id))
            }) {
                flags |= OVERLAY_TRACK_HIGHLIGHT;
            }
            scene.points.push(OverlayPointPrimitive {
                position: [coordinates[h_axis] as f32, coordinates[v_axis] as f32],
                radius_pixels: (layer.size * 0.5) as f32,
                rgba: rgba(color, alpha),
                shape: layer.shape_by.and_then(|column| point.values.get(column).copied().flatten())
                    .map_or(OverlayPointShape::Circle, |value| {
                        [OverlayPointShape::Circle, OverlayPointShape::Diamond, OverlayPointShape::Square]
                            [(value as u64 % 3) as usize]
                    }),
                layer: Some(layer_index),
                flags,
            });
        }
    }
    scene
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_flags_are_disjoint_and_gpu_packable() {
        assert_eq!(
            OVERLAY_SELECTED | OVERLAY_GATED | OVERLAY_TRACK_HIGHLIGHT | OVERLAY_DASHED,
            15
        );
        for flag in [
            OVERLAY_SELECTED,
            OVERLAY_GATED,
            OVERLAY_TRACK_HIGHLIGHT,
            OVERLAY_DASHED,
        ] {
            assert_eq!(flag.count_ones(), 1);
        }
    }

    #[test]
    fn retained_scene_counts_the_primitives_it_will_draw() {
        let scene = PlaneOverlayScene {
            plane: Plane::Xy,
            cut: 0,
            layer_names: vec!["cells".into(), "nuclei".into()],
            points: vec![
                OverlayPointPrimitive {
                    position: [1.0, 2.0],
                    radius_pixels: 2.0,
                    rgba: [255; 4],
                    shape: OverlayPointShape::Circle,
                    layer: Some(0),
                    flags: 0,
                },
                OverlayPointPrimitive {
                    position: [3.0, 4.0],
                    radius_pixels: 2.0,
                    rgba: [255; 4],
                    shape: OverlayPointShape::Circle,
                    layer: Some(0),
                    flags: 0,
                },
                OverlayPointPrimitive {
                    position: [5.0, 6.0],
                    radius_pixels: 2.0,
                    rgba: [255; 4],
                    shape: OverlayPointShape::Diamond,
                    layer: None,
                    flags: 0,
                },
            ],
            segments: Vec::new(),
        };
        assert_eq!(scene.layer_counts().get("cells"), Some(&2));
        assert_eq!(scene.layer_counts().get("nuclei"), Some(&0));
    }
}
