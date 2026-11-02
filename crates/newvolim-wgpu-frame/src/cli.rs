use crate::cli_encoding::{encode_pfm, encode_pgm, encode_ppm};
use crate::cli_source::{
    open_source, physical_ray_step, resolve_level, source_description, transfer_function,
    SourceArgument,
};
use newvolim_io::read_v3_raw_u16_volume;
use newvolim_render::{
    PortableAnnotationPrimitive, PortableAnnotationPrimitiveKind, ProjectedAnnotationVertex,
};
use newvolim_wgpu_frame::{
    render_u16_orthogonal, OrthogonalVolumeInput, RayAxis, MAX_ORTHOGONAL_VOLUME_BYTES,
};
use std::{env, fs, path::PathBuf, time::Instant};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Arguments {
    pub(super) source: SourceArgument,
    pub(super) output: PathBuf,
    pub(super) color_output: Option<PathBuf>,
    pub(super) depth_output: Option<PathBuf>,
    pub(super) timing_output: Option<PathBuf>,
    pub(super) warm_iterations: u32,
    pub(super) level: String,
    pub(super) axis: RayAxis,
    pub(super) annotation_fixture: bool,
}

pub fn run() -> Result<(), String> {
    let arguments = parse_arguments(env::args().skip(1))?;
    let load_started = Instant::now();
    let source = open_source(&arguments.source)?;
    let level = resolve_level(source.as_ref(), &arguments.level)?;
    let volume = read_v3_raw_u16_volume(source.as_ref(), &level, MAX_ORTHOGONAL_VOLUME_BYTES)
        .map_err(|error| format!("failed to load raw v3 volume: {error}"))?;
    let load_ms = load_started.elapsed().as_secs_f64() * 1_000.0;
    let [depth, height, width] = volume.dimensions_zyx;
    let dimensions_xyz = [width, height, depth];
    let [frame_width, frame_height] = arguments.axis.output_dimensions(dimensions_xyz);
    let ray_step = physical_ray_step(source.as_ref(), &level, arguments.axis)?;
    let transfer = transfer_function(source.as_ref())?;
    let annotation_words = if arguments.annotation_fixture {
        fixture_annotation_words(frame_width, frame_height)
    } else {
        Vec::new()
    };
    let frame = render_u16_orthogonal(OrthogonalVolumeInput {
        voxels: &volume.voxels,
        dimensions_xyz,
        transfer,
        axis: arguments.axis,
        ray_step,
        annotation_words: &annotation_words,
        warm_iterations: arguments.warm_iterations,
    })?;
    let pgm = encode_pgm(frame_width, frame_height, &frame.pixels)?;
    fs::write(&arguments.output, pgm)
        .map_err(|error| format!("failed to write {}: {error}", arguments.output.display()))?;
    if let Some(color_output) = &arguments.color_output {
        fs::write(
            color_output,
            encode_ppm(frame_width, frame_height, &frame.rgba)?,
        )
        .map_err(|error| format!("failed to write {}: {error}", color_output.display()))?;
    }
    if let Some(depth_output) = &arguments.depth_output {
        fs::write(
            depth_output,
            encode_pfm(frame_width, frame_height, &frame.ray_distances)?,
        )
        .map_err(|error| format!("failed to write {}: {error}", depth_output.display()))?;
    }
    if let Some(timing_output) = &arguments.timing_output {
        fs::write(
            timing_output,
            timing_json(&frame.timing, load_ms, frame_width, frame_height),
        )
        .map_err(|error| format!("failed to write {}: {error}", timing_output.display()))?;
    }
    if arguments.warm_iterations != 0 {
        println!(
            "native wgpu warm dispatch: {:.3} ms mean across {} completed dispatches (no readback)",
            frame.timing.warm_dispatch_ms / f64::from(arguments.warm_iterations),
            arguments.warm_iterations,
        );
    }
    if let Some(color_output) = &arguments.color_output {
        println!(
            "native wgpu colour target: {} ({}×{} sRGB PPM from OME channel 0)",
            color_output.display(),
            frame_width,
            frame_height,
        );
    }
    let nonzero = frame.pixels.iter().filter(|&&pixel| pixel != 0).count();
    println!(
        "native wgpu frame: {} (level {}, {}×{}×{} XYZ uint16) -> {} ({}×{} PGM, {nonzero} nonzero pixels)",
        source_description(&arguments.source),
        level,
        width,
        height,
        depth,
        arguments.output.display(),
        frame_width,
        frame_height,
    );
    if let Some(depth_output) = &arguments.depth_output {
        println!(
            "native wgpu ray distance: {} ({}×{} PFM, physical units, +∞ means no opacity hit)",
            depth_output.display(),
            frame_width,
            frame_height,
        );
    }
    if let Some(timing_output) = &arguments.timing_output {
        println!(
            "native wgpu timing JSON: {} (cold phases plus optional warm dispatches)",
            timing_output.display(),
        );
    }
    println!(
        "native wgpu timing: load {load_ms:.3} ms; adapter/device {:.3} ms; setup/upload {:.3} ms; dispatch/readback {:.3} ms",
        frame.timing.adapter_device_ms,
        frame.timing.setup_upload_ms,
        frame.timing.dispatch_readback_ms,
    );
    Ok(())
}

