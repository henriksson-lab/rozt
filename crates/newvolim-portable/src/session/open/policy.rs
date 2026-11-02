use std::{fs, path::Path};

use newvolim_io::{
    level_transform, read_array_region, read_local_exact_timeline, DatasetMetadata, Multiscale,
};
use newvolim_render::PortableScalarType;
use newvolim_scene::{ChannelState, ChannelWindow, Layer, LayerId, LayerTransform};

use super::{LocalOmeZarrSource, VIRTUAL_SPATIAL_AXIS};
use crate::session::{
    chunks::{portable_scalar_type, portable_words},
    model::SessionError,
};

pub(in crate::session) fn scene_unit_conversion(
    reference: &DatasetMetadata,
    source: &DatasetMetadata,
) -> Result<[f64; 3], SessionError> {
    fn unit<'a>(metadata: &'a DatasetMetadata, name: &str) -> Option<&'a str> {
        metadata
            .multiscales
            .first()?
            .axes
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(name))?
            .unit
            .as_deref()
    }
    fn metres(unit: &str) -> Option<f64> {
        match unit.to_ascii_lowercase().as_str() {
            "m" | "meter" | "metre" => Some(1.),
            "mm" | "millimeter" | "millimetre" => Some(1e-3),
            "um" | "µm" | "micrometer" | "micrometre" => Some(1e-6),
            "nm" | "nanometer" | "nanometre" => Some(1e-9),
            _ => None,
        }
    }
    let mut factors = [1.; 3];
    for (d, axis) in ["x", "y", "z"].iter().enumerate() {
        match (unit(reference, axis), unit(source, axis)) {
            (None, None) => {}
            (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => {}
            (Some(a), Some(b)) => {
                factors[d] = metres(b)
                    .zip(metres(a))
                    .map(|(b, a)| b / a)
                    .ok_or_else(|| {
                        SessionError::LayerSource(format!("incompatible {axis} units: {a}/{b}"))
                    })?;
            }
            _ => {
                return Err(SessionError::LayerSource(format!(
                    "reference and source must both declare {axis} units"
                )))
            }
        }
    }
    Ok(factors)
}

