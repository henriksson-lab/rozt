use super::model::{ObjectTable, ReviewDisk};

pub(super) fn logical_review_flags(
    table: &ObjectTable,
    review: &ReviewDisk,
    row: usize,
) -> (bool, bool) {
    if let (Some(toggled), Some(deleted)) =
        (review.toggled_dense.get(row), review.deleted_dense.get(row))
    {
        return (*toggled, *deleted);
    }
    let overlay = table
        .ids
        .as_ref()
        .and_then(|ids| ids.get(row))
        .and_then(|id| review.states.get(id))
        .copied()
        .unwrap_or_default();
    (
        overlay.toggled.unwrap_or(table.source_toggled[row]),
        overlay.deleted.unwrap_or(table.source_deleted[row]),
    )
}

pub(super) fn rebuild_review_bitsets(table: &ObjectTable, review: &mut ReviewDisk) {
    review.toggled_dense.clone_from(&table.source_toggled);
    review.deleted_dense.clone_from(&table.source_deleted);
    let Some(ids) = &table.ids else { return };
    for (row, id) in ids.iter().enumerate() {
        if let Some(flags) = review.states.get(id) {
            if let Some(toggled) = flags.toggled {
                review.toggled_dense[row] = toggled;
            }
            if let Some(deleted) = flags.deleted {
                review.deleted_dense[row] = deleted;
            }
        }
    }
}

pub(super) fn normalize_review_overlay(table: &ObjectTable, review: &mut ReviewDisk) {
    let Some(ids) = &table.ids else { return };
    for (row, id) in ids.iter().copied().enumerate() {
        let Some(flags) = review.states.get_mut(&id) else {
            continue;
        };
        let toggled = *flags.toggled.get_or_insert(table.source_toggled[row]);
        let deleted = *flags.deleted.get_or_insert(table.source_deleted[row]);
        if toggled == table.source_toggled[row] && deleted == table.source_deleted[row] {
            review.states.remove(&id);
        }
    }
}

pub(super) fn point_in_polygon(point: [f64; 2], vertices: &[[f64; 2]]) -> bool {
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

/// SplitMix64 finalizer: a well-mixed 64-bit hash of an object identity.
pub(super) fn splitmix64(value: u64) -> u64 {
    let mut z = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

pub(super) fn decimation_key(table: &ObjectTable, row: usize) -> u64 {
    splitmix64(
        table
            .ids
            .as_ref()
            .and_then(|ids| ids.get(row).copied())
            .unwrap_or(row as u64),
    )
}

pub(super) fn decimation_threshold(total: usize, budget: usize) -> Option<u64> {
    if total <= budget {
        return None;
    }
    if budget == 0 {
        return Some(0);
    }
    let target = budget as f64 / total as f64;
    let steps = (-4.0 * target.log2()).ceil().max(1.0);
    let fraction = (-steps / 4.0).exp2();
    Some((fraction * u64::MAX as f64) as u64)
}

pub(super) fn object_measurement_color(value: f64) -> [u8; 3] {
    let value = value.clamp(0.0, 1.0);
    let stops = [[42., 24., 98.], [33., 145., 140.], [246., 211., 69.]];
    let (left, right, t) = if value < 0.5 {
        (stops[0], stops[1], value * 2.0)
    } else {
        (stops[1], stops[2], (value - 0.5) * 2.0)
    };
    std::array::from_fn(|axis| (left[axis] + (right[axis] - left[axis]) * t).round() as u8)
}