pub(super) fn parse_arguments(
    arguments: impl IntoIterator<Item = String>,
) -> Result<Arguments, String> {
    let mut root = None;
    let mut https_root = None;
    let mut s3_bucket = None;
    let mut s3_prefix = None;
    let mut s3_profile = None;
    let mut s3_region = None;
    let mut allowed_hosts = Vec::new();
    let mut output = None;
    let mut color_output = None;
    let mut depth_output = None;
    let mut timing_output = None;
    let mut warm_iterations = 0;
    let mut level = "0".to_owned();
    let mut axis = RayAxis::Z;
    let mut annotation_fixture = false;
    let mut arguments = arguments.into_iter();
    while let Some(flag) = arguments.next() {
        if flag == "--annotation-fixture" {
            if annotation_fixture {
                return Err("--annotation-fixture may be specified only once".into());
            }
            annotation_fixture = true;
            continue;
        }
        let value = arguments
            .next()
            .ok_or_else(|| format!("{flag} requires a value"))?;
        match flag.as_str() {
            "--zarr" if root.is_none() => root = Some(PathBuf::from(value)),
            "--https-root" if https_root.is_none() => https_root = Some(value),
            "--s3-bucket" if s3_bucket.is_none() => s3_bucket = Some(value),
            "--s3-prefix" if s3_prefix.is_none() => s3_prefix = Some(value),
            "--s3-profile" if s3_profile.is_none() => s3_profile = Some(value),
            "--s3-region" if s3_region.is_none() => s3_region = Some(value),
            "--allow-host" => allowed_hosts.push(value),
            "--output" if output.is_none() => output = Some(PathBuf::from(value)),
            "--color-output" if color_output.is_none() => color_output = Some(PathBuf::from(value)),
            "--depth-output" if depth_output.is_none() => depth_output = Some(PathBuf::from(value)),
            "--timing-output" if timing_output.is_none() => {
                timing_output = Some(PathBuf::from(value))
            }
            "--warm-iterations" if warm_iterations == 0 => {
                warm_iterations = value
                    .parse::<u32>()
                    .map_err(|_| "--warm-iterations must be a positive u32".to_owned())?;
                if warm_iterations == 0 {
                    return Err("--warm-iterations must be positive".into());
                }
            }
            "--level" if !value.is_empty() => level = value,
            "--axis" => {
                axis = match value.as_str() {
                    "z" | "Z" => RayAxis::Z,
                    "y" | "Y" => RayAxis::Y,
                    "x" | "X" => RayAxis::X,
                    _ => return Err(format!("--axis must be x, y, or z; got {value:?}")),
                }
            }
            "--zarr" | "--https-root" | "--s3-bucket" | "--s3-prefix" | "--s3-profile"
            | "--s3-region" | "--output" | "--color-output" | "--depth-output"
            | "--timing-output" | "--warm-iterations" => {
                return Err(format!("{flag} may be specified only once"));
            }
            "--level" => {
                return Err(
                    "--level requires `auto` or a non-empty Zarr-relative array path".into(),
                );
            }
            _ => {
                return Err(format!(
                    "unknown option {flag}; use (--zarr ROOT | --https-root URL --allow-host HOST | --s3-bucket BUCKET --s3-prefix PREFIX --s3-profile PROFILE [--s3-region REGION]) --output FRAME.pgm [--color-output FRAME.ppm] [--depth-output DEPTH.pfm] [--timing-output TIMING.json] [--warm-iterations N] [--level LEVEL] [--axis x|y|z] [--annotation-fixture]"
                ));
            }
        }
    }
    let source = match (root, https_root, s3_bucket) {
        (Some(root), None, None) => {
            if !allowed_hosts.is_empty() {
                return Err("--allow-host is only valid with --https-root".into());
            }
            if s3_prefix.is_some() || s3_profile.is_some() || s3_region.is_some() {
                return Err("S3 options require --s3-bucket".into());
            }
            SourceArgument::Local(root)
        }
        (None, Some(root), None) => {
            if allowed_hosts.is_empty() {
                return Err("--https-root requires at least one explicit --allow-host".into());
            }
            if s3_prefix.is_some() || s3_profile.is_some() || s3_region.is_some() {
                return Err("S3 options require --s3-bucket".into());
            }
            SourceArgument::Https {
                root,
                allowed_hosts,
            }
        }
        (None, None, Some(bucket)) => {
            if !allowed_hosts.is_empty() {
                return Err("--allow-host is only valid with --https-root".into());
            }
            SourceArgument::S3 {
                bucket,
                prefix: s3_prefix.ok_or_else(|| "--s3-bucket requires --s3-prefix".to_owned())?,
                profile: s3_profile
                    .ok_or_else(|| "--s3-bucket requires --s3-profile".to_owned())?,
                region: s3_region,
            }
        }
        (Some(_), Some(_), _) | (Some(_), _, Some(_)) | (_, Some(_), Some(_)) => {
            return Err("choose exactly one of --zarr, --https-root, or --s3-bucket".into());
        }
        (None, None, None) => {
            return Err("--zarr ROOT, --https-root URL, or --s3-bucket BUCKET is required".into());
        }
    };
    Ok(Arguments {
        source,
        output: output.ok_or_else(|| "--output FRAME.pgm is required".to_owned())?,
        color_output,
        depth_output,
        timing_output,
        warm_iterations,
        level,
        axis,
        annotation_fixture,
    })
}

