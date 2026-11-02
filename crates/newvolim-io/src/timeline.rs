use crate::{
    read_array_info, read_array_region, read_dataset_metadata, CoordinateTransformation,
    MetadataError, Multiscale,
};
use std::{
    fmt,
    path::{Path, PathBuf},
};

/// The exact acquired times represented by an NGFF image, in the physical
/// time unit declared by its intrinsic coordinate system.
#[derive(Clone, Debug, PartialEq)]
pub struct ExactTimeline {
    pub values: Vec<f64>,
    pub unit: Option<String>,
}

/// Policy for mapping one scene time onto a layer with a non-coincident
/// acquisition timeline. There is intentionally no implicit index matching.
pub use newvolim_protocol::TimeSelectionPolicy;

pub fn select_timeline_index(
    timeline: &[f64],
    scene_time: f64,
    policy: TimeSelectionPolicy,
) -> Option<usize> {
    if timeline.is_empty() || !scene_time.is_finite() {
        return None;
    }
    let insertion = timeline.partition_point(|value| *value < scene_time);
    if insertion < timeline.len() && timeline[insertion] == scene_time {
        return Some(insertion);
    }
    match policy {
        TimeSelectionPolicy::ExactOrHide => None,
        TimeSelectionPolicy::HoldPrevious => insertion.checked_sub(1),
        TimeSelectionPolicy::Nearest => match insertion {
            0 => Some(0),
            n if n == timeline.len() => Some(n - 1),
            n => {
                let before = scene_time - timeline[n - 1];
                let after = timeline[n] - scene_time;
                Some(if before <= after { n - 1 } else { n })
            }
        },
    }
}

/// Find the coordinate-field group that defines the time output of a 0.6
/// dataset-level `byDimension` transform.
pub fn time_coordinate_path(multiscale: &Multiscale, level: usize) -> Option<&str> {
    let time_axis = multiscale.axes.iter().position(|axis| axis.name == "t")?;
    let dataset = multiscale.datasets.get(level)?;
    dataset
        .coordinate_transformations
        .iter()
        .find_map(|transform| time_coordinate_path_in(transform, time_axis))
        .or_else(|| {
            multiscale
                .coordinate_transformations
                .iter()
                .find_map(|transform| time_coordinate_path_in(transform, time_axis))
        })
}

fn time_coordinate_path_in(transform: &CoordinateTransformation, time_axis: usize) -> Option<&str> {
    match transform {
        CoordinateTransformation::ByDimension { transformations } => {
            transformations.iter().find_map(|part| {
                if part.output_axes == [time_axis] {
                    match part.transformation.as_ref() {
                        CoordinateTransformation::Coordinates { path } => Some(path.as_str()),
                        nested => time_coordinate_path_in(nested, 0),
                    }
                } else {
                    None
                }
            })
        }
        CoordinateTransformation::Sequence { transformations } => transformations
            .iter()
            .find_map(|nested| time_coordinate_path_in(nested, time_axis)),
        _ => None,
    }
}

/// Read an exact 0.6 coordinate-array timeline from a local image root.
/// Malformed authoritative metadata is an error; callers must not silently
/// replace it with a median-step approximation.
pub fn read_local_exact_timeline(
    image_root: impl AsRef<Path>,
    multiscale: &Multiscale,
    level: usize,
    expected_len: usize,
) -> Result<Option<ExactTimeline>, TimelineError> {
    let Some(path) = time_coordinate_path(multiscale, level) else {
        return Ok(None);
    };
    let path = Path::new(path);
    if path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(TimelineError::InvalidCoordinatePath(path.to_path_buf()));
    }
    let coordinate_root = image_root.as_ref().join(path);
    let metadata = read_dataset_metadata(&coordinate_root).map_err(TimelineError::Metadata)?;
    let coordinate_multiscale = metadata
        .multiscales
        .first()
        .ok_or(TimelineError::MissingCoordinateMultiscale)?;
    let dataset = coordinate_multiscale
        .datasets
        .first()
        .ok_or(TimelineError::MissingCoordinateDataset)?;
    let info = read_array_info(&coordinate_root, &dataset.path).map_err(TimelineError::Metadata)?;
    if info.shape != [expected_len as u64, 1] {
        return Err(TimelineError::InvalidShape {
            expected: vec![expected_len as u64, 1],
            actual: info.shape,
        });
    }
    if !matches!(info.dtype.as_str(), "float64" | "<f8" | "f8") {
        return Err(TimelineError::InvalidDtype(info.dtype));
    }
    let bytes = read_array_region(
        &coordinate_root,
        &dataset.path,
        &[0, 0],
        &[expected_len as u64, 1],
    )
    .map_err(TimelineError::Read)?;
    if bytes.len() != expected_len.saturating_mul(8) {
        return Err(TimelineError::InvalidByteLength(bytes.len()));
    }
    let values: Vec<f64> = bytes
        .chunks_exact(8)
        .map(|chunk| f64::from_le_bytes(chunk.try_into().expect("eight-byte chunk")))
        .collect();
    if values.iter().any(|value| !value.is_finite())
        || values.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(TimelineError::NonMonotonicOrNonFinite);
    }
    let unit = multiscale
        .axes
        .iter()
        .find(|axis| axis.name == "t")
        .and_then(|axis| axis.unit.clone());
    Ok(Some(ExactTimeline { values, unit }))
}

#[derive(Debug)]
pub enum TimelineError {
    InvalidByteLength(usize),
    InvalidCoordinatePath(PathBuf),
    InvalidDtype(String),
    InvalidShape {
        expected: Vec<u64>,
        actual: Vec<u64>,
    },
    Metadata(MetadataError),
    MissingCoordinateDataset,
    MissingCoordinateMultiscale,
    NonMonotonicOrNonFinite,
    Read(String),
}

impl fmt::Display for TimelineError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidByteLength(length) => {
                write!(formatter, "coordinate array decoded to {length} bytes")
            }
            Self::InvalidCoordinatePath(path) => write!(
                formatter,
                "coordinate path is not image-relative: {}",
                path.display()
            ),
            Self::InvalidDtype(dtype) => {
                write!(formatter, "coordinate array must be float64, not {dtype}")
            }
            Self::InvalidShape { expected, actual } => write!(
                formatter,
                "coordinate array shape {actual:?}, expected {expected:?}"
            ),
            Self::Metadata(error) => write!(formatter, "coordinate metadata: {error}"),
            Self::MissingCoordinateDataset => {
                write!(formatter, "coordinate multiscale has no dataset")
            }
            Self::MissingCoordinateMultiscale => {
                write!(formatter, "coordinate group has no multiscale")
            }
            Self::NonMonotonicOrNonFinite => write!(
                formatter,
                "timeline must contain finite, strictly increasing times"
            ),
            Self::Read(error) => write!(formatter, "reading coordinate array: {error}"),
        }
    }
}

impl std::error::Error for TimelineError {}
