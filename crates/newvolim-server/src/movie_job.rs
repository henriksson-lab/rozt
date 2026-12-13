//! Deterministic offline movie rendering for the embedded job backend.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use newvolim_portable::{
    render::{
        model::{NativePortableDrawRequest, RouteRenderer},
        overlays::session_marker_camera,
        payload::{composite_scene_overlays, planned_scene_route_frame},
    },
    session::LocalSession,
};
use newvolim_protocol::{MovieOutputFormat, MovieRenderJobPayload};
use newvolim_scene::{ChannelState, ChannelVolumeMode, ChannelWindow, LayerId};
use palace_frame::CameraControls;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    dataset_identity, features::store::FeatureStore, render::frame::model::PreparedScientificScene,
    session_store::ScientificSessionProvider,
};

fn channel_index(index: u32) -> Result<usize, String> {
    usize::try_from(index).map_err(|_| "channel index exceeds this platform".into())
}

pub struct MovieJobContext<'a> {
    pub job_id: &'a str,
    pub job_dir: &'a Path,
    pub input_root: &'a Path,
    pub feature_root: &'a Path,
    pub additional_input_roots: &'a [PathBuf],
    pub annotations: &'a [crate::annotation_store::layer::AnnotationLayer],
    pub scientific_sessions: &'a ScientificSessionProvider,
    pub cancel: Arc<AtomicBool>,
    pub progress: &'a dyn Fn(&str, u64, u64, &str) -> Result<(), String>,
}

