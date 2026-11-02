use crate::implementation::common::{
    srgb_to_linear, RayAxis, TransferFunction, PAGE_BYTES, PAGE_COUNT,
};
use newvolim_io::{
    level_transform, read_source_array_info, read_source_dataset_metadata, DatasetReadSource,
    LocalSourcePolicy, RemoteSourcePolicy, S3SourcePolicy, SourceRegistry, MAX_REMOTE_ASSET_BYTES,
};
use std::path::PathBuf;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SourceArgument {
    Local(PathBuf),
    Https {
        root: String,
        allowed_hosts: Vec<String>,
    },
    S3 {
        bucket: String,
        prefix: String,
        profile: String,
        region: Option<String>,
    },
}

pub(crate) fn transfer_function(
    source: &dyn DatasetReadSource,
) -> Result<TransferFunction, String> {
    let metadata = read_source_dataset_metadata(source).map_err(|error| {
        format!("could not read OME-Zarr metadata for colour transfer: {error}")
    })?;
    let channel = metadata
        .omero
        .and_then(|omero| omero.channels.into_iter().next());
    let color_srgb = channel
        .as_ref()
        .and_then(|channel| channel.color.as_deref())
        .and_then(parse_srgb_hex_bytes)
        .unwrap_or([0xf2, 0x28, 0x1f]);
    let color_linear = color_srgb.map(|component| srgb_to_linear(f32::from(component) / 255.0));
    let window = channel
        .and_then(|channel| channel.window)
        .filter(|window| {
            window.start.is_finite() && window.end.is_finite() && window.end > window.start
        })
        .map(|window| [window.start as f32, window.end as f32])
        .filter(|window| window[0].is_finite() && window[1].is_finite())
        .unwrap_or([0.0, 65535.0]);
    Ok(TransferFunction {
        color_linear,
        color_srgb,
        window,
        opacity: 1.0,
        inverted: false,
    })
}

pub(super) fn parse_srgb_hex_bytes(value: &str) -> Option<[u8; 3]> {
    if value.len() != 6 || !value.as_bytes().iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    Some([
        u8::from_str_radix(&value[0..2], 16).ok()?,
        u8::from_str_radix(&value[2..4], 16).ok()?,
        u8::from_str_radix(&value[4..6], 16).ok()?,
    ])
}

/// Render a validated one-to-four-page portable draw packet through the native bounded WGPU pass.
///
/// This is intentionally a library entry point as well as the CLI's direct-volume route: desktop
/// and headless callers can submit the exact packet admitted by `newvolim-render`, including its
/// annotation stream, without serializing it through a command-line-only format.

pub(crate) fn physical_ray_step(
    source: &dyn DatasetReadSource,
    level_path: &str,
    axis: RayAxis,
) -> Result<f32, String> {
    let metadata = read_source_dataset_metadata(source).map_err(|error| {
        format!("could not read OME-Zarr metadata for physical ray distance: {error}")
    })?;
    let multiscale = metadata
        .multiscales
        .iter()
        .find(|multiscale| {
            multiscale
                .datasets
                .iter()
                .any(|dataset| dataset.path == level_path)
        })
        .ok_or_else(|| format!("level {level_path:?} is not declared by an OME-NGFF multiscale"))?;
    if multiscale.axes.len() != 3 {
        return Err(format!(
            "physical ray distance requires exactly three spatial axes, got {}",
            multiscale.axes.len()
        ));
    }
    let level = multiscale
        .datasets
        .iter()
        .position(|dataset| dataset.path == level_path)
        .expect("multiscale selection established this level exists");
    let coordinate_axis = match axis {
        RayAxis::X => "x",
        RayAxis::Y => "y",
        RayAxis::Z => "z",
    };
    let input_axis = multiscale
        .axes
        .iter()
        .position(|candidate| candidate.name.eq_ignore_ascii_case(coordinate_axis))
        .ok_or_else(|| format!("OME-NGFF multiscale has no {coordinate_axis:?} axis"))?;
    let transform = level_transform(multiscale, level)
        .map_err(|error| format!("invalid OME-NGFF level transform: {error}"))?;
    let squared_length: f64 = transform.matrix()[..3]
        .iter()
        .map(|row| row[input_axis] * row[input_axis])
        .sum();
    let step = squared_length.sqrt();
    if !step.is_finite() || step <= 0.0 || step > f64::from(f32::MAX) {
        return Err(format!(
            "invalid physical ray step {step} for {coordinate_axis} axis"
        ));
    }
    Ok(step as f32)
}

