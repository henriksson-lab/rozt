//! Durable movie projects and their deterministic timeline evaluator.
//!
//! These types are shared by the browser, server and batch worker. Keeping evaluation here makes
//! an interactive preview and a final render resolve the same frame state.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::objects::query::ObjectOverlayRequest;

pub const MOVIE_SCHEMA_VERSION: u32 = 2;

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MovieProject {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub schema_version: u32,
    pub revision: u64,
    pub dataset_id: String,
    pub dataset_revision: String,
    pub duration_seconds: f64,
    #[serde(default)]
    pub scene_keyframes: Vec<MovieSceneKeyframe>,
    #[serde(default)]
    pub tracks: Vec<MovieTrack>,
    #[serde(default)]
    pub default_render: MovieRenderSettings,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MovieProjectCreate {
    pub name: String,
    pub duration_seconds: f64,
    pub initial_scene: SceneSnapshot,
    #[serde(default)]
    pub default_render: MovieRenderSettings,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MovieProjectUpdate {
    pub expected_revision: u64,
    pub name: String,
    pub duration_seconds: f64,
    pub scene_keyframes: Vec<MovieSceneKeyframe>,
    #[serde(default)]
    pub tracks: Vec<MovieTrack>,
    pub default_render: MovieRenderSettings,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MovieProjectSummary {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub revision: u64,
    pub duration_seconds: f64,
    pub keyframe_count: u64,
    pub updated_at_ms: u64,
}

impl From<&MovieProject> for MovieProjectSummary {
    fn from(project: &MovieProject) -> Self {
        Self {
            id: project.id.clone(),
            name: project.name.clone(),
            owner: project.owner.clone(),
            revision: project.revision,
            duration_seconds: project.duration_seconds,
            keyframe_count: u64::try_from(project.scene_keyframes.len())
                .expect("keyframe count fits the fixed-width wire contract"),
            updated_at_ms: project.updated_at_ms,
        }
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MovieSceneKeyframe {
    pub id: String,
    pub at_seconds: f64,
    #[serde(default)]
    pub easing_to_next: MovieEasing,
    pub scene: SceneSnapshot,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MovieEasing {
    Linear,
    #[default]
    Smooth,
    Hold,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SceneSnapshot {
    pub camera: MovieCamera,
    pub timepoint: u32,
    #[serde(
        default,
        deserialize_with = "crate::render::wire::deserialize_scene_overlays"
    )]
    pub channels: Vec<MovieChannelState>,
    #[serde(
        default,
        deserialize_with = "crate::render::wire::deserialize_scene_overlays"
    )]
    pub layers: Vec<MovieLayerState>,
    #[serde(
        default,
        deserialize_with = "crate::render::wire::deserialize_scene_overlays"
    )]
    pub label_styles: Vec<MovieLabelState>,
    /// Fully resolved marker, filter, gate and tracking requests for object table overlays.
    #[serde(
        default,
        deserialize_with = "crate::render::wire::deserialize_scene_overlays"
    )]
    pub object_overlays: Vec<ObjectOverlayRequest>,
    #[serde(default)]
    pub slices_xyz: [f64; 3],
    #[serde(default = "default_depth_scale")]
    pub depth_scale: f32,
    #[serde(default)]
    pub overlays: MovieOverlayState,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MovieLabelState {
    pub stable_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_domain: Option<String>,
    pub outline: bool,
    pub hover_outline: bool,
    pub show_fragments: bool,
    pub isolate: bool,
    pub toggled_only: bool,
    #[serde(
        default,
        deserialize_with = "crate::render::wire::deserialize_scene_selections"
    )]
    pub selected_ids: Vec<u64>,
    #[serde(default)]
    pub selected_3d_mode: MovieSelectedLabel3dMode,
    #[serde(default)]
    pub all_3d_mode: MovieSelectedLabel3dMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_3d_color: Option<[u8; 3]>,
    pub shade_selected_3d: bool,
    #[serde(default)]
    pub shade_all_3d: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MovieSelectedLabel3dMode {
    #[default]
    None,
    Filled,
    SurfaceEdge,
    SurfaceInner,
}