pub fn run(context: MovieJobContext<'_>, payload: MovieRenderJobPayload) -> Result<(), String> {
    let project = payload
        .project
        .ok_or("movie job manifest has no frozen project")?;
    project.validate().map_err(|error| error.to_string())?;
    if project.id != payload.project_id || project.revision != payload.project_revision {
        return Err("movie job project identity differs from its frozen project".into());
    }
    let primary_dataset = project.scene_keyframes[0]
        .scene
        .layers
        .iter()
        .find(|layer| layer.kind == newvolim_protocol::MovieLayerKind::Image)
        .and_then(|layer| layer.source_dataset.as_deref())
        .ok_or("movie primary image has no configured dataset identity")?;
    let sessions = context.scientific_sessions;
    let current_revision = sessions.revision_for(primary_dataset, context.input_root)?;
    if current_revision != project.dataset_revision {
        return Err("dataset metadata revision changed after this movie was captured".into());
    }
    let captured_images = project.scene_keyframes[0]
        .scene
        .layers
        .iter()
        .filter(|layer| layer.kind == newvolim_protocol::MovieLayerKind::Image)
        .collect::<Vec<_>>();
    let input_roots = std::iter::once(context.input_root.to_owned())
        .chain(context.additional_input_roots.iter().cloned())
        .collect::<Vec<_>>();
    if captured_images.len() != input_roots.len() {
        return Err("movie image layer inputs differ from the frozen scene".into());
    }
    for (layer, root) in captured_images.iter().zip(&input_roots) {
        let expected = layer
            .source_revision
            .as_deref()
            .ok_or("movie image layer has no frozen dataset revision")?;
        let dataset = layer
            .source_dataset
            .as_deref()
            .ok_or("movie image layer has no configured dataset identity")?;
        if sessions.revision_for(dataset, root)? != expected {
            return Err(format!(
                "movie image layer {:?} changed after capture",
                layer.source_dataset
            ));
        }
    }
    validate_filename(&payload.filename, payload.settings.format)?;
    let frame_count = payload.settings.frame_count(project.duration_seconds);
    let artifacts = context.job_dir.join("artifacts");
    fs::create_dir_all(&artifacts).map_err(|error| error.to_string())?;
    let final_path = artifacts.join(&payload.filename);
    let temporary_path = artifacts.join(format!(".{}.partial", payload.filename));
    remove_path(&temporary_path)?;

    let primary_id = captured_images[0]
        .source_dataset
        .as_deref()
        .ok_or("movie primary image has no configured dataset identity")?;
    let mut session = sessions.session_for(primary_id, context.input_root)?;
    let summary = session.summary();
    for (layer, root) in captured_images
        .iter()
        .skip(1)
        .zip(context.additional_input_roots)
    {
        let dataset_id = layer
            .source_dataset
            .as_deref()
            .ok_or("movie image layer has no configured dataset identity")?;
        let source_revision = layer
            .source_revision
            .as_deref()
            .ok_or("movie image layer has no frozen dataset revision")?;
        let stable_dataset_id = dataset_identity::stable_dataset_id(root)?
            .as_str()
            .to_owned();
        let (publication, current_revision) = sessions.source_authority(dataset_id, root)?;
        if current_revision != source_revision {
            return Err(format!(
                "movie source revision changed for {dataset_id}: {current_revision}"
            ));
        }
        let instance_id = layer
            .stable_key
            .strip_prefix("image:")
            .unwrap_or(&layer.stable_key);
        session
            .add_portable_image_layer_instance_with_publication(
                root,
                stable_dataset_id,
                publication,
                source_revision.to_owned(),
                instance_id.to_owned(),
            )
            .map_err(|error| format!("add movie image layer {}: {error}", root.display()))?;
    }
    let shape = summary
        .voxel_shape_xyz
        .ok_or("movie input has no spatial voxel shape")?;
    let feature_store = crate::features::store::FeatureStore::with_revision_reader(
        context.scientific_sessions.revisions(),
    );
    validate_overlay_revisions(&project, &context, &feature_store)?;
    let spacing = session
        .portable_level_spacings()
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or("movie objects need level-zero spacing")?
        .map(f64::from);

    let mut encoder = match payload.settings.format {
        MovieOutputFormat::Mp4H264 | MovieOutputFormat::WebmVp9 => Some(start_encoder(
            payload.settings.format,
            &temporary_path,
            payload.settings.width,
            payload.settings.height,
            payload.settings.frames_per_second,
        )?),
        MovieOutputFormat::PngSequence => {
            fs::create_dir_all(&temporary_path).map_err(|error| error.to_string())?;
            None
        }
        MovieOutputFormat::TiffSequence | MovieOutputFormat::RoztFrames => {
            return Err("this movie output format is not implemented yet".into());
        }
    };
    let render_result = (|| {
        for frame_index in 0..frame_count {
            if context.cancel.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
            let scene = project
                .evaluate_output_frame(frame_index, &payload.settings)
                .map_err(|error| error.to_string())?;
            let prepared = prepare_frozen_scientific_scene(
                session,
                &scene,
                context.annotations,
                &feature_store,
                context.feature_root,
            )?;
            session = prepared
                .session
                .ok_or("prepared movie frame has no image session")?;
            let markers = prepared.markers;
            let normalized_focus = std::array::from_fn(|axis| {
                (scene.camera.focus_xyz[axis] / shape[axis].max(1) as f64).clamp(0.0, 1.0) as f32
            });
            let request = NativePortableDrawRequest {
                origin_xyz: [0; 3],
                extent_xyz: [1; 3],
                width: payload.settings.width,
                height: payload.settings.height,
                orbit_x: 0,
                orbit_y: 0,
                zoom: scene.camera.zoom,
                focus_xyz: Some(normalized_focus),
                orientation: Some(scene.camera.orientation),
            };
            let (plan, mut receipt) =
                planned_scene_route_frame(&session, request, &markers, false, true)?;
            let route = receipt.renderer;
            let attachments = composite_scene_overlays(
                &session,
                request,
                receipt.attachments,
                &markers,
                route != RouteRenderer::Native,
                receipt.physical_surfaces_are_integrated,
            )?;
            let composition = plan.composition_for(&receipt.backend_composition);
            newvolim_render::planner::finish_composition(
                &composition,
                &mut receipt.backend_composition,
            )
            .map_err(|error| format!("composition receipt failed: {error:?}"))?;
            let mut attachments = attachments;
            draw_export_overlays(
                &session,
                request,
                &scene,
                payload
                    .settings
                    .frame_time(frame_index, project.duration_seconds),
                shape,
                spacing,
                &mut attachments.rgba,
                attachments.width,
                attachments.height,
            )?;
            if frame_index == 0 {
                let poster = palace_png::RgbaFrame::new(
                    attachments.width,
                    attachments.height,
                    attachments.rgba.clone(),
                )
                .map_err(|error| error.to_string())?;
                fs::write(
                    artifacts.join("poster.png"),
                    palace_png::encode_rgba(&poster),
                )
                .map_err(|error| error.to_string())?;
            }
            if frame_index == 0
                || frame_index % u64::from(payload.settings.frames_per_second.max(1) / 2 + 1) == 0
            {
                let preview = palace_png::RgbaFrame::new(
                    attachments.width,
                    attachments.height,
                    attachments.rgba.clone(),
                )
                .map_err(|error| error.to_string())?;
                atomic_replace(
                    &artifacts.join("preview.png"),
                    &palace_png::encode_rgba(&preview),
                )?;
            }
            if let Some(child) = encoder.as_mut() {
                child
                    .stdin
                    .as_mut()
                    .ok_or("movie encoder stdin is unavailable")?
                    .write_all(&attachments.rgba)
                    .map_err(|error| format!("write movie frame to encoder: {error}"))?;
            } else {
                let rgba = palace_png::RgbaFrame::new(
                    attachments.width,
                    attachments.height,
                    attachments.rgba,
                )
                .map_err(|error| error.to_string())?;
                fs::write(
                    temporary_path.join(format!("frame-{frame_index:06}.png")),
                    palace_png::encode_rgba(&rgba),
                )
                .map_err(|error| error.to_string())?;
            }
            (context.progress)(
                "rendering",
                frame_index + 1,
                frame_count,
                &format!("Rendered frame {} of {frame_count}", frame_index + 1),
            )?;
        }
        if let Some(mut child) = encoder.take() {
            (context.progress)("encoding", frame_count, frame_count, "Encoding movie")?;
            drop(child.stdin.take());
            let status = child
                .wait()
                .map_err(|error| format!("wait for movie encoder: {error}"))?;
            if !status.success() {
                return Err(format!("movie encoder exited with {status}"));
            }
        }
        (context.progress)(
            "publishing",
            frame_count,
            frame_count,
            "Publishing artifacts",
        )?;
        Ok(())
    })();
    if let Err(error) = render_result {
        if let Some(mut child) = encoder {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = remove_path(&temporary_path);
        return Err(error);
    }
    if final_path.exists() {
        remove_path(&final_path)?;
    }
    fs::rename(&temporary_path, &final_path).map_err(|error| error.to_string())?;
    let frozen_path = artifacts.join("movie.json");
    fs::write(
        &frozen_path,
        serde_json::to_vec_pretty(&json!({
            "schemaVersion": 1,
            "jobId": context.job_id,
            "project": project,
            "settings": payload.settings,
            "frameCount": frame_count,
            "sampling": "fixedRateEndExclusive",
            "output": payload.filename,
            "datasetRevision": current_revision,
            "imageInputs": captured_images.iter().map(|layer| json!({
                "dataset": layer.source_dataset,
                "revision": layer.source_revision,
            })).collect::<Vec<_>>(),
            "renderer": {
                "name": "newvolim-server",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "warnings": [],
        }))
        .map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    fs::write(
        context.job_dir.join("result.json"),
        serde_json::to_vec_pretty(&json!({
            "movieProjectId": payload.project_id,
            "movieProjectRevision": payload.project_revision,
            "frames": frame_count,
            "artifact": format!("artifacts/{}", payload.filename),
            "manifest": "artifacts/movie.json",
            "poster": "artifacts/poster.png"
        }))
        .map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

/// Frozen jobs already carry the exact annotation layers captured at submission. They still use
/// the same prepared-scene boundary as interactive and thumbnail rendering; only the annotation
/// provider differs from the live store.
fn prepare_frozen_scientific_scene(
    mut session: LocalSession,
    scene: &newvolim_protocol::SceneSnapshot,
    annotations: &[crate::annotation_store::layer::AnnotationLayer],
    features: &FeatureStore,
    feature_root: &Path,
) -> Result<PreparedScientificScene, String> {
    apply_scene(&mut session, scene)?;
    let visible = annotations
        .iter()
        .filter(|layer| {
            scene
                .layers
                .iter()
                .find(|state| {
                    state.stable_key == format!("annotation:{}", layer.id)
                        || state.stable_key == format!("annotation:primary:{}", layer.id)
                })
                .map_or(layer.visible, |state| state.visible)
        })
        .flat_map(|layer| layer.annotations.iter().cloned())
        .collect::<Vec<_>>();
    session
        .set_authored_annotations(&visible)
        .map_err(|error| error.to_string())?;
    let spacing = session
        .portable_level_spacings()
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or("prepared export needs level-zero spacing")?
        .map(f64::from);
    let markers = features.overlays().object_markers(
        feature_root,
        &scene.object_overlays,
        spacing,
        newvolim_protocol::DEFAULT_3D_OBJECT_BUDGET as usize,
    )?;
    #[cfg(feature = "renderer-native")]
    let native_volume = crate::render::encoding::palace_native_scalar_request(&session);
    #[cfg(feature = "renderer-native")]
    let native_masks: std::sync::Arc<[palace_frame::NativeMaskVolume]> =
        crate::render::encoding::palace_native_masks(&markers)
            .unwrap_or_default()
            .into();
    #[cfg(feature = "renderer-native")]
    let native_available = native_volume.is_some();
    #[cfg(not(feature = "renderer-native"))]
    let native_available = false;
    let extensions = features.render_extensions();
    let render_plans = Some([false, true].map(|wants_depth| {
        newvolim_portable::render::payload::scene_render_plan_with_extensions(
            &session,
            &markers,
            wants_depth,
            true,
            native_available,
            extensions.as_ref(),
        )
    }));
    Ok(PreparedScientificScene {
        session: Some(session),
        markers,
        extensions,
        render_plans,
        #[cfg(feature = "renderer-native")]
        native_volume,
        #[cfg(feature = "renderer-native")]
        native_masks,
    })
}

struct Encoder {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
}

impl Encoder {
    fn kill(&mut self) -> std::io::Result<()> {
        self.child.kill()
    }

    fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.child.wait()
    }
}

fn start_encoder(
    format: MovieOutputFormat,
    output: &Path,
    width: u32,
    height: u32,
    fps: u32,
) -> Result<Encoder, String> {
    let mut command = Command::new("ffmpeg");
    command.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "rawvideo",
        "-pixel_format",
        "rgba",
        "-video_size",
        &format!("{width}x{height}"),
        "-framerate",
        &fps.to_string(),
        "-i",
        "-",
        "-an",
    ]);
    match format {
        MovieOutputFormat::Mp4H264 => {
            command.args([
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-movflags",
                "+faststart",
            ]);
        }
        MovieOutputFormat::WebmVp9 => {
            command.args(["-c:v", "libvpx-vp9", "-pix_fmt", "yuv420p"]);
        }
        _ => return Err("format does not use the video encoder".into()),
    }
    let mut child = command
        .arg(output)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| format!("start ffmpeg: {error}"))?;
    let stdin = child.stdin.take().ok_or("ffmpeg has no stdin")?;
    Ok(Encoder {
        child,
        stdin: Some(stdin),
    })
}

/// The captured scene state of one session image layer: by instance key, else by position.
fn captured_image_layer<'a>(
    scene: &'a newvolim_protocol::SceneSnapshot,
    layer: &newvolim_protocol::LayerChannelSummary,
    layer_index: usize,
) -> Option<&'a newvolim_protocol::MovieLayerState> {
    let instance_key = format!("image:{}", layer.instance_id);
    let mut images = scene
        .layers
        .iter()
        .filter(|value| value.kind == newvolim_protocol::MovieLayerKind::Image);
    images
        .clone()
        .find(|l| l.stable_key == instance_key)
        .or_else(|| images.nth(layer_index))
}

