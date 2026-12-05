//! Headless measurement-gate predicates and column policy.

use crate::app::features::measurements::object_ui_state::ObjectUiState;
use crate::measurement_gate::GateEditorState;
use crate::property_ui::PropertyColumnDescriptor;
use crate::tracking_state::is_identity_column;
use newvolim_protocol::{GateClause, ObjectPoint, TrackingSummary};

pub(in crate::app) fn object_point_matches_gate(
    layer: &ObjectUiState,
    point: &ObjectPoint,
    editor: &GateEditorState,
) -> bool {
    if layer.summary.name != editor.object_name {
        return false;
    }
    let value = |name: &str| {
        layer
            .summary
            .columns
            .iter()
            .position(|column| column.name == name)
            .and_then(|index| point.values.get(index).copied().flatten())
    };
    editor.gate.all.iter().all(|clause| match clause {
        GateClause::Range { range } => value(&range.column).is_some_and(|number| {
            number.is_finite()
                && number >= range.min.min(range.max)
                && number <= range.min.max(range.max)
        }),
        GateClause::Polygon { polygon } => value(&polygon.x)
            .zip(value(&polygon.y))
            .is_some_and(|point| point_in_polygon([point.0, point.1], &polygon.vertices)),
        GateClause::Categories { categories } => value(&categories.column)
            .filter(|&number| number >= 0.0 && number < u64::MAX as f64 && number.fract() == 0.0)
            .is_none_or(|number| !categories.excluded.contains(&(number as u64))),
        GateClause::Frame { .. } | GateClause::Track { .. } => true,
    })
}

pub(in crate::app) fn point_in_polygon(point: [f64; 2], vertices: &[[f64; 2]]) -> bool {
    if vertices.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut previous = vertices.len() - 1;
    for current in 0..vertices.len() {
        let a = vertices[current];
        let b = vertices[previous];
        if (a[1] > point[1]) != (b[1] > point[1])
            && point[0] < (b[0] - a[0]) * (point[1] - a[1]) / (b[1] - a[1]) + a[0]
        {
            inside = !inside;
        }
        previous = current;
    }
    inside
}

pub(in crate::app) fn gateable_columns(
    layer: &ObjectUiState,
    tracking: &[TrackingSummary],
) -> Vec<String> {
    layer
        .summary
        .columns
        .iter()
        .filter(|column| {
            PropertyColumnDescriptor::from_object_column(
                column,
                is_identity_column(&column.name, &layer.summary, tracking),
            )
            .gateable
        })
        .map(|column| column.name.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::point_in_polygon;

    #[test]
    fn polygon_membership_is_presentation_independent() {
        let square = [[0., 0.], [2., 0.], [2., 2.], [0., 2.]];
        assert!(point_in_polygon([1., 1.], &square));
        assert!(!point_in_polygon([3., 1.], &square));
        assert!(!point_in_polygon([1., 1.], &square[..2]));
    }
}
