//! Small end-to-end SAM probe for one OME-Zarr XY plane.
//!
//! This deliberately uses ROZT's plane composer and Blockflow's plain-Rust SAM boundary. It is
//! useful for checkpoint/device validation without starting the web server.

use std::{fs, path::PathBuf, time::Instant};

use blockflow::sam::{
    rasterize_mask_strokes, BoxPrompt, CachedPredictor, MaskRasterShape, PointPrompt, PromptSet,
    Sam2Variant,
};
use clap::Parser;
use newvolim_portable::{
    routes::portable_xy_crop_rgba,
    session::{DatasetPixels, LocalSession},
};
use newvolim_scene::{ChannelState, ChannelWindow, LayerId};

#[derive(Parser)]
#[command(about = "Compose one OME-Zarr plane and run repeatable SAM prompt decoding")]
struct Args {
    #[arg(long)]
    zarr: PathBuf,
    #[arg(long)]
    checkpoint: PathBuf,
    #[arg(long)]
    output: PathBuf,
    #[arg(long, default_value_t = 0)]
    channel: usize,
    #[arg(long, default_value_t = 0)]
    z: u32,
    /// Maximum composed image side. Larger planes are sampled by ROZT's pyramid-aware composer.
    #[arg(long, default_value_t = 1024)]
    maximum_side: u32,
    /// Positive prompt X in composed-image pixels. Defaults to the image centre.
    #[arg(long)]
    point_x: Option<f32>,
    /// Positive prompt Y in composed-image pixels. Defaults to the image centre.
    #[arg(long)]
    point_y: Option<f32>,
    /// Optional box in composed-image pixels: x0 y0 x1 y1.
    #[arg(long, num_args = 4)]
    bounding_box: Option<Vec<f32>>,
    /// Optional positive circular mask prompt at the positive point.
    #[arg(long)]
    mask_radius: Option<f32>,
    #[arg(long, default_value_t = 512 * 1024 * 1024_u64)]
    memory_bytes: u64,
}

fn main() {
    if let Err(error) = run(Args::parse()) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run(args: Args) -> Result<(), String> {
    let started = Instant::now();
    let pixels = DatasetPixels::new(args.memory_bytes, (args.memory_bytes / 2).max(1));
    let mut session = LocalSession::with_dataset_pixels(pixels);
    let summary = session
        .open_local_omezarr(&args.zarr)
        .map_err(|error| error.to_string())?;
    session
        .prepare_default_portable_image_layer()
        .map_err(|error| error.to_string())?;
    select_single_channel(&mut session, args.channel)?;
    let [width, height, depth] = summary
        .voxel_shape_xyz
        .ok_or("OME-Zarr dataset has no spatial volume")?;
    if u64::from(args.z) >= depth {
        return Err(format!("z={} is outside depth {depth}", args.z));
    }
    let compose_started = Instant::now();
    let crop = portable_xy_crop_rgba(
        &session,
        args.z,
        [0.0, 0.0, width as f64, height as f64],
        args.maximum_side,
    )?;
    let compose_ms = compose_started.elapsed().as_secs_f64() * 1_000.0;
    let rgb = crop
        .rgba
        .chunks_exact(4)
        .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
        .collect::<Vec<_>>();

    let load_started = Instant::now();
    let mut predictor = CachedPredictor::load(Sam2Variant::HieraTiny, &args.checkpoint)?;
    let load_ms = load_started.elapsed().as_secs_f64() * 1_000.0;
    let encode_started = Instant::now();
    let generation = predictor.set_image(&rgb, crop.width as usize, crop.height as usize)?;
    let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
    let point = [
        args.point_x.unwrap_or(crop.width as f32 * 0.5),
        args.point_y.unwrap_or(crop.height as f32 * 0.5),
    ];
    let mask_input = args.mask_radius.map(|radius| {
        (
            rasterize_mask_strokes(
                [crop.width as usize, crop.height as usize],
                &[(MaskRasterShape::Brush(radius), Some(true), vec![point])],
            ),
            256,
            256,
        )
    });
    let bounding_box = args.bounding_box.as_ref().map(|bounds| BoxPrompt {
        x0: bounds[0],
        y0: bounds[1],
        x1: bounds[2],
        y1: bounds[3],
    });
    let prompts = PromptSet {
        points: vec![PointPrompt {
            x: point[0],
            y: point[1],
            positive: true,
        }],
        bounding_box,
        mask_input,
    };
    let first_started = Instant::now();
    let first = predictor.predict(&prompts, true)?;
    let first_ms = first_started.elapsed().as_secs_f64() * 1_000.0;
    let second_started = Instant::now();
    let second = predictor.predict(&prompts, true)?;
    let second_ms = second_started.elapsed().as_secs_f64() * 1_000.0;
    if predictor.embedding_generation() != Some(generation)
        || first.width != second.width
        || first.height != second.height
        || first.masks != second.masks
    {
        return Err("repeat prompt decoding changed the cached embedding or mask".into());
    }
    let selected = first
        .scores
        .iter()
        .enumerate()
        .max_by(|left, right| left.1.total_cmp(right.1))
        .map(|(index, _)| index)
        .ok_or("SAM returned no candidates")?;
    let mask = first
        .masks
        .get(selected)
        .ok_or("SAM candidate mask is missing")?;
    let mut rgba = crop.rgba;
    for (pixel, value) in rgba.chunks_exact_mut(4).zip(mask) {
        if *value > 0.0 {
            pixel[0] = (u16::from(pixel[0]) / 2) as u8;
            pixel[1] = ((u16::from(pixel[1]) + 255) / 2) as u8;
            pixel[2] = (u16::from(pixel[2]) / 2) as u8;
        }
    }
    let frame = palace_png::RgbaFrame::new(first.width as u32, first.height as u32, rgba)
        .map_err(|error| error.to_string())?;
    fs::write(&args.output, palace_png::encode_rgba(&frame))
        .map_err(|error| format!("write {}: {error}", args.output.display()))?;
    println!(
        "output={} plane={}x{} level={} generation={} candidate={} score={:.4} compose_ms={compose_ms:.1} load_ms={load_ms:.1} encode_ms={encode_ms:.1} first_decode_ms={first_ms:.1} repeat_decode_ms={second_ms:.1} host_rss_bytes={} total_ms={:.1}",
        args.output.display(),
        first.width,
        first.height,
        crop.level,
        generation,
        selected,
        first.scores.get(selected).copied().unwrap_or_default(),
        host_rss_bytes().unwrap_or_default(),
        started.elapsed().as_secs_f64() * 1_000.0,
    );
    Ok(())
}

fn select_single_channel(session: &mut LocalSession, selected: usize) -> Result<(), String> {
    let layer = session
        .layer_channels()
        .into_iter()
        .next()
        .ok_or("dataset has no image layer")?;
    layer
        .channels
        .get(selected)
        .ok_or_else(|| format!("channel {selected} does not exist"))?;
    for channel in &layer.channels {
        session
            .set_channel_state(
                LayerId(layer.layer_id),
                channel.source_index,
                ChannelState {
                    enabled: channel.source_index == selected,
                    color_srgb: if channel.source_index == selected {
                        [255; 3]
                    } else {
                        channel.color_srgb
                    },
                    window: ChannelWindow::new(channel.window_start, channel.window_end)
                        .map_err(|error| error.to_string())?,
                    opacity: if channel.source_index == selected {
                        1.0
                    } else {
                        channel.opacity
                    },
                },
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn host_rss_bytes() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let kib = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?;
    kib.checked_mul(1024)
}