/// The captured scene state of one channel of a session image layer (`layer_index` is its
/// position in `session.layer_channels()`), matched the way [`apply_scene`] applies it.
pub(crate) fn captured_channel<'a>(
    scene: &'a newvolim_protocol::SceneSnapshot,
    layer: &newvolim_protocol::LayerChannelSummary,
    layer_index: usize,
    channel: &newvolim_protocol::ChannelSummary,
) -> Option<&'a newvolim_protocol::MovieChannelState> {
    let instance_key = format!("image:{}", layer.instance_id);
    let source = captured_image_layer(scene, layer, layer_index)
        .and_then(|value| value.source_dataset.as_deref());
    scene.channels.iter().find(|value| {
        source.is_none_or(|source| source == value.dataset_id)
            && (value.layer_key == instance_key
                || !scene.channels.iter().any(|c| c.layer_key == instance_key))
            && match (&value.channel_name, &channel.label) {
                (Some(left), Some(right)) => left == right,
                _ => value.source_index_fallback == channel.source_index,
            }
    })
}

pub(crate) fn apply_scene(
    session: &mut LocalSession,
    scene: &newvolim_protocol::SceneSnapshot,
) -> Result<(), String> {
    session
        .set_timepoint(scene.timepoint)
        .map_err(|error| error.to_string())?;
    session
        .set_depth_scale(scene.depth_scale)
        .map_err(|error| error.to_string())?;
    let layers = session.layer_channels();
    if layers.is_empty() {
        return Err("movie session has no image layer".into());
    }
    for (layer_index, layer) in layers.iter().enumerate() {
        let captured_layer = captured_image_layer(scene, layer, layer_index);
        session
            .set_layer_visible(
                LayerId(layer.layer_id),
                captured_layer.is_none_or(|value| value.visible),
            )
            .map_err(|error| error.to_string())?;
        for channel in &layer.channels {
            let Some(captured) = captured_channel(scene, layer, layer_index, channel) else {
                continue;
            };
            session
                .set_channel_state(
                    LayerId(layer.layer_id),
                    channel_index(channel.source_index)?,
                    ChannelState {
                        enabled: captured.enabled
                            && captured.volume_enabled
                            && captured.rendering_mode != "hidden",
                        color_srgb: captured
                            .color
                            .map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8),
                        window: ChannelWindow::new(
                            f64::from(captured.window[0]),
                            f64::from(captured.window[1]),
                        )
                        .map_err(|error| format!("movie channel window: {error:?}"))?,
                        opacity: captured.opacity,
                        inverted: captured.inverted,
                        volume_mode: if captured.rendering_mode == "isosurface" {
                            ChannelVolumeMode::Isosurface
                        } else {
                            ChannelVolumeMode::Volume
                        },
                        isosurface_value: captured
                            .isosurface_value
                            .unwrap_or((captured.window[0] + captured.window[1]) * 0.5),
                    },
                )
                .map_err(|error| error.to_string())?;
        }
    }
    session.apply_mesh_layer_states(&scene.layers).map_err(|error| error.to_string())?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_export_overlays(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    scene: &newvolim_protocol::SceneSnapshot,
    movie_seconds: f64,
    shape_xyz: [u64; 3],
    spacing_xyz: [f64; 3],
    rgba: &mut [u8],
    width: u32,
    height: u32,
) -> Result<(), String> {
    let text_scale = (width.min(height) / 420).clamp(1, 4);
    if let Some(title) = scene.overlays.title.as_deref() {
        draw_text_box(
            rgba,
            width,
            height,
            title,
            TextAnchor::TopCenter,
            text_scale,
        );
    }
    if scene.overlays.timestamp {
        draw_text_box(
            rgba,
            width,
            height,
            &format!("T {}  {:.2} S", scene.timepoint, movie_seconds),
            TextAnchor::TopRight,
            text_scale,
        );
    }
    if scene.overlays.scale_bar {
        let camera = session_marker_camera(
            session,
            CameraControls {
                orbit_delta: [request.orbit_x, request.orbit_y],
                zoom: request.zoom,
                focus_xyz: request.focus_xyz,
                orientation: request.orientation,
            },
        )?;
        let normalized = request.focus_xyz.unwrap_or([0.5; 3]);
        let focus_zyx = [
            normalized[2] * shape_xyz[2] as f32 * spacing_xyz[2] as f32,
            normalized[1] * shape_xyz[1] as f32 * spacing_xyz[1] as f32,
            normalized[0] * shape_xyz[0] as f32 * spacing_xyz[0] as f32,
        ];
        let relative = [
            focus_zyx[0] - camera.origin[0],
            focus_zyx[1] - camera.origin[1],
            focus_zyx[2] - camera.origin[2],
        ];
        let distance = relative
            .iter()
            .zip(camera.forward)
            .map(|(value, axis)| value * axis)
            .sum::<f32>();
        let pixels_per_unit = camera.pixels_per_unit(distance, height);
        if pixels_per_unit.is_finite() && pixels_per_unit > 0.0 {
            let physical = nice_scale_length(100.0 / pixels_per_unit);
            let bar_pixels = (physical * pixels_per_unit).round().max(1.0) as u32;
            let margin = 16_u32.saturating_mul(text_scale);
            let y = height.saturating_sub(margin);
            let x0 = margin;
            let x1 = x0
                .saturating_add(bar_pixels)
                .min(width.saturating_sub(margin));
            draw_line(rgba, width, height, x0, y, x1, y, 2 * text_scale);
            draw_line(
                rgba,
                width,
                height,
                x0,
                y.saturating_sub(4 * text_scale),
                x0,
                y.saturating_add(1),
                text_scale,
            );
            draw_line(
                rgba,
                width,
                height,
                x1,
                y.saturating_sub(4 * text_scale),
                x1,
                y.saturating_add(1),
                text_scale,
            );
            let unit = scene
                .overlays
                .scale_unit
                .as_deref()
                .map(display_unit)
                .unwrap_or("UNITS");
            draw_text_at(
                rgba,
                width,
                height,
                x0,
                y.saturating_sub(12 * text_scale),
                &format_scale(physical, unit),
                text_scale,
            );
        }
    }
    Ok(())
}

