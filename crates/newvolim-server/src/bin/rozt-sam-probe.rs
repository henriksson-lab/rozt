//! Small end-to-end SAM probe for one OME-Zarr XY plane.
//!
//! This deliberately uses ROZT's plane composer and Blockflow's plain-Rust SAM boundary. It is
//! useful for checkpoint/device validation without starting the web server.

use std::{fs, path::PathBuf, time::Instant};

use blockflow::sam::{
    rasterize_mask_strokes, BoxPrompt, CachedPredictor, MaskRasterShape, PointPrompt, PromptSet,
    Sam1CachedPredictor, Sam2Variant,
};
use blockflow::sam_training::{
    Sam1DecoderTrainingSession, Sam2DecoderLossConfig, Sam2TrainingDevice,
};
use clap::Parser;
use newvolim_portable::{
    render::slices::{portable_xy_crop_rgba, rgba_over_black_rgb},
    session::{DatasetPixels, LocalSession},
};
use newvolim_scene::{ChannelState, ChannelWindow, LayerId};

#[derive(Parser)]
#[command(about = "Compose one OME-Zarr plane and run repeatable SAM prompt decoding")]
struct Args {
    #[arg(long)]
    zarr: PathBuf,
    #[arg(long, required_unless_present = "compose_only")]
    checkpoint: Option<PathBuf>,
    /// Compose and save the model input without loading or running SAM.
    #[arg(long)]
    compose_only: bool,
    /// Load the checkpoint as a native SAM1 ViT-B / micro-sam model.
    #[arg(long)]
    sam1: bool,
    /// SAM2 checkpoint architecture. Ignored with --sam1.
    #[arg(long, value_enum, default_value_t = ProbeSam2Variant::Tiny)]
    variant: ProbeSam2Variant,
    #[arg(long)]
    output: PathBuf,
    /// Optional path for the unmodified image passed to SAM.
    #[arg(long)]
    input_output: Option<PathBuf>,
    #[arg(long, default_value_t = 0)]
    channel: usize,
    #[arg(long, default_value_t = 0)]
    z: u32,
    /// Maximum composed image side. Larger planes are sampled by ROZT's pyramid-aware composer.
    #[arg(long, default_value_t = 1024)]
    maximum_side: u32,
    /// Optional crop in source-image coordinates: x0 y0 x1 y1.
    #[arg(long, num_args = 4)]
    crop_bounds: Option<Vec<f64>>,
    /// Positive prompt X in composed-image pixels. Defaults to the image centre.
    #[arg(long)]
    point_x: Option<f32>,
    /// Positive prompt Y in composed-image pixels. Defaults to the image centre.
    #[arg(long)]
    point_y: Option<f32>,
    /// Positive prompt as x y in composed-image pixels. Repeatable. When omitted, point-x/y or
    /// the image centre supplies one positive point.
    #[arg(long, num_args = 2)]
    positive_point: Vec<f32>,
    /// Additional negative point in composed-image pixels, as x y. Repeatable.
    #[arg(long, num_args = 2)]
    negative_point: Vec<f32>,
    /// Optional box in composed-image pixels: x0 y0 x1 y1.
    #[arg(long, num_args = 4)]
    bounding_box: Option<Vec<f32>>,
    /// Optional positive circular mask prompt at the positive point.
    #[arg(long)]
    mask_radius: Option<f32>,
    #[arg(long, default_value_t = 512 * 1024 * 1024_u64)]
    memory_bytes: u64,
    /// SAM1 only: perform one native decoder update, save the overlay, and reload it for inference.
    #[arg(long)]
    train_smoke_decoder: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum ProbeSam2Variant {
    Tiny,
    Small,
    BasePlus,
    Large,
}

impl ProbeSam2Variant {
    fn native(self) -> Sam2Variant {
        match self {
            Self::Tiny => Sam2Variant::HieraTiny,
            Self::Small => Sam2Variant::HieraSmall,
            Self::BasePlus => Sam2Variant::HieraBasePlus,
            Self::Large => Sam2Variant::HieraLarge,
        }
    }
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
    let source_bounds = args
        .crop_bounds
        .as_deref()
        .map(|bounds| [bounds[0], bounds[1], bounds[2], bounds[3]])
        .unwrap_or([0.0, 0.0, width as f64, height as f64]);
    let crop = portable_xy_crop_rgba(&session, args.z, source_bounds, args.maximum_side)?;
    let compose_ms = compose_started.elapsed().as_secs_f64() * 1_000.0;
    let rgb = rgba_over_black_rgb(&crop.rgba);
    if let Some(path) = &args.input_output {
        let opaque = rgb
            .chunks_exact(3)
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255])
            .collect();
        let frame = palace_png::RgbaFrame::new(crop.width, crop.height, opaque)
            .map_err(|error| error.to_string())?;
        fs::write(path, palace_png::encode_rgba(&frame))
            .map_err(|error| format!("write {}: {error}", path.display()))?;
    }
    let mut values = rgb
        .chunks_exact(3)
        .map(|pixel| pixel[0].max(pixel[1]).max(pixel[2]))
        .collect::<Vec<_>>();
    values.sort_unstable();
    let percentile = |numerator: usize| values[values.len().saturating_sub(1) * numerator / 100];
    println!(
        "input range {}..{}, p1={}, p50={}, p99={}, unique={}, level={}",
        values.first().copied().unwrap_or(0),
        values.last().copied().unwrap_or(0),
        percentile(1),
        percentile(50),
        percentile(99),
        {
            values.dedup();
            values.len()
        },
        crop.level
    );
    if args.compose_only {
        println!("compose {compose_ms:.1} ms");
        return Ok(());
    }

    let load_started = Instant::now();
    enum Predictor {
        Sam2(CachedPredictor),
        Sam1(Sam1CachedPredictor),
    }
    let mut predictor = if args.sam1 {
        Predictor::Sam1(Sam1CachedPredictor::load_vit_b(
            args.checkpoint
                .as_ref()
                .expect("clap requires a checkpoint"),
        )?)
    } else {
        Predictor::Sam2(CachedPredictor::load(
            args.variant.native(),
            args.checkpoint
                .as_ref()
                .expect("clap requires a checkpoint"),
        )?)
    };
    let load_ms = load_started.elapsed().as_secs_f64() * 1_000.0;
    let encode_started = Instant::now();
    let generation = match &mut predictor {
        Predictor::Sam2(predictor) => {
            predictor.set_image(&rgb, crop.width as usize, crop.height as usize)?
        }
        Predictor::Sam1(predictor) => {
            predictor.set_image(&rgb, crop.width as usize, crop.height as usize)?
        }
    };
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
    let mut points = if args.positive_point.is_empty() {
        vec![PointPrompt {
            x: point[0],
            y: point[1],
            positive: true,
        }]
    } else {
        args.positive_point
            .chunks_exact(2)
            .map(|point| PointPrompt {
                x: point[0],
                y: point[1],
                positive: true,
            })
            .collect()
    };
    points.extend(
        args.negative_point
            .chunks_exact(2)
            .map(|point| PointPrompt {
                x: point[0],
                y: point[1],
                positive: false,
            }),
    );
    let prompts = PromptSet {
        points,
        bounding_box,
        mask_input,
    };
    let first_started = Instant::now();
    let first = match &predictor {
        Predictor::Sam2(predictor) => predictor.predict(&prompts, true)?,
        Predictor::Sam1(predictor) => predictor.predict(&prompts, true)?,
    };
    let first_ms = first_started.elapsed().as_secs_f64() * 1_000.0;
    let second_started = Instant::now();
    let second = match &predictor {
        Predictor::Sam2(predictor) => predictor.predict(&prompts, true)?,
        Predictor::Sam1(predictor) => predictor.predict(&prompts, true)?,
    };
    let second_ms = second_started.elapsed().as_secs_f64() * 1_000.0;
    let current_generation = match &predictor {
        Predictor::Sam2(predictor) => predictor.embedding_generation(),
        Predictor::Sam1(predictor) => predictor.embedding_generation(),
    };
    if current_generation != Some(generation)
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
    for (index, (score, candidate)) in first.scores.iter().zip(&first.masks).enumerate() {
        println!(
            "candidate={index} score={score:.6} positive_pixels={}",
            candidate.iter().filter(|value| **value > 0.0).count()
        );
    }
    let training_target = mask.iter().map(|value| *value > 0.0).collect::<Vec<_>>();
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
    if let Some(decoder_path) = &args.train_smoke_decoder {
        if !args.sam1 {
            return Err("--train-smoke-decoder currently requires --sam1".into());
        }
        drop(predictor);
        let mut trainer = Sam1DecoderTrainingSession::load_on_device(
            args.checkpoint
                .as_ref()
                .expect("clap requires a checkpoint"),
            None,
            Sam2TrainingDevice::Cpu,
            1e-6,
            1e-4,
            Sam2DecoderLossConfig::default(),
        )
        .map_err(|error| error.to_string())?;
        let encoded = trainer
            .encode_image(&rgb, first.width, first.height)
            .map_err(|error| error.to_string())?;
        let example = trainer
            .prepare_example_from_encoded(
                &encoded,
                &prompts,
                &training_target,
                first.width,
                first.height,
            )
            .map_err(|error| error.to_string())?;
        let metrics = trainer.step(&example).map_err(|error| error.to_string())?;
        trainer
            .save_decoder(decoder_path)
            .map_err(|error| error.to_string())?;
        drop(trainer);
        let mut reloaded = Sam1CachedPredictor::load_vit_b_with_mask_decoder(
            args.checkpoint
                .as_ref()
                .expect("clap requires a checkpoint"),
            decoder_path,
        )?;
        reloaded.set_image(&rgb, first.width, first.height)?;
        let reloaded_prediction = reloaded.predict(&prompts, false)?;
        if reloaded_prediction.masks.is_empty() {
            return Err("reloaded SAM1 decoder overlay returned no mask".into());
        }
        println!(
            "train_smoke_decoder={} loss={:.6} dice={:.6} reloaded_masks={}",
            decoder_path.display(),
            metrics.total_loss,
            metrics.soft_dice,
            reloaded_prediction.masks.len()
        );
    }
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
    let selected_source = layer
        .channels
        .get(selected)
        .ok_or_else(|| format!("channel {selected} does not exist"))?
        .source_index;
    for channel in &layer.channels {
        let source_index = usize::try_from(channel.source_index)
            .map_err(|_| "channel index exceeds this platform")?;
        session
            .set_channel_state(
                LayerId(layer.layer_id),
                source_index,
                ChannelState {
                    enabled: channel.source_index == selected_source,
                    color_srgb: if channel.source_index == selected_source {
                        [255; 3]
                    } else {
                        channel.color_srgb
                    },
                    window: ChannelWindow::new(channel.window_start, channel.window_end)
                        .map_err(|error| error.to_string())?,
                    opacity: if channel.source_index == selected_source {
                        1.0
                    } else {
                        channel.opacity
                    },
                    inverted: channel.inverted,
                    volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
                    isosurface_value: ((channel.window_start + channel.window_end) * 0.5) as f32,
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