pub(crate) fn open_source(source: &SourceArgument) -> Result<Box<dyn DatasetReadSource>, String> {
    let local_roots = match source {
        SourceArgument::Local(root) => vec![root
            .parent()
            .ok_or_else(|| format!("dataset root {} has no parent directory", root.display()))?
            .to_path_buf()],
        _ => Vec::new(),
    };
    let allowed_hosts = match source {
        SourceArgument::Https { allowed_hosts, .. } => allowed_hosts.clone(),
        _ => Vec::new(),
    };
    let local = LocalSourcePolicy::new(local_roots)
        .map_err(|error| format!("invalid local source policy: {error}"))?;
    let remote = RemoteSourcePolicy::new(allowed_hosts)
        .map_err(|error| format!("invalid HTTPS source policy: {error}"))?;
    let mut registry = SourceRegistry::new(local, remote, MAX_REMOTE_ASSET_BYTES)
        .map_err(|error| format!("invalid source registry: {error}"))?;
    if let SourceArgument::S3 {
        bucket, profile, ..
    } = source
    {
        registry = registry.with_s3_policy(
            S3SourcePolicy::new(vec![bucket.clone()], vec![profile.clone()])
                .map_err(|error| format!("invalid S3 source policy: {error}"))?,
        );
    }
    let result = match source {
        SourceArgument::Local(root) => registry.open_local(root),
        SourceArgument::Https { root, .. } => registry.open_https(root),
        SourceArgument::S3 {
            bucket,
            prefix,
            profile,
            region,
        } => registry.open_s3(bucket, prefix, profile, region.as_deref()),
    };
    result
        .map(|source| Box::new(source) as Box<dyn DatasetReadSource>)
        .map_err(|error| format!("dataset source rejected: {error}"))
}

pub(super) fn source_description(source: &SourceArgument) -> String {
    match source {
        SourceArgument::Local(root) => root.display().to_string(),
        SourceArgument::Https { root, .. } => root.clone(),
        SourceArgument::S3 { bucket, prefix, .. } => format!("s3://{bucket}/{prefix}"),
    }
}

/// Resolve `--level auto` to the finest declared level whose uncompressed uint16 payload fits
/// the fixed portable page pool. Explicit paths retain their exact caller-selected meaning.
pub(crate) fn resolve_level(
    source: &dyn DatasetReadSource,
    requested: &str,
) -> Result<String, String> {
    if requested != "auto" {
        return Ok(requested.to_owned());
    }
    let metadata = read_source_dataset_metadata(source).map_err(|error| {
        format!("could not read OME-Zarr metadata for automatic level choice: {error}")
    })?;
    let multiscale = metadata
        .multiscales
        .first()
        .ok_or_else(|| "automatic level choice requires an OME-NGFF multiscale".to_owned())?;
    let pool_bytes = PAGE_BYTES * u64::from(PAGE_COUNT);
    for dataset in &multiscale.datasets {
        let array = read_source_array_info(source, &dataset.path).map_err(|error| {
            format!(
                "could not read OME-Zarr array metadata for automatic level {}: {error}",
                dataset.path
            )
        })?;
        let bytes = array
            .shape
            .iter()
            .try_fold(2_u64, |bytes, &extent| bytes.checked_mul(extent))
            .ok_or_else(|| format!("automatic level {} byte size overflows u64", dataset.path))?;
        if bytes <= pool_bytes {
            return Ok(dataset.path.clone());
        }
    }
    Err(format!(
        "no declared OME-NGFF level fits the {pool_bytes}-byte portable page pool"
    ))
}