fn nice_scale_length(target: f32) -> f32 {
    if !target.is_finite() || target <= 0.0 {
        return 1.0;
    }
    let decade = 10_f32.powf(target.log10().floor());
    let normalized = target / decade;
    let step = if normalized < 1.5 {
        1.0
    } else if normalized < 3.5 {
        2.0
    } else if normalized < 7.5 {
        5.0
    } else {
        10.0
    };
    step * decade
}

fn display_unit(unit: &str) -> &str {
    match unit.to_ascii_lowercase().as_str() {
        "micrometer" | "micrometre" | "um" | "µm" => "UM",
        "millimeter" | "millimetre" | "mm" => "MM",
        "nanometer" | "nanometre" | "nm" => "NM",
        _ => unit,
    }
}

fn format_scale(value: f32, unit: &str) -> String {
    if value >= 100.0 || value.fract().abs() < 0.01 {
        format!("{value:.0} {unit}")
    } else if value >= 10.0 {
        format!("{value:.1} {unit}")
    } else {
        format!("{value:.2} {unit}")
    }
}

#[derive(Clone, Copy)]
enum TextAnchor {
    TopCenter,
    TopRight,
}

fn draw_text_box(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    text: &str,
    anchor: TextAnchor,
    scale: u32,
) {
    let text_width = text.chars().count() as u32 * 6 * scale;
    let padding = 4 * scale;
    let box_width = text_width.saturating_add(padding * 2).min(width);
    let box_height = 7 * scale + padding * 2;
    let x = match anchor {
        TextAnchor::TopCenter => width.saturating_sub(box_width) / 2,
        TextAnchor::TopRight => width.saturating_sub(box_width).saturating_sub(8 * scale),
    };
    let y = 8 * scale;
    darken_rect(rgba, width, height, x, y, box_width, box_height);
    draw_text_at(rgba, width, height, x + padding, y + padding, text, scale);
}