fn default_depth_scale() -> f32 {
    1.0
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MovieCamera {
    /// Normalized xyzw quaternion.
    pub orientation: [f32; 4],
    /// Level-zero voxel coordinates, shared with the orthogonal panes.
    pub focus_xyz: [f64; 3],
    pub zoom: f32,
    #[serde(default)]
    pub projection: MovieProjection,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MovieProjection {
    #[default]
    Orthographic,
    Perspective,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MovieChannelState {
    pub dataset_id: String,
    /// Stable source layer key. The primary image uses `image`.
    pub layer_key: String,
    /// The NGFF channel name is the preferred identity across channel reordering.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_name: Option<String>,
    /// Used only when the source has no unique channel name.
    pub source_index_fallback: u32,
    pub enabled: bool,
    /// Whether this selected channel participates in volume rendering. Slice views use
    /// `enabled`; keeping this separate lets users simplify 3D without hiding the channel in 2D.
    #[serde(default = "default_true")]
    pub volume_enabled: bool,
    pub color: [f32; 3],
    pub window: [f32; 2],
    pub opacity: f32,
    #[serde(default)]
    pub inverted: bool,
    #[serde(default)]
    pub rendering_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isosurface_value: Option<f32>,
}

const fn default_true() -> bool {
    true
}

impl MovieChannelState {
    /// Stable string used by property tracks. Names survive channel reordering; the numeric
    /// fallback keeps unnamed acquisition channels addressable.
    pub fn stable_key(&self) -> String {
        format!(
            "{}\u{1f}{}\u{1f}{}\u{1f}{}",
            self.dataset_id,
            self.layer_key,
            self.channel_name.as_deref().unwrap_or(""),
            self.source_index_fallback
        )
    }

    pub fn same_source(&self, other: &Self) -> bool {
        self.dataset_id == other.dataset_id
            && self.layer_key == other.layer_key
            && match (&self.channel_name, &other.channel_name) {
                (Some(left), Some(right)) => left == right,
                _ => self.source_index_fallback == other.source_index_fallback,
            }
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MovieLayerState {
    /// Stable NGFF path, table name, annotation ID, or configured image-layer key.
    pub stable_key: String,
    pub kind: MovieLayerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh_style: Option<MovieMeshStyle>,
    /// Configured dataset name for image layers. Paths never enter the movie contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_dataset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_revision: Option<String>,
    pub visible: bool,
    pub opacity: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter_revision: Option<String>,
}

/// Display-only state keyed to one logical physical mesh; geometry remains in its source document.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MovieMeshStyle {
    pub color_srgb: [u8; 3],
    pub color_override_srgb: Option<[u8; 3]>,
    pub wireframe: bool,
    pub smooth_shading: bool,
    pub two_sided: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MovieLayerKind {
    Image,
    Label,
    Object,
    Measurement,
    Tracking,
    Annotation,
    Mesh,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MovieOverlayState {
    #[serde(default)]
    pub scale_bar: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_unit: Option<String>,
    #[serde(default)]
    pub timestamp: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Independently editable tracks. The storyboard can initially generate these from captured
/// scenes while a future advanced editor may expose them directly.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MovieTrack {
    CameraOrientation {
        keyframes: Vec<QuaternionKeyframe>,
    },
    CameraFocus {
        keyframes: Vec<Vec3Keyframe>,
    },
    CameraZoom {
        keyframes: Vec<ScalarKeyframe>,
    },
    Timepoint {
        keyframes: Vec<U32Keyframe>,
    },
    SlicePosition {
        axis: u8,
        keyframes: Vec<ScalarKeyframe>,
    },
    DepthScale {
        keyframes: Vec<ScalarKeyframe>,
    },
    ChannelEnabled {
        channel_key: String,
        keyframes: Vec<BoolKeyframe>,
    },
    ChannelColor {
        channel_key: String,
        keyframes: Vec<Vec3fKeyframe>,
    },
    ChannelWindow {
        channel_key: String,
        keyframes: Vec<Vec2Keyframe>,
    },
    ChannelOpacity {
        channel_key: String,
        keyframes: Vec<ScalarKeyframe>,
    },
    ChannelInverted {
        channel_key: String,
        keyframes: Vec<BoolKeyframe>,
    },
    LayerOpacity {
        layer_key: String,
        keyframes: Vec<ScalarKeyframe>,
    },
    LayerVisibility {
        layer_key: String,
        keyframes: Vec<BoolKeyframe>,
    },
}

macro_rules! movie_keyframe {
    ($name:ident, $value:ty) => {
        #[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        pub struct $name {
            pub at_seconds: f64,
            pub value: $value,
            #[serde(default)]
            pub easing_to_next: MovieEasing,
        }
    };
}

movie_keyframe!(QuaternionKeyframe, [f32; 4]);
movie_keyframe!(Vec3Keyframe, [f64; 3]);
movie_keyframe!(Vec3fKeyframe, [f32; 3]);
movie_keyframe!(Vec2Keyframe, [f32; 2]);
movie_keyframe!(ScalarKeyframe, f32);
movie_keyframe!(U32Keyframe, u32);
movie_keyframe!(BoolKeyframe, bool);

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MovieRenderJobPayload {
    pub project_id: String,
    pub project_revision: u64,
    #[serde(default = "default_movie_filename")]
    pub filename: String,
    pub settings: MovieRenderSettings,
    /// Server-hydrated immutable project. Clients identify a revision; they cannot replace its
    /// contents in a submitted job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub project: Option<MovieProject>,
}

fn default_movie_filename() -> String {
    "movie.mp4".into()
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MovieRenderSettings {
    pub width: u32,
    pub height: u32,
    pub frames_per_second: u32,
    #[serde(default)]
    pub format: MovieOutputFormat,
    #[serde(default)]
    pub quality: MovieRenderQuality,
    #[serde(default)]
    pub include_manifest: bool,
}

impl Default for MovieRenderSettings {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            frames_per_second: 30,
            format: MovieOutputFormat::Mp4H264,
            quality: MovieRenderQuality::Final,
            include_manifest: true,
        }
    }
}

impl MovieRenderSettings {
    /// ROZT samples fixed-rate output over `[0, duration)`. A final keyframe describes the target
    /// approached by the last transition; add a Hold segment when it must remain on screen.
    pub fn frame_count(&self, duration_seconds: f64) -> u64 {
        if !duration_seconds.is_finite() || duration_seconds <= 0.0 {
            return 1;
        }
        (duration_seconds * f64::from(self.frames_per_second.max(1)))
            .round()
            .max(1.0) as u64
    }

    pub fn frame_time(&self, frame_index: u64, duration_seconds: f64) -> f64 {
        let count = self.frame_count(duration_seconds);
        let index = frame_index.min(count.saturating_sub(1));
        index as f64 / f64::from(self.frames_per_second.max(1))
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MovieOutputFormat {
    #[default]
    Mp4H264,
    WebmVp9,
    PngSequence,
    TiffSequence,
    RoztFrames,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MovieRenderQuality {
    Preview,
    #[default]
    Final,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MovieValidationError {
    UnsupportedSchema(u32),
    EmptyDataset,
    InvalidDuration,
    InvalidId(String),
    NoKeyframes,
    InvalidKeyframeTime(String),
    UnorderedKeyframes,
    KeyframeAfterEnd(String),
    InvalidCamera(String),
    InvalidScene(String),
    InvalidTrack(String),
    InconsistentImageLayers(String),
    InvalidRenderSize,
}

impl std::fmt::Display for MovieValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedSchema(version) => write!(f, "unsupported movie schema {version}"),
            Self::EmptyDataset => f.write_str("movie has no dataset"),
            Self::InvalidDuration => f.write_str("movie duration must be finite and positive"),
            Self::InvalidId(id) => write!(f, "movie identifier {id:?} is invalid"),
            Self::NoKeyframes => f.write_str("movie has no scene keyframes"),
            Self::InvalidKeyframeTime(id) => write!(f, "keyframe {id} has an invalid time"),
            Self::UnorderedKeyframes => f.write_str("scene keyframes must be ordered by time"),
            Self::KeyframeAfterEnd(id) => write!(f, "keyframe {id} lies after the movie end"),
            Self::InvalidCamera(id) => write!(f, "keyframe {id} has an invalid camera"),
            Self::InvalidScene(id) => write!(f, "keyframe {id} has invalid display state"),
            Self::InvalidTrack(kind) => write!(f, "movie {kind} track is invalid"),
            Self::InconsistentImageLayers(id) => {
                write!(f, "keyframe {id} refers to a different image layer stack")
            }
            Self::InvalidRenderSize => {
                f.write_str("movie render dimensions and frame rate must be positive")
            }
        }
    }
}

impl std::error::Error for MovieValidationError {}

impl MovieProject {
    pub fn validate(&self) -> Result<(), MovieValidationError> {
        if self.schema_version != MOVIE_SCHEMA_VERSION {
            return Err(MovieValidationError::UnsupportedSchema(self.schema_version));
        }
        if self.dataset_id.trim().is_empty() {
            return Err(MovieValidationError::EmptyDataset);
        }
        if !safe_id(&self.id) {
            return Err(MovieValidationError::InvalidId(self.id.clone()));
        }
        if !self.duration_seconds.is_finite() || self.duration_seconds <= 0.0 {
            return Err(MovieValidationError::InvalidDuration);
        }
        if self.default_render.width == 0
            || self.default_render.height == 0
            || self.default_render.frames_per_second == 0
            || self.default_render.width > 8192
            || self.default_render.height > 8192
            || u64::from(self.default_render.width) * u64::from(self.default_render.height)
                > 32 * 1024 * 1024
        {
            return Err(MovieValidationError::InvalidRenderSize);
        }
        if self.scene_keyframes.is_empty() {
            return Err(MovieValidationError::NoKeyframes);
        }
        let mut previous = -1.0;
        let expected_images = image_layer_sources(&self.scene_keyframes[0].scene);
        for keyframe in &self.scene_keyframes {
            if !safe_id(&keyframe.id) {
                return Err(MovieValidationError::InvalidId(keyframe.id.clone()));
            }
            if !keyframe.at_seconds.is_finite() || keyframe.at_seconds < 0.0 {
                return Err(MovieValidationError::InvalidKeyframeTime(
                    keyframe.id.clone(),
                ));
            }
            if keyframe.at_seconds < previous {
                return Err(MovieValidationError::UnorderedKeyframes);
            }
            if keyframe.at_seconds > self.duration_seconds {
                return Err(MovieValidationError::KeyframeAfterEnd(keyframe.id.clone()));
            }
            let camera = &keyframe.scene.camera;
            let quaternion_norm = camera.orientation.iter().map(|v| v * v).sum::<f32>();
            if !camera.zoom.is_finite()
                || camera.zoom <= 0.0
                || !quaternion_norm.is_finite()
                || quaternion_norm < 1e-12
                || camera.focus_xyz.iter().any(|value| !value.is_finite())
            {
                return Err(MovieValidationError::InvalidCamera(keyframe.id.clone()));
            }
            if !valid_scene(&keyframe.scene) {
                return Err(MovieValidationError::InvalidScene(keyframe.id.clone()));
            }
            if image_layer_sources(&keyframe.scene) != expected_images {
                return Err(MovieValidationError::InconsistentImageLayers(
                    keyframe.id.clone(),
                ));
            }
            previous = keyframe.at_seconds;
        }
        for track in &self.tracks {
            validate_track(track, self.duration_seconds)?;
        }
        Ok(())
    }

    /// Resolve an immutable movie state at timeline time. Categorical values use hold semantics;
    /// numeric display state follows the segment easing. Independent tracks override storyboard
    /// values after the complete scene has been resolved.
    pub fn evaluate(&self, at_seconds: f64) -> Result<SceneSnapshot, MovieValidationError> {
        self.validate()?;
        let time = if at_seconds.is_finite() {
            at_seconds.clamp(0.0, self.duration_seconds)
        } else {
            0.0
        };
        let upper = self
            .scene_keyframes
            .partition_point(|keyframe| keyframe.at_seconds <= time);
        let mut scene = if upper == 0 {
            self.scene_keyframes[0].scene.clone()
        } else if upper == self.scene_keyframes.len() {
            self.scene_keyframes[upper - 1].scene.clone()
        } else {
            let from = &self.scene_keyframes[upper - 1];
            let to = &self.scene_keyframes[upper];
            let span = to.at_seconds - from.at_seconds;
            let fraction = if span <= f64::EPSILON {
                1.0
            } else {
                ((time - from.at_seconds) / span).clamp(0.0, 1.0)
            };
            interpolate_scene(&from.scene, &to.scene, ease(fraction, from.easing_to_next))
        };
        for track in &self.tracks {
            apply_track(track, time, &mut scene);
        }
        for overlay in &mut scene.object_overlays {
            if overlay.t.is_some() {
                overlay.t = Some(scene.timepoint);
            }
            if let Some(layer) = scene
                .layers
                .iter()
                .find(|layer| layer.stable_key == format!("object:{}", overlay.name))
            {
                overlay.opacity = layer.opacity;
            }
        }
        Ok(scene)
    }

    pub fn evaluate_frame(&self, frame_index: u64) -> Result<SceneSnapshot, MovieValidationError> {
        self.evaluate_output_frame(frame_index, &self.default_render)
    }

    pub fn evaluate_output_frame(
        &self,
        frame_index: u64,
        settings: &MovieRenderSettings,
    ) -> Result<SceneSnapshot, MovieValidationError> {
        self.evaluate(settings.frame_time(frame_index, self.duration_seconds))
    }
}

fn safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn image_layer_sources(scene: &SceneSnapshot) -> Vec<(&str, &str)> {
    scene
        .layers
        .iter()
        .filter(|layer| layer.kind == MovieLayerKind::Image)
        .map(|layer| {
            (
                layer.source_dataset.as_deref().unwrap_or_default(),
                layer.source_revision.as_deref().unwrap_or_default(),
            )
        })
        .collect()
}

fn valid_scene(scene: &SceneSnapshot) -> bool {
    use std::collections::HashSet;
    let mut channel_ids = HashSet::new();
    let channels_valid = scene.channels.iter().all(|channel| {
        !channel.dataset_id.is_empty()
            && !channel.layer_key.is_empty()
            && channel_ids.insert(channel.stable_key())
            && channel.color.iter().all(|value| value.is_finite())
            && channel.window.iter().all(|value| value.is_finite())
            && channel.window[0] <= channel.window[1]
            && channel.opacity.is_finite()
            && (0.0..=1.0).contains(&channel.opacity)
    });
    let mut layer_ids = HashSet::new();
    channels_valid
        && scene.layers.iter().all(|layer| {
            !layer.stable_key.is_empty()
                && layer_ids.insert(layer.stable_key.as_str())
                && layer.opacity.is_finite()
                && (0.0..=1.0).contains(&layer.opacity)
        })
        && scene.slices_xyz.iter().all(|value| value.is_finite())
        && scene.depth_scale.is_finite()
        && scene.depth_scale > 0.0
}

fn valid_keyframe_times<T>(keyframes: &[T], duration: f64, at: impl Fn(&T) -> f64) -> bool {
    !keyframes.is_empty()
        && keyframes.iter().all(|value| {
            let time = at(value);
            time.is_finite() && time >= 0.0 && time <= duration
        })
        && keyframes
            .windows(2)
            .all(|pair| at(&pair[0]) <= at(&pair[1]))
}

fn validate_track(track: &MovieTrack, duration: f64) -> Result<(), MovieValidationError> {
    let (kind, valid) = match track {
        MovieTrack::CameraOrientation { keyframes } => (
            "camera orientation",
            valid_keyframe_times(keyframes, duration, |value| value.at_seconds)
                && keyframes.iter().all(|value| {
                    let norm = value.value.iter().map(|part| part * part).sum::<f32>();
                    norm.is_finite() && norm > 1e-12
                }),
        ),
        MovieTrack::CameraFocus { keyframes } => (
            "camera focus",
            valid_keyframe_times(keyframes, duration, |value| value.at_seconds)
                && keyframes
                    .iter()
                    .all(|value| value.value.iter().all(|part| part.is_finite())),
        ),
        MovieTrack::CameraZoom { keyframes } => (
            "camera zoom",
            valid_keyframe_times(keyframes, duration, |value| value.at_seconds)
                && keyframes
                    .iter()
                    .all(|value| value.value.is_finite() && value.value > 0.0),
        ),
        MovieTrack::Timepoint { keyframes } => (
            "timepoint",
            valid_keyframe_times(keyframes, duration, |value| value.at_seconds),
        ),
        MovieTrack::SlicePosition { axis, keyframes } => (
            "slice position",
            *axis < 3
                && valid_keyframe_times(keyframes, duration, |value| value.at_seconds)
                && keyframes.iter().all(|value| value.value.is_finite()),
        ),
        MovieTrack::DepthScale { keyframes } => (
            "depth scale",
            valid_keyframe_times(keyframes, duration, |value| value.at_seconds)
                && keyframes
                    .iter()
                    .all(|value| value.value.is_finite() && value.value > 0.0),
        ),
        MovieTrack::ChannelEnabled { keyframes, .. }
        | MovieTrack::ChannelInverted { keyframes, .. } => (
            "channel categorical state",
            valid_keyframe_times(keyframes, duration, |value| value.at_seconds),
        ),
        MovieTrack::ChannelColor { keyframes, .. } => (
            "channel color",
            valid_keyframe_times(keyframes, duration, |value| value.at_seconds)
                && keyframes.iter().all(|value| {
                    value
                        .value
                        .iter()
                        .all(|part| part.is_finite() && (0.0..=1.0).contains(part))
                }),
        ),
        MovieTrack::ChannelWindow { keyframes, .. } => (
            "channel window",
            valid_keyframe_times(keyframes, duration, |value| value.at_seconds)
                && keyframes.iter().all(|value| {
                    value.value.iter().all(|part| part.is_finite())
                        && value.value[0] <= value.value[1]
                }),
        ),
        MovieTrack::ChannelOpacity { keyframes, .. }
        | MovieTrack::LayerOpacity { keyframes, .. } => (
            "opacity",
            valid_keyframe_times(keyframes, duration, |value| value.at_seconds)
                && keyframes
                    .iter()
                    .all(|value| value.value.is_finite() && (0.0..=1.0).contains(&value.value)),
        ),
        MovieTrack::LayerVisibility { keyframes, .. } => (
            "visibility",
            valid_keyframe_times(keyframes, duration, |value| value.at_seconds),
        ),
    };
    valid
        .then_some(())
        .ok_or_else(|| MovieValidationError::InvalidTrack(kind.into()))
}

fn interpolate_scene(from: &SceneSnapshot, to: &SceneSnapshot, amount: f64) -> SceneSnapshot {
    let mut scene = from.clone();
    scene.camera.orientation = quaternion_slerp(
        from.camera.orientation,
        to.camera.orientation,
        amount as f32,
    );
    scene.camera.focus_xyz = mix_f64_3(from.camera.focus_xyz, to.camera.focus_xyz, amount);
    scene.camera.zoom = log_mix(from.camera.zoom, to.camera.zoom, amount as f32);
    scene.timepoint = mix_u32(from.timepoint, to.timepoint, amount);
    scene.slices_xyz = mix_f64_3(from.slices_xyz, to.slices_xyz, amount);
    scene.depth_scale = mix_f32(from.depth_scale, to.depth_scale, amount as f32);
    for channel in &mut scene.channels {
        if let Some(target) = to
            .channels
            .iter()
            .find(|target| target.same_source(channel))
        {
            channel.window = mix_f32_2(channel.window, target.window, amount as f32);
            channel.opacity = mix_f32(channel.opacity, target.opacity, amount as f32);
            channel.color = mix_color(channel.color, target.color, amount as f32);
        }
    }
    for layer in &mut scene.layers {
        if let Some(target) = to
            .layers
            .iter()
            .find(|target| target.stable_key == layer.stable_key)
        {
            layer.opacity = mix_f32(layer.opacity, target.opacity, amount as f32);
        }
    }
    if amount >= 1.0 {
        // Apply categorical state and additions/removals only on arrival at the target scene.
        scene = to.clone();
    }
    scene
}

fn ease(value: f64, easing: MovieEasing) -> f64 {
    match easing {
        MovieEasing::Linear => value,
        MovieEasing::Smooth => value * value * (3.0 - 2.0 * value),
        MovieEasing::Hold => f64::from(value >= 1.0),
    }
}

fn apply_track(track: &MovieTrack, time: f64, scene: &mut SceneSnapshot) {
    match track {
        MovieTrack::CameraOrientation { keyframes } => {
            if let Some(value) = evaluate_quaternion_track(keyframes, time) {
                scene.camera.orientation = value;
            }
        }
        MovieTrack::CameraFocus { keyframes } => {
            if let Some(value) = evaluate_vec3_track(keyframes, time) {
                scene.camera.focus_xyz = value;
            }
        }
        MovieTrack::CameraZoom { keyframes } => {
            if let Some(value) = evaluate_scalar_track(keyframes, time, true) {
                scene.camera.zoom = value;
            }
        }
        MovieTrack::Timepoint { keyframes } => {
            if let Some(value) = evaluate_u32_track(keyframes, time) {
                scene.timepoint = value;
            }
        }
        MovieTrack::SlicePosition { axis, keyframes } => {
            if let Some(value) = evaluate_scalar_track(keyframes, time, false) {
                scene.slices_xyz[*axis as usize] = f64::from(value);
                scene.camera.focus_xyz[*axis as usize] = f64::from(value);
            }
        }
        MovieTrack::DepthScale { keyframes } => {
            if let Some(value) = evaluate_scalar_track(keyframes, time, true) {
                scene.depth_scale = value;
            }
        }
        MovieTrack::ChannelEnabled {
            channel_key,
            keyframes,
        } => {
            if let (Some(channel), Some(value)) = (
                scene
                    .channels
                    .iter_mut()
                    .find(|value| value.stable_key() == *channel_key),
                evaluate_bool_track(keyframes, time),
            ) {
                channel.enabled = value;
            }
        }
        MovieTrack::ChannelColor {
            channel_key,
            keyframes,
        } => {
            if let (Some(channel), Some(value)) = (
                scene
                    .channels
                    .iter_mut()
                    .find(|value| value.stable_key() == *channel_key),
                evaluate_vec3f_track(keyframes, time, true),
            ) {
                channel.color = value;
            }
        }
        MovieTrack::ChannelWindow {
            channel_key,
            keyframes,
        } => {
            if let (Some(channel), Some(value)) = (
                scene
                    .channels
                    .iter_mut()
                    .find(|value| value.stable_key() == *channel_key),
                evaluate_vec2_track(keyframes, time),
            ) {
                channel.window = value;
            }
        }
        MovieTrack::ChannelOpacity {
            channel_key,
            keyframes,
        } => {
            if let (Some(channel), Some(value)) = (
                scene
                    .channels
                    .iter_mut()
                    .find(|value| value.stable_key() == *channel_key),
                evaluate_scalar_track(keyframes, time, false),
            ) {
                channel.opacity = value;
            }
        }
        MovieTrack::ChannelInverted {
            channel_key,
            keyframes,
        } => {
            if let (Some(channel), Some(value)) = (
                scene
                    .channels
                    .iter_mut()
                    .find(|value| value.stable_key() == *channel_key),
                evaluate_bool_track(keyframes, time),
            ) {
                channel.inverted = value;
            }
        }
        MovieTrack::LayerOpacity {
            layer_key,
            keyframes,
        } => {
            if let (Some(layer), Some(value)) = (
                scene
                    .layers
                    .iter_mut()
                    .find(|value| &value.stable_key == layer_key),
                evaluate_scalar_track(keyframes, time, false),
            ) {
                layer.opacity = value;
            }
        }
        MovieTrack::LayerVisibility {
            layer_key,
            keyframes,
        } => {
            if let (Some(layer), Some(value)) = (
                scene
                    .layers
                    .iter_mut()
                    .find(|value| &value.stable_key == layer_key),
                evaluate_bool_track(keyframes, time),
            ) {
                layer.visible = value;
            }
        }
    }
}

fn segment<T>(keyframes: &[T], time: f64, at: impl Fn(&T) -> f64) -> Option<(&T, &T, f64)> {
    let first = keyframes.first()?;
    let upper = keyframes.partition_point(|keyframe| at(keyframe) <= time);
    if upper == 0 {
        return Some((first, first, 0.0));
    }
    if upper == keyframes.len() {
        let last = &keyframes[upper - 1];
        return Some((last, last, 0.0));
    }
    let from = &keyframes[upper - 1];
    let to = &keyframes[upper];
    let span = at(to) - at(from);
    let fraction = if span <= f64::EPSILON {
        1.0
    } else {
        ((time - at(from)) / span).clamp(0.0, 1.0)
    };
    Some((from, to, fraction))
}

fn evaluate_quaternion_track(keyframes: &[QuaternionKeyframe], time: f64) -> Option<[f32; 4]> {
    let (from, to, amount) = segment(keyframes, time, |keyframe| keyframe.at_seconds)?;
    Some(quaternion_slerp(
        from.value,
        to.value,
        ease(amount, from.easing_to_next) as f32,
    ))
}

fn evaluate_vec3_track(keyframes: &[Vec3Keyframe], time: f64) -> Option<[f64; 3]> {
    let (from, to, amount) = segment(keyframes, time, |keyframe| keyframe.at_seconds)?;
    Some(mix_f64_3(
        from.value,
        to.value,
        ease(amount, from.easing_to_next),
    ))
}

fn evaluate_vec2_track(keyframes: &[Vec2Keyframe], time: f64) -> Option<[f32; 2]> {
    let (from, to, amount) = segment(keyframes, time, |keyframe| keyframe.at_seconds)?;
    Some(mix_f32_2(
        from.value,
        to.value,
        ease(amount, from.easing_to_next) as f32,
    ))
}

fn evaluate_vec3f_track(
    keyframes: &[Vec3fKeyframe],
    time: f64,
    perceptual_color: bool,
) -> Option<[f32; 3]> {
    let (from, to, amount) = segment(keyframes, time, |keyframe| keyframe.at_seconds)?;
    let amount = ease(amount, from.easing_to_next) as f32;
    Some(if perceptual_color {
        mix_color(from.value, to.value, amount)
    } else {
        mix_f32_3(from.value, to.value, amount)
    })
}

fn evaluate_scalar_track(
    keyframes: &[ScalarKeyframe],
    time: f64,
    logarithmic: bool,
) -> Option<f32> {
    let (from, to, amount) = segment(keyframes, time, |keyframe| keyframe.at_seconds)?;
    let amount = ease(amount, from.easing_to_next) as f32;
    Some(if logarithmic {
        log_mix(from.value, to.value, amount)
    } else {
        mix_f32(from.value, to.value, amount)
    })
}

fn evaluate_u32_track(keyframes: &[U32Keyframe], time: f64) -> Option<u32> {
    let (from, to, amount) = segment(keyframes, time, |keyframe| keyframe.at_seconds)?;
    Some(mix_u32(
        from.value,
        to.value,
        ease(amount, from.easing_to_next),
    ))
}

fn evaluate_bool_track(keyframes: &[BoolKeyframe], time: f64) -> Option<bool> {
    let (from, to, amount) = segment(keyframes, time, |keyframe| keyframe.at_seconds)?;
    Some(if ease(amount, from.easing_to_next) >= 1.0 {
        to.value
    } else {
        from.value
    })
}

fn mix_f32(from: f32, to: f32, amount: f32) -> f32 {
    from + (to - from) * amount
}

fn mix_f32_2(from: [f32; 2], to: [f32; 2], amount: f32) -> [f32; 2] {
    [
        mix_f32(from[0], to[0], amount),
        mix_f32(from[1], to[1], amount),
    ]
}

fn mix_f32_3(from: [f32; 3], to: [f32; 3], amount: f32) -> [f32; 3] {
    [
        mix_f32(from[0], to[0], amount),
        mix_f32(from[1], to[1], amount),
        mix_f32(from[2], to[2], amount),
    ]
}

fn mix_color(from: [f32; 3], to: [f32; 3], amount: f32) -> [f32; 3] {
    let from = srgb_to_oklab(from);
    let to = srgb_to_oklab(to);
    oklab_to_srgb(mix_f32_3(from, to, amount)).map(|value| value.clamp(0.0, 1.0))
}

fn srgb_to_oklab(value: [f32; 3]) -> [f32; 3] {
    let linear = value.map(|value| {
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    });
    let l = 0.412_221_46 * linear[0] + 0.536_332_55 * linear[1] + 0.051_445_995 * linear[2];
    let m = 0.211_903_5 * linear[0] + 0.680_699_5 * linear[1] + 0.107_396_96 * linear[2];
    let s = 0.088_302_46 * linear[0] + 0.281_718_85 * linear[1] + 0.629_978_7 * linear[2];
    let [l, m, s] = [l.cbrt(), m.cbrt(), s.cbrt()];
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

fn oklab_to_srgb(value: [f32; 3]) -> [f32; 3] {
    let l = (value[0] + 0.396_337_78 * value[1] + 0.215_803_76 * value[2]).powi(3);
    let m = (value[0] - 0.105_561_346 * value[1] - 0.063_854_17 * value[2]).powi(3);
    let s = (value[0] - 0.089_484_18 * value[1] - 1.291_485_5 * value[2]).powi(3);
    let linear = [
        4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
        -1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s,
        -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
    ];
    linear.map(|value| {
        if value <= 0.003_130_8 {
            12.92 * value
        } else {
            1.055 * value.powf(1.0 / 2.4) - 0.055
        }
    })
}

fn mix_f64_3(from: [f64; 3], to: [f64; 3], amount: f64) -> [f64; 3] {
    [
        from[0] + (to[0] - from[0]) * amount,
        from[1] + (to[1] - from[1]) * amount,
        from[2] + (to[2] - from[2]) * amount,
    ]
}

fn mix_u32(from: u32, to: u32, amount: f64) -> u32 {
    (f64::from(from) + (f64::from(to) - f64::from(from)) * amount)
        .round()
        .clamp(0.0, f64::from(u32::MAX)) as u32
}

fn log_mix(from: f32, to: f32, amount: f32) -> f32 {
    if from > 0.0 && to > 0.0 {
        (from.ln() + (to.ln() - from.ln()) * amount).exp()
    } else {
        mix_f32(from, to, amount)
    }
}

fn quaternion_slerp(mut from: [f32; 4], mut to: [f32; 4], amount: f32) -> [f32; 4] {
    from = normalize_quaternion(from);
    to = normalize_quaternion(to);
    let mut dot = from.iter().zip(to).map(|(a, b)| a * b).sum::<f32>();
    if dot < 0.0 {
        to = to.map(|value| -value);
        dot = -dot;
    }
    if dot > 0.9995 {
        return normalize_quaternion([
            mix_f32(from[0], to[0], amount),
            mix_f32(from[1], to[1], amount),
            mix_f32(from[2], to[2], amount),
            mix_f32(from[3], to[3], amount),
        ]);
    }
    let theta = dot.clamp(-1.0, 1.0).acos();
    let sin_theta = theta.sin();
    let from_weight = ((1.0 - amount) * theta).sin() / sin_theta;
    let to_weight = (amount * theta).sin() / sin_theta;
    normalize_quaternion([
        from[0] * from_weight + to[0] * to_weight,
        from[1] * from_weight + to[1] * to_weight,
        from[2] * from_weight + to[2] * to_weight,
        from[3] * from_weight + to[3] * to_weight,
    ])
}

fn normalize_quaternion(value: [f32; 4]) -> [f32; 4] {
    let length = value.iter().map(|value| value * value).sum::<f32>().sqrt();
    if length <= f32::EPSILON || !length.is_finite() {
        [0.0, 0.0, 0.0, 1.0]
    } else {
        value.map(|value| value / length)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(zoom: f32, timepoint: u32, orientation: [f32; 4]) -> SceneSnapshot {
        SceneSnapshot {
            camera: MovieCamera {
                orientation,
                focus_xyz: [0.0, 0.0, 0.0],
                zoom,
                projection: MovieProjection::Orthographic,
            },
            timepoint,
            channels: Vec::new(),
            layers: Vec::new(),
            label_styles: Vec::new(),
            object_overlays: Vec::new(),
            slices_xyz: [0.0; 3],
            depth_scale: 1.0,
            overlays: MovieOverlayState::default(),
        }
    }

    fn project() -> MovieProject {
        MovieProject {
            id: "movie-1".into(),
            name: "Turntable".into(),
            owner: "guest".into(),
            schema_version: MOVIE_SCHEMA_VERSION,
            revision: 1,
            dataset_id: "cells".into(),
            dataset_revision: "sha256:abc".into(),
            duration_seconds: 2.0,
            scene_keyframes: vec![
                MovieSceneKeyframe {
                    id: "start".into(),
                    at_seconds: 0.0,
                    easing_to_next: MovieEasing::Linear,
                    scene: scene(1.0, 0, [0.0, 0.0, 0.0, 1.0]),
                },
                MovieSceneKeyframe {
                    id: "end".into(),
                    at_seconds: 2.0,
                    easing_to_next: MovieEasing::Smooth,
                    scene: scene(4.0, 10, [0.0, 0.0, 1.0, 0.0]),
                },
            ],
            tracks: Vec::new(),
            default_render: MovieRenderSettings::default(),
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    #[test]
    fn scene_evaluation_uses_slerp_log_zoom_and_snapped_time() {
        let middle = project().evaluate(1.0).unwrap();
        assert!((middle.camera.zoom - 2.0).abs() < 1e-5);
        assert_eq!(middle.timepoint, 5);
        let norm = middle
            .camera
            .orientation
            .iter()
            .map(|value| value * value)
            .sum::<f32>();
        assert!((norm - 1.0).abs() < 1e-5);
        assert!((middle.camera.orientation[2].abs() - 2.0_f32.sqrt().recip()).abs() < 1e-5);
    }

    #[test]
    fn typed_track_overrides_storyboard_state() {
        let mut movie = project();
        movie.tracks.push(MovieTrack::CameraZoom {
            keyframes: vec![
                ScalarKeyframe {
                    at_seconds: 0.0,
                    value: 2.0,
                    easing_to_next: MovieEasing::Linear,
                },
                ScalarKeyframe {
                    at_seconds: 2.0,
                    value: 8.0,
                    easing_to_next: MovieEasing::Linear,
                },
            ],
        });
        assert!((movie.evaluate(1.0).unwrap().camera.zoom - 4.0).abs() < 1e-5);
    }

    #[test]
    fn named_channel_identity_survives_reordering() {
        let channel = |name: Option<&str>, index| MovieChannelState {
            dataset_id: "cells".into(),
            layer_key: "image:cells".into(),
            channel_name: name.map(str::to_owned),
            source_index_fallback: index,
            enabled: true,
            volume_enabled: true,
            color: [1.0; 3],
            window: [0.0, 1.0],
            opacity: 1.0,
            inverted: false,
            rendering_mode: "composite".into(),
            isosurface_value: None,
        };
        assert!(channel(Some("DAPI"), 0).same_source(&channel(Some("DAPI"), 3)));
        assert!(!channel(Some("DAPI"), 0).same_source(&channel(Some("GFP"), 0)));
        assert!(channel(None, 2).same_source(&channel(None, 2)));
    }

    #[test]
    fn serialization_rejects_misspelled_contract_fields() {
        let value = serde_json::to_value(project()).unwrap();
        let mut object = value.as_object().unwrap().clone();
        let duration = object.remove("durationSeconds").unwrap();
        object.insert("durationSecond".into(), duration);
        assert!(serde_json::from_value::<MovieProject>(object.into()).is_err());
    }

    #[test]
    fn output_frame_sampling_uses_the_requested_render_rate() {
        let movie = project();
        let settings = MovieRenderSettings {
            frames_per_second: 10,
            ..MovieRenderSettings::default()
        };
        let frame = movie.evaluate_output_frame(10, &settings).unwrap();
        assert!((frame.camera.zoom - 2.0).abs() < 1e-5);
        assert_eq!(frame.timepoint, 5);
    }

    #[test]
    fn invalid_property_tracks_are_rejected_before_evaluation() {
        let mut movie = project();
        movie.tracks.push(MovieTrack::DepthScale {
            keyframes: vec![ScalarKeyframe {
                at_seconds: 0.0,
                value: -1.0,
                easing_to_next: MovieEasing::Linear,
            }],
        });
        assert!(matches!(
            movie.validate(),
            Err(MovieValidationError::InvalidTrack(_))
        ));
    }
}