/// A deliberately small recorder diagnostic: a red point in front of the volume and a green
/// point at the same pixel behind it. It proves that the production frame shader consumes the
/// same fixed packet layout and first-opacity depth comparison as desktop/browser; ordinary
/// callers always provide their projected scene records instead.
pub(super) fn fixture_annotation_words(frame_width: usize, frame_height: usize) -> Vec<u32> {
    let center = [frame_width as f32 * 0.5, frame_height as f32 * 0.5];
    let visible = PortableAnnotationPrimitive {
        kind: PortableAnnotationPrimitiveKind::Point,
        annotation_id: 1,
        color_srgb: [255, 0, 0],
        radius: 2.0,
        vertices: [ProjectedAnnotationVertex {
            pixel: center,
            ray_distance: 0.0,
        }; 3],
    };
    let occluded = PortableAnnotationPrimitive {
        kind: PortableAnnotationPrimitiveKind::Point,
        annotation_id: 2,
        color_srgb: [0, 255, 0],
        radius: 2.0,
        vertices: [ProjectedAnnotationVertex {
            pixel: center,
            ray_distance: f32::MAX,
        }; 3],
    };
    [visible.words(), occluded.words()]
        .into_iter()
        .flatten()
        .collect()
}

fn timing_json(
    timing: &newvolim_wgpu_frame::RenderTiming,
    load_ms: f64,
    width: usize,
    height: usize,
) -> String {
    format!(
        concat!(
            "{{\"kind\":\"newvolim-native-wgpu-frame\",",
            "\"width\":{width},\"height\":{height},",
            "\"loadMs\":{load_ms:.6},",
            "\"adapterDeviceMs\":{adapter_device_ms:.6},",
            "\"setupUploadMs\":{setup_upload_ms:.6},",
            "\"dispatchReadbackMs\":{dispatch_readback_ms:.6},",
            "\"warmIterations\":{warm_iterations},",
            "\"warmDispatchMs\":{warm_dispatch_ms:.6}}}\n"
        ),
        width = width,
        height = height,
        load_ms = load_ms,
        adapter_device_ms = timing.adapter_device_ms,
        setup_upload_ms = timing.setup_upload_ms,
        dispatch_readback_ms = timing.dispatch_readback_ms,
        warm_iterations = timing.warm_iterations,
        warm_dispatch_ms = timing.warm_dispatch_ms,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli_source::{
        open_source, physical_ray_step, resolve_level, transfer_function, SourceArgument,
    };

    #[test]
    fn command_parsing_and_source_policy_stay_in_the_binary() {
        let arguments = parse_arguments(
            [
                "--zarr",
                "data.zarr",
                "--output",
                "frame.pgm",
                "--axis",
                "x",
                "--warm-iterations",
                "3",
            ]
            .map(str::to_owned),
        )
        .unwrap();
        assert_eq!(arguments.source, SourceArgument::Local("data.zarr".into()));
        assert_eq!(arguments.axis, RayAxis::X);
        assert_eq!(arguments.warm_iterations, 3);
        assert!(parse_arguments(["--zarr", "data.zarr"].map(str::to_owned)).is_err());
        assert!(parse_arguments(
            [
                "--https-root",
                "https://example.org/store/",
                "--output",
                "remote.pgm"
            ]
            .map(str::to_owned)
        )
        .is_err());

        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let source = open_source(&SourceArgument::Local(fixture)).unwrap();
        assert_eq!(resolve_level(source.as_ref(), "auto").unwrap(), "0");
        assert_eq!(
            physical_ray_step(source.as_ref(), "0", RayAxis::Z).unwrap(),
            0.29
        );
        let transfer = transfer_function(source.as_ref()).unwrap();
        assert_eq!(transfer.color_srgb, [255, 51, 85]);
        assert_eq!([transfer.window_start, transfer.window_end], [0.0, 65535.0]);
        assert_eq!(fixture_annotation_words(128, 64).len(), 26);
    }
}