fn darken_rect(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    rect_width: u32,
    rect_height: u32,
) {
    for py in y..y.saturating_add(rect_height).min(height) {
        for px in x..x.saturating_add(rect_width).min(width) {
            let index = ((py * width + px) * 4) as usize;
            rgba[index] /= 3;
            rgba[index + 1] /= 3;
            rgba[index + 2] /= 3;
            rgba[index + 3] = 255;
        }
    }
}

fn draw_text_at(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    mut x: u32,
    y: u32,
    text: &str,
    scale: u32,
) {
    for character in text.chars() {
        let glyph = glyph_5x7(character.to_ascii_uppercase());
        for (row, bits) in glyph.into_iter().enumerate() {
            for column in 0..5 {
                if bits & (1 << (4 - column)) != 0 {
                    fill_white(
                        rgba,
                        width,
                        height,
                        x + column * scale,
                        y + row as u32 * scale,
                        scale,
                        scale,
                    );
                }
            }
        }
        x = x.saturating_add(6 * scale);
        if x >= width {
            break;
        }
    }
}

fn draw_line(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    thickness: u32,
) {
    fill_white(
        rgba,
        width,
        height,
        x0.min(x1),
        y0.min(y1),
        x0.abs_diff(x1).saturating_add(thickness),
        y0.abs_diff(y1).saturating_add(thickness),
    );
}