pub(in crate::session) fn layer_timeline(
    root: &Path,
    metadata: &DatasetMetadata,
    source: &LocalOmeZarrSource,
) -> Result<(Vec<f64>, Option<String>), SessionError> {
    let Some(time_axis) = source.time_axis.map(|axis| axis as usize) else {
        return Ok((vec![0.0], None));
    };
    let multiscale = metadata
        .multiscales
        .first()
        .ok_or_else(|| SessionError::LayerSource("dataset has no multiscale metadata".into()))?;
    let count = usize::try_from(source.shape[time_axis])
        .map_err(|_| SessionError::LayerSource("time extent does not fit this platform".into()))?;
    if let Some(exact) =
        read_local_exact_timeline(root, multiscale, source.level as usize, count)
            .map_err(|error| SessionError::LayerSource(format!("exact NGFF timeline: {error}")))?
    {
        return Ok((exact.values, exact.unit));
    }
    let transform = level_transform(multiscale, source.level as usize)
        .map_err(|error| SessionError::LayerSource(error.to_string()))?;
    let values = (0..count)
        .map(|index| {
            let mut point = vec![0.0; multiscale.axes.len()];
            point[time_axis] = index as f64;
            transform
                .apply(&point)
                .map(|physical| physical[time_axis])
                .map_err(|error| SessionError::LayerSource(error.to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if values.iter().any(|value| !value.is_finite())
        || values.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(SessionError::LayerSource(
            "time transform must produce finite, strictly increasing acquisition times".into(),
        ));
    }
    let unit = multiscale.axes[time_axis].unit.clone();
    Ok((values, unit))
}

fn time_unit_seconds(unit: Option<&str>) -> Option<f64> {
    match unit.map(str::to_ascii_lowercase).as_deref() {
        None => Some(1.0),
        Some("second" | "seconds" | "s") => Some(1.0),
        Some("millisecond" | "milliseconds" | "ms") => Some(1e-3),
        Some("minute" | "minutes" | "min") => Some(60.0),
        Some("hour" | "hours" | "h") => Some(3600.0),
        _ => None,
    }
}

pub(in crate::session) fn scene_time_in_layer_units(
    scene_time: f64,
    scene_unit: Option<&str>,
    layer_unit: Option<&str>,
) -> Result<f64, SessionError> {
    let scene = time_unit_seconds(scene_unit).ok_or_else(|| {
        SessionError::LayerSource(format!("unsupported scene time unit {scene_unit:?}"))
    })?;
    let layer = time_unit_seconds(layer_unit).ok_or_else(|| {
        SessionError::LayerSource(format!("unsupported layer time unit {layer_unit:?}"))
    })?;
    Ok(scene_time * scene / layer)
}

/// Stable-enough local publication identity for callers that have not yet bound catalogue
/// identity. It changes when either NGFF root metadata document changes and never aliases two
/// canonical roots; catalogue-backed hosts replace it with their immutable revision.
pub(in crate::session) fn local_source_identity(root: &Path) -> (String, String) {
    let dataset_id = root.display().to_string();
    let mut parts = Vec::new();
    for name in ["zarr.json", ".zattrs", ".zgroup"] {
        let path = root.join(name);
        if let Ok(metadata) = fs::metadata(path) {
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
            parts.push(format!(
                "{name}:{}:{}",
                metadata.len(),
                modified.map_or(0, |value| value.as_nanos())
            ));
        }
    }
    (dataset_id, parts.join("|"))
}

/// The axis-aligned physical transform of one pyramid level.
///
/// NGFF declares coordinate transformations **per dataset**, composed with the multiscale's shared
/// ones, which `level_transform` already does. This previously hard-coded level zero, so admitting
/// a coarser level would have rendered it with the finest level's physical extent.
/// Build an image layer from a dataset's NGFF metadata at one level: the level's source, an
/// axis-aligned transform, and one channel state per source channel with `omero`'s active
/// channels enabled and their colours and windows applied.
pub(in crate::session) fn image_layer_for_dataset(
    layer_id: LayerId,
    name: impl Into<String>,
    root: &Path,
    metadata: &DatasetMetadata,
    level: u32,
) -> Result<(Layer, LocalOmeZarrSource), SessionError> {
    let source = LocalOmeZarrSource::for_level(root, metadata, level)?;
    let multiscale = metadata
        .multiscales
        .first()
        .ok_or_else(|| SessionError::LayerSource("dataset has no multiscale metadata".into()))?;
    let transform = portable_axis_aligned_transform(multiscale, level as usize)?;
    let channel_count = source
        .channel_axis
        .map(|axis| source.shape[axis as usize])
        .unwrap_or(1);
    if channel_count == 0 {
        return Err(SessionError::LayerSource(
            "source has zero display channels".into(),
        ));
    }
    let mut active_channels = metadata
        .omero
        .as_ref()
        .map(|omero| {
            omero
                .channels
                .iter()
                .enumerate()
                .filter_map(|(index, channel)| channel.active.then_some(index))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if active_channels.is_empty() {
        active_channels.push(0);
    }
    let channel_count = usize::try_from(channel_count).map_err(|_| {
        SessionError::LayerSource("source channel count does not fit this platform".into())
    })?;
    if active_channels.iter().any(|&index| index >= channel_count) {
        return Err(SessionError::LayerSource(format!(
            "an OME display channel exceeds source channel count {channel_count}"
        )));
    }
    if active_channels.len() > 4 {
        return Err(SessionError::LayerSource(format!(
            "OME selects {} display channels but the portable pool has four page bindings",
            active_channels.len()
        )));
    }
    // This vector's position is the source C address. Preserve a disabled prefix rather
    // than collapsing the selected OME channel to slot zero.
    let dtype_max = match source.dtype.as_str() {
        "uint8" | "|u1" => 255.0,
        "uint16" | "<u2" => 65_535.0,
        "uint32" | "<u4" => u32::MAX as f64,
        _ => 1.0,
    };
    let mut used_colors = Vec::new();
    let channels = (0..channel_count)
        .map(|index| {
            let display = metadata
                .omero
                .as_ref()
                .and_then(|omero| omero.channels.get(index));
            let enabled = active_channels.contains(&index);
            let label = display
                .and_then(|channel| channel.label.as_deref())
                .unwrap_or("");
            let wanted = if channel_count == 1 {
                [255, 255, 255]
            } else {
                display
                    .and_then(|channel| channel.color.as_deref())
                    .and_then(parse_srgb_hex)
                    .or_else(|| color_from_channel_name(label))
                    .unwrap_or_else(|| default_channel_color(index))
            };
            let color_srgb = if used_colors.contains(&wanted) {
                (0..32)
                    .map(default_channel_color)
                    .find(|color| !used_colors.contains(color))
                    .unwrap_or(wanted)
            } else {
                wanted
            };
            used_colors.push(color_srgb);
            // A declared window spanning the whole integer dtype is what converters write when
            // they know nothing about the data; for camera data in a uint16 container it shows
            // an all-black image. Treat it like a missing window and sample instead.
            let window = display
                .and_then(|channel| channel.window)
                .map(|window| [window.start, window.end])
                .filter(|window| !(dtype_max > 1.0 && *window == [0.0, dtype_max]))
                .or_else(|| sampled_window(root, metadata, index))
                .unwrap_or([0.0, dtype_max]);
            let selected_window = ChannelWindow::new(window[0], window[1]).map_err(|error| {
                SessionError::LayerSource(format!("invalid OME display window: {error}"))
            })?;
            ChannelState::new(enabled, color_srgb, selected_window, 1.0)
                .map_err(|error| SessionError::LayerSource(error.to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let name = multiscale
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| name.into());
    Ok((Layer::image(layer_id, name, transform, channels), source))
}

/// Choose a useful initial window when OMERO display metadata is absent or uninformative. Read
/// one bounded coarse level and use its 1st/99th percentiles, so float microscopy and tomography
/// data, and integer camera data far below its dtype maximum, do not start all black or white.
fn sampled_window(root: &Path, metadata: &DatasetMetadata, channel: usize) -> Option<[f64; 2]> {
    let levels = metadata.multiscales.first()?.datasets.len();
    let source = (0..levels)
        .rev()
        .filter_map(|level| LocalOmeZarrSource::for_level(root, metadata, level as u32).ok())
        .find(|source| {
            let samples = source
                .spatial_axes_xyz
                .iter()
                .filter(|axis| **axis != VIRTUAL_SPATIAL_AXIS)
                .try_fold(1_u64, |count, axis| {
                    count.checked_mul(source.shape[*axis as usize])
                });
            samples.is_some_and(|samples| (4_096..=1_048_576).contains(&samples))
        })?;
    let mut start = vec![0_u64; source.shape.len()];
    let mut shape = source.shape.clone();
    if let Some(axis) = source.channel_axis {
        start[axis as usize] = channel as u64;
        shape[axis as usize] = 1;
    }
    if let Some(axis) = source.time_axis {
        shape[axis as usize] = 1;
    }
    // Averaged pyramid levels may be floating point even when the native image
    // is integer. portable_words encodes according to the selected level, so
    // decode its words using that same scalar representation.
    let float = portable_scalar_type(&source.dtype).ok()? == PortableScalarType::Float32;
    let bytes = read_array_region(root, &source.array_path, &start, &shape).ok()?;
    let mut samples = portable_words(&bytes, &source.dtype)
        .ok()?
        .into_iter()
        .map(|word| {
            if float {
                f32::from_bits(word)
            } else {
                word as f32
            }
        })
        .filter(|value| value.is_finite())
        .collect::<Vec<_>>();
    if samples.is_empty() {
        return None;
    }
    samples.sort_unstable_by(f32::total_cmp);
    let percentile =
        |numerator: usize| samples[(samples.len().saturating_sub(1) * numerator) / 100] as f64;
    let mut window = [percentile(1), percentile(99)];
    if window[0] >= window[1] {
        window = [samples[0] as f64, *samples.last()? as f64];
    }
    if window[0] >= window[1] {
        let margin = window[0].abs().max(1.0) * 0.01;
        window = [window[0] - margin, window[1] + margin];
    }
    Some(window)
}

pub(in crate::session) fn portable_axis_aligned_transform(
    multiscale: &Multiscale,
    level: usize,
) -> Result<LayerTransform, SessionError> {
    let transform = level_transform(multiscale, level)
        .map_err(|error| SessionError::LayerSource(error.to_string()))?;
    let axis = |name: &str| {
        multiscale
            .axes
            .iter()
            .position(|candidate| candidate.name.eq_ignore_ascii_case(name))
    };
    let xyz = [
        Some(
            axis("x")
                .ok_or_else(|| SessionError::LayerSource("multiscale lacks an x axis".into()))?,
        ),
        Some(
            axis("y")
                .ok_or_else(|| SessionError::LayerSource("multiscale lacks a y axis".into()))?,
        ),
        axis("z"),
    ];
    let matrix = transform.matrix();
    let mut scale = [0.0_f64; 3];
    let mut translation = [0.0_f64; 3];
    for (target, row) in xyz.iter().copied().enumerate() {
        let Some(row) = row else { continue };
        for (column, value) in matrix[row].iter().take(multiscale.axes.len()).enumerate() {
            if Some(column) != xyz[target] && value.abs() > 1e-10 {
                return Err(SessionError::LayerSource(
                    "native portable default layer requires an axis-aligned NGFF transform".into(),
                ));
            }
        }
        scale[target] = matrix[row][row];
        translation[target] = matrix[row][multiscale.axes.len()];
    }
    if xyz[2].is_none() {
        // Give a 2D image one physically meaningful voxel of thickness. Using the smaller
        // in-plane spacing avoids an exaggerated slab for non-square pixels.
        scale[2] = scale[0].abs().min(scale[1].abs());
        translation[2] = 0.0;
    }
    LayerTransform::new(scale, translation)
        .map_err(|error| SessionError::LayerSource(error.to_string()))
}

fn parse_srgb_hex(value: &str) -> Option<[u8; 3]> {
    let value = value.strip_prefix('#').unwrap_or(value);
    if value.len() != 6 || !value.as_bytes().iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    Some([
        u8::from_str_radix(&value[0..2], 16).ok()?,
        u8::from_str_radix(&value[2..4], 16).ok()?,
        u8::from_str_radix(&value[4..6], 16).ok()?,
    ])
}

pub(in crate::session) fn default_channel_color(index: usize) -> [u8; 3] {
    const COLORS: [[u8; 3]; 6] = [
        [0, 255, 0],
        [255, 0, 255],
        [0, 255, 255],
        [255, 255, 0],
        [255, 0, 0],
        [0, 0, 255],
    ];
    COLORS[index % COLORS.len()]
}

pub(in crate::session) fn color_from_channel_name(label: &str) -> Option<[u8; 3]> {
    let name = label.to_ascii_lowercase();
    const RULES: &[(&[&str], [u8; 3])] = &[
        (
            &[
                "dapi", "hoechst", "draq5", "draq 5", "to-pro-3", "topro3", "nucblue", "nuclear",
                "nuclei",
            ],
            [25, 63, 255],
        ),
        (
            &[
                "fitc",
                "gfp",
                "egfp",
                "yfp",
                "alexa 488",
                "alexa488",
                "af488",
                "fluor 488",
                "cy2",
            ],
            [0, 255, 0],
        ),
        (
            &[
                "cy3",
                "tritc",
                "alexa 555",
                "alexa555",
                "af555",
                "alexa 568",
                "alexa568",
                "af568",
                "fluor 555",
                "fluor 568",
            ],
            [255, 114, 0],
        ),
        (
            &[
                "rfp",
                "dsred",
                "mcherry",
                "tdtomato",
                "texas red",
                "alexa 594",
                "alexa594",
                "af594",
                "fluor 594",
            ],
            [255, 0, 0],
        ),
        (
            &[
                "cy5",
                "alexa 647",
                "alexa647",
                "af647",
                "fluor 647",
                "cy5.5",
                "alexa 660",
                "alexa660",
                "af660",
            ],
            [255, 0, 255],
        ),
        (&["hematoxylin", "haematoxylin"], [63, 89, 255]),
        (&["eosin"], [255, 89, 140]),
    ];
    RULES
        .iter()
        .find(|(needles, _)| needles.iter().any(|needle| name.contains(needle)))
        .map(|(_, color)| *color)
}
