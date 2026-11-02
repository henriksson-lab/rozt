//! Prompt geometry independent of HTTP transport and model execution.

use newvolim_protocol::{SamPreviewRequest, SamPromptSet};

pub(crate) fn prompt_bounds(request: &SamPreviewRequest) -> Option<[f64; 4]> {
    prompt_bounds_for(&request.prompts)
}

pub(crate) fn prompts_have_seed(prompts: &SamPromptSet) -> bool {
    prompts.points.iter().any(|point| point.positive)
        || !prompts.boxes.is_empty()
        || !prompts.mask_strokes.is_empty()
}

pub(crate) fn merge_bounds(left: Option<[f64; 4]>, right: Option<[f64; 4]>) -> Option<[f64; 4]> {
    match (left, right) {
        (Some(left), Some(right)) => Some([
            left[0].min(right[0]),
            left[1].min(right[1]),
            left[2].max(right[2]),
            left[3].max(right[3]),
        ]),
        (Some(bounds), None) | (None, Some(bounds)) => Some(bounds),
        (None, None) => None,
    }
}

pub(crate) fn prompt_bounds_for(prompts: &SamPromptSet) -> Option<[f64; 4]> {
    let mut bounds = None::<[f64; 4]>;
    let mut include = |candidate: [f64; 4]| {
        bounds = Some(match bounds {
            Some(current) => [
                current[0].min(candidate[0]),
                current[1].min(candidate[1]),
                current[2].max(candidate[2]),
                current[3].max(candidate[3]),
            ],
            None => candidate,
        });
    };
    for item in &prompts.boxes {
        include([
            item.min_xy[0],
            item.min_xy[1],
            item.max_xy[0],
            item.max_xy[1],
        ]);
    }
    for point in &prompts.points {
        include([
            point.xy[0] - 36.0,
            point.xy[1] - 36.0,
            point.xy[0] + 36.0,
            point.xy[1] + 36.0,
        ]);
    }
    for stroke in &prompts.mask_strokes {
        for point in &stroke.points {
            include([
                point[0] - stroke.radius_level_zero,
                point[1] - stroke.radius_level_zero,
                point[0] + stroke.radius_level_zero,
                point[1] + stroke.radius_level_zero,
            ]);
        }
    }
    bounds
}

pub(crate) fn ellipse_boundary(bounds: [f64; 4], scale: f64) -> Vec<[f64; 2]> {
    let centre = [(bounds[0] + bounds[2]) * 0.5, (bounds[1] + bounds[3]) * 0.5];
    let radius = [
        ((bounds[2] - bounds[0]).abs() * 0.5).max(1.0) * scale,
        ((bounds[3] - bounds[1]).abs() * 0.5).max(1.0) * scale,
    ];
    let mut boundary = (0..64)
        .map(|step| {
            let angle = std::f64::consts::TAU * step as f64 / 64.0;
            [
                centre[0] + radius[0] * angle.cos(),
                centre[1] + radius[1] * angle.sin(),
            ]
        })
        .collect::<Vec<_>>();
    boundary.push(boundary[0]);
    boundary
}