fn fill_white(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    fill_width: u32,
    fill_height: u32,
) {
    for py in y..y.saturating_add(fill_height).min(height) {
        for px in x..x.saturating_add(fill_width).min(width) {
            let index = ((py * width + px) * 4) as usize;
            rgba[index..index + 4].copy_from_slice(&[255, 255, 255, 255]);
        }
    }
}

fn glyph_5x7(character: char) -> [u8; 7] {
    match character {
        'A' => [14, 17, 17, 31, 17, 17, 17],
        'B' => [30, 17, 17, 30, 17, 17, 30],
        'C' => [14, 17, 16, 16, 16, 17, 14],
        'D' => [30, 17, 17, 17, 17, 17, 30],
        'E' => [31, 16, 16, 30, 16, 16, 31],
        'F' => [31, 16, 16, 30, 16, 16, 16],
        'G' => [14, 17, 16, 23, 17, 17, 14],
        'H' => [17, 17, 17, 31, 17, 17, 17],
        'I' => [31, 4, 4, 4, 4, 4, 31],
        'J' => [7, 2, 2, 2, 18, 18, 12],
        'K' => [17, 18, 20, 24, 20, 18, 17],
        'L' => [16, 16, 16, 16, 16, 16, 31],
        'M' => [17, 27, 21, 21, 17, 17, 17],
        'N' => [17, 25, 21, 19, 17, 17, 17],
        'O' => [14, 17, 17, 17, 17, 17, 14],
        'P' => [30, 17, 17, 30, 16, 16, 16],
        'Q' => [14, 17, 17, 17, 21, 18, 13],
        'R' => [30, 17, 17, 30, 20, 18, 17],
        'S' => [15, 16, 16, 14, 1, 1, 30],
        'T' => [31, 4, 4, 4, 4, 4, 4],
        'U' => [17, 17, 17, 17, 17, 17, 14],
        'V' => [17, 17, 17, 17, 17, 10, 4],
        'W' => [17, 17, 17, 21, 21, 21, 10],
        'X' => [17, 17, 10, 4, 10, 17, 17],
        'Y' => [17, 17, 10, 4, 4, 4, 4],
        'Z' => [31, 1, 2, 4, 8, 16, 31],
        '0' => [14, 17, 19, 21, 25, 17, 14],
        '1' => [4, 12, 4, 4, 4, 4, 14],
        '2' => [14, 17, 1, 2, 4, 8, 31],
        '3' => [30, 1, 1, 14, 1, 1, 30],
        '4' => [2, 6, 10, 18, 31, 2, 2],
        '5' => [31, 16, 16, 30, 1, 1, 30],
        '6' => [14, 16, 16, 30, 17, 17, 14],
        '7' => [31, 1, 2, 4, 8, 8, 8],
        '8' => [14, 17, 17, 14, 17, 17, 14],
        '9' => [14, 17, 17, 15, 1, 1, 14],
        '.' => [0, 0, 0, 0, 0, 12, 12],
        ':' => [0, 12, 12, 0, 12, 12, 0],
        '-' => [0, 0, 0, 31, 0, 0, 0],
        '_' => [0, 0, 0, 0, 0, 0, 31],
        '/' => [1, 2, 2, 4, 8, 8, 16],
        '+' => [0, 4, 4, 31, 4, 4, 0],
        '(' => [2, 4, 8, 8, 8, 4, 2],
        ')' => [8, 4, 2, 2, 2, 4, 8],
        ' ' => [0; 7],
        _ => [14, 17, 1, 2, 4, 0, 4],
    }
}

fn validate_filename(filename: &str, format: MovieOutputFormat) -> Result<(), String> {
    let path = PathBuf::from(filename);
    if filename.is_empty()
        || path.components().count() != 1
        || filename.starts_with('.')
        || filename.contains('/')
        || filename.contains('\\')
    {
        return Err("movie filename must be one safe path component".into());
    }
    let expected = match format {
        MovieOutputFormat::Mp4H264 => ".mp4",
        MovieOutputFormat::WebmVp9 => ".webm",
        MovieOutputFormat::PngSequence => ".frames",
        MovieOutputFormat::TiffSequence => ".tiff-frames",
        MovieOutputFormat::RoztFrames => ".rozt-frames",
    };
    if !filename.ends_with(expected) {
        return Err(format!("movie filename must end in {expected}"));
    }
    Ok(())
}

fn remove_path(path: &Path) -> Result<(), String> {
    if path.is_dir() {
        fs::remove_dir_all(path).map_err(|error| error.to_string())
    } else if path.exists() {
        fs::remove_file(path).map_err(|error| error.to_string())
    } else {
        Ok(())
    }
}

fn atomic_replace(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
    fs::rename(temporary, path).map_err(|error| error.to_string())
}

pub(crate) fn annotation_revision(
    layers: &[crate::annotation_store::layer::AnnotationLayer],
) -> Result<String, String> {
    let mut layers = layers.to_vec();
    layers.sort_by_key(|layer| layer.id);
    let mut digest = Sha256::new();
    digest.update(b"rozt.movie-annotations/v1\0");
    for layer in layers {
        digest.update(layer.id.to_le_bytes());
        digest.update((layer.name.len() as u64).to_le_bytes());
        digest.update(layer.name.as_bytes());
        digest.update(serde_json::to_vec(&layer.annotations).map_err(|error| error.to_string())?);
    }
    Ok(format!("annotation-sha256:{:x}", digest.finalize()))
}

pub(crate) fn feature_revision(
    features: &crate::features::store::FeatureStore,
    root: &Path,
) -> Result<String, String> {
    let manifest = features.manifests().read(root)?;
    let mut digest = Sha256::new();
    digest.update(b"rozt.movie-features/v1\0");
    digest.update(serde_json::to_vec(&manifest).map_err(|error| error.to_string())?);
    for label in &manifest.labels {
        digest.update(
            serde_json::to_vec(&features.reviews().label_review_summary(root, &label.name)?)
                .map_err(|error| error.to_string())?,
        );
    }
    for objects in &manifest.objects {
        digest.update(
            serde_json::to_vec(&features.reviews().review_summary(root, &objects.name)?)
                .map_err(|error| error.to_string())?,
        );
    }
    Ok(format!("feature-state-sha256:{:x}", digest.finalize()))
}

fn validate_overlay_revisions(
    project: &newvolim_protocol::MovieProject,
    context: &MovieJobContext<'_>,
    features: &crate::features::store::FeatureStore,
) -> Result<(), String> {
    let scene = &project.scene_keyframes[0].scene;
    let annotation_expected = scene
        .layers
        .iter()
        .filter(|layer| layer.kind == newvolim_protocol::MovieLayerKind::Annotation)
        .filter_map(|layer| layer.source_revision.as_deref())
        .next();
    if let Some(expected) = annotation_expected {
        if annotation_revision(context.annotations)? != expected {
            return Err("movie annotations changed after capture".into());
        }
    }
    let feature_expected = scene
        .layers
        .iter()
        .filter(|layer| {
            matches!(
                layer.kind,
                newvolim_protocol::MovieLayerKind::Label
                    | newvolim_protocol::MovieLayerKind::Object
                    | newvolim_protocol::MovieLayerKind::Measurement
                    | newvolim_protocol::MovieLayerKind::Tracking
            )
        })
        .filter_map(|layer| layer.source_revision.as_deref())
        .next();
    if let Some(expected) = feature_expected {
        if feature_revision(features, context.feature_root)? != expected {
            return Err("movie labels or object measurements changed after capture".into());
        }
    }
    Ok(())
}
