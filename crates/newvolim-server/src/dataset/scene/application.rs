use crate::{
    dataset::imaging::apply_tile_recipe,
    render::{
        source_chunks::{
            AdmittedSourceBatch, AdmittedSourceBytes, ContentPlaneRead, SourceChunkError,
            SourceChunkService, WordsTiming,
        },
        validation::validate_render_extent,
    },
    scene_projection::scene_settings,
    server_services::scoped_blocking,
    session_store::SessionStore,
};
use newvolim_portable::{
    render::{
        demand::{demand_scene_plan_only, source_chunk_plan_only},
        error::PortableRenderFailureKind,
        model::NativePortableDrawRequest,
    },
    session::{DatasetLevelContent, LocalSession, NativeChunkScalar},
};
use newvolim_protocol::{
    encode_source_chunks_binary, RenderStreamRetireQuery, RenderView, SceneChunksRequest,
    ScenePlanParameters, SceneSettings, SourceChunkScalar, SourcePlaneChunksRequest,
};
use std::{path::PathBuf, time::Instant};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SceneErrorKind {
    Invalid,
    Conflict,
    Overloaded,
    Unrenderable,
    Internal,
    TaskFailed,
}

#[derive(Debug)]
pub(crate) struct SceneError {
    pub(crate) kind: SceneErrorKind,
    pub(crate) message: String,
}

impl SceneError {
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            kind: SceneErrorKind::Invalid,
            message: message.into(),
        }
    }

    fn task_failed(task: &'static str) -> Self {
        Self {
            kind: SceneErrorKind::TaskFailed,
            message: format!("{task} task failed"),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            kind: SceneErrorKind::Internal,
            message: message.into(),
        }
    }

    fn source(error: SourceChunkError) -> Self {
        let kind = match &error {
            SourceChunkError::Invalid(_) => SceneErrorKind::Invalid,
            SourceChunkError::Superseded => SceneErrorKind::Conflict,
            SourceChunkError::Overloaded(_) => SceneErrorKind::Overloaded,
            SourceChunkError::Internal(_) => SceneErrorKind::Internal,
        };
        Self {
            kind,
            message: error.message().to_owned(),
        }
    }
}

/// One validated content-addressed request: the dataset's canonical ID and root, its current
/// full source revision (keys the shared decoded cache) and content revision (keys URLs and
/// single-flight), and the array coordinates of the plane batch.
pub(crate) struct ContentSourceChunks {
    pub(crate) dataset_id: String,
    pub(crate) root: PathBuf,
    pub(crate) source_revision: String,
    pub(crate) content_revision: String,
    pub(crate) level: u32,
    pub(crate) channel: u32,
    pub(crate) timepoint: u32,
    pub(crate) plane: newvolim_protocol::OrthogonalPlane,
    pub(crate) cut: u32,
    pub(crate) list: newvolim_protocol::SourceContentChunkList,
    pub(crate) slab: Option<newvolim_protocol::SourceSlabRange>,
}

pub(crate) struct EncodedSourceChunks {
    pub(crate) body: AdmittedSourceBytes,
    pub(crate) source_ms: f64,
    pub(crate) encode_ms: f64,
    pub(crate) chunk_count: usize,
}

/// One `/chunks` reply and its server phase times (milliseconds): waiting for a blocking
/// thread, session lookup, admission, and reading/encoding the chunks.
pub(crate) struct EncodedSceneChunks {
    pub(crate) body: AdmittedSourceBytes,
    pub(crate) wait_ms: f64,
    pub(crate) session_ms: f64,
    pub(crate) admit_ms: f64,
    pub(crate) prepare_ms: f64,
    pub(crate) budget_ms: f64,
    pub(crate) read_ms: f64,
}

#[derive(Clone)]
pub(crate) struct SceneApplication {
    sessions: SessionStore,
    source_chunks: SourceChunkService,
}

impl SceneApplication {
    pub(crate) fn new(sessions: SessionStore, source_chunks: SourceChunkService) -> Self {
        Self {
            sessions,
            source_chunks,
        }
    }

    async fn run<T, F>(&self, task: &'static str, operation: F) -> Result<T, SceneError>
    where
        T: Send + 'static,
        F: FnOnce(SessionStore) -> Result<T, String> + Send + 'static,
    {
        let sessions = self.sessions.clone();
        scoped_blocking(move || operation(sessions))
            .await
            .map_err(|_| SceneError::task_failed(task))?
            .map_err(SceneError::invalid)
    }

    pub(crate) async fn settings(
        &self,
        dataset: String,
        root: PathBuf,
    ) -> Result<SceneSettings, SceneError> {
        self.run("session", move |sessions| {
            sessions
                .session_for(&dataset, &root)
                .map(|session| scene_settings(&session))
        })
        .await
    }

    pub(crate) async fn set_settings(
        &self,
        dataset: String,
        root: PathBuf,
        settings: SceneSettings,
    ) -> Result<SceneSettings, SceneError> {
        self.run("settings", move |sessions| {
            sessions.set_settings(&dataset, &root, settings)
        })
        .await
    }

    pub(crate) async fn scene_plan(
        &self,
        dataset: String,
        root: PathBuf,
        query: ScenePlanParameters,
    ) -> Result<newvolim_residency::ScenePlan, SceneError> {
        let (request, levels, excluded, isosurfaces) =
            scene_plan_request(&query).map_err(SceneError::invalid)?;
        let authorities = query.authorities.clone();
        let sessions = self.sessions.clone();
        let result = scoped_blocking(move || {
            let mut session = sessions.session_for(&dataset, &root)?;
            Self::prepare_session(&mut session, &query, &excluded, &isosurfaces, &authorities)?;
            demand_scene_plan_only(&session, request, levels.as_deref())
        })
        .await;
        match result {
            Err(_) => Err(SceneError::task_failed("plan")),
            Ok(Ok(plan)) => Ok(plan),
            Ok(Err(error)) => Err(SceneError {
                kind: if error.kind() == PortableRenderFailureKind::Unrenderable {
                    SceneErrorKind::Unrenderable
                } else {
                    SceneErrorKind::Invalid
                },
                message: error.to_string(),
            }),
        }
    }

    pub(crate) async fn source_plan(
        &self,
        dataset: String,
        root: PathBuf,
        query: ScenePlanParameters,
    ) -> Result<newvolim_residency::SourcePlan, SceneError> {
        let (request, levels, excluded, isosurfaces) =
            scene_plan_request(&query).map_err(SceneError::invalid)?;
        let levels = levels.ok_or_else(|| {
            SceneError::invalid("source-plan requires one explicit pyramid level per visible image")
        })?;
        let authorities = query.authorities.clone();
        self.run("source plan", move |sessions| {
            let mut session = sessions.session_for(&dataset, &root)?;
            Self::prepare_session(&mut session, &query, &excluded, &isosurfaces, &authorities)?;
            source_chunk_plan_only(&session, request, &levels)
        })
        .await
    }

    pub(crate) async fn scene_chunks(
        &self,
        dataset: String,
        root: PathBuf,
        request: SceneChunksRequest,
    ) -> Result<EncodedSceneChunks, SceneError> {
        let queued = Instant::now();
        let sessions = self.sessions.clone();
        let source_chunks = self.source_chunks.clone();
        let (batch, timing) = scoped_blocking(move || {
            let started = Instant::now();
            let mut timing = WordsTiming::default();
            let mut session = sessions
                .session_for(&dataset, &root)
                .map_err(SceneError::internal)?;
            let session_ms = started.elapsed().as_secs_f64() * 1_000.0;
            let batch = source_chunks
                .read_words(&mut session, &request, &mut timing)
                .map_err(SceneError::source)?;
            Ok::<_, SceneError>((batch, (started - queued, session_ms, timing)))
        })
        .await
        .map_err(|_| SceneError::task_failed("chunks"))??;
        let (wait, session_ms, words) = timing;
        Ok(EncodedSceneChunks {
            body: batch.into_body_bytes(),
            wait_ms: wait.as_secs_f64() * 1_000.0,
            session_ms,
            admit_ms: words.admit_ms,
            prepare_ms: words.prepare_ms,
            budget_ms: words.budget_ms,
            read_ms: words.read_ms,
        })
    }

    pub(crate) async fn source_chunks(
        &self,
        dataset: String,
        root: PathBuf,
        request: SourcePlaneChunksRequest,
    ) -> Result<EncodedSourceChunks, SceneError> {
        let started = Instant::now();
        let sessions = self.sessions.clone();
        let source_chunks = self.source_chunks.clone();
        let batch = scoped_blocking(move || {
            let mut session = sessions
                .session_for(&dataset, &root)
                .map_err(SceneError::internal)?;
            source_chunks
                .read_plane(&mut session, &request)
                .map_err(SceneError::source)
        })
        .await
        .map_err(|_| SceneError::task_failed("source chunks"))??;
        Self::encode_plane_batch(batch, started)
    }

    /// Content-addressed source chunks: resolved from the dataset root and level, independent of
    /// any session or layer. The caller has already proven `content_revision` current.
    pub(crate) async fn content_source_chunks(
        &self,
        query: ContentSourceChunks,
    ) -> Result<EncodedSourceChunks, SceneError> {
        let started = Instant::now();
        let pixels = self.sessions.pixels.clone();
        let source_chunks = self.source_chunks.clone();
        let batch = scoped_blocking(move || {
            let content = DatasetLevelContent::open(
                &query.root,
                query.level,
                query.timepoint,
                &query.source_revision,
            )
            .map_err(|error| SceneError::invalid(error.to_string()))?;
            source_chunks
                .read_content_plane(&ContentPlaneRead {
                    dataset_id: &query.dataset_id,
                    content_revision: &query.content_revision,
                    source: &content,
                    pixels: &pixels,
                    source_index: query.channel,
                    plane: query.plane,
                    cut: query.cut,
                    list: &query.list,
                    slab: query.slab,
                })
                .map_err(SceneError::source)
        })
        .await
        .map_err(|_| SceneError::task_failed("content source chunks"))??;
        Self::encode_plane_batch(batch, started)
    }

    /// The RZC1 reply for a plane batch; one encoder for the session and content routes keeps
    /// their bytes identical.
    fn encode_plane_batch(
        batch: AdmittedSourceBatch<(NativeChunkScalar, Vec<Vec<u8>>)>,
        started: Instant,
    ) -> Result<EncodedSourceChunks, SceneError> {
        let source_ms = started.elapsed().as_secs_f64() * 1_000.0;
        let encode_started = Instant::now();
        let scalar =
            SourceChunkScalar::try_from(batch.value.0 as u8).map_err(|message| SceneError {
                kind: SceneErrorKind::Internal,
                message,
            })?;
        let chunk_count = batch.value.1.len();
        let bytes =
            encode_source_chunks_binary(scalar, &batch.value.1).map_err(|message| SceneError {
                kind: SceneErrorKind::Internal,
                message,
            })?;
        Ok(EncodedSourceChunks {
            body: batch.into_bytes(bytes),
            source_ms,
            encode_ms: encode_started.elapsed().as_secs_f64() * 1_000.0,
            chunk_count,
        })
    }

    pub(crate) fn retire_source_stream(
        &self,
        query: RenderStreamRetireQuery,
    ) -> Result<(), SceneError> {
        self.source_chunks
            .retire_stream(
                query.render_client,
                query.render_stream,
                query.through_generation,
            )
            .map_err(|message| SceneError {
                kind: SceneErrorKind::Internal,
                message,
            })
    }

    fn prepare_session(
        session: &mut LocalSession,
        query: &ScenePlanParameters,
        excluded: &[(u64, u32)],
        isosurfaces: &[(u64, u32, f32)],
        authorities: &[newvolim_protocol::LayerSourceAuthority],
    ) -> Result<(), String> {
        if let Some(timepoint) = query.timepoint {
            session
                .set_timepoint(timepoint)
                .map_err(|error| error.to_string())?;
        }
        apply_tile_recipe(session, query.recipe.as_ref())?;
        apply_volume_overrides(session, excluded, isosurfaces)?;
        validate_plan_authorities(session, authorities)
    }
}

pub(crate) type ScenePlanParts = (
    NativePortableDrawRequest,
    Option<Vec<u32>>,
    Vec<(u64, u32)>,
    Vec<(u64, u32, f32)>,
);

pub(crate) fn validate_plan_authorities(
    session: &LocalSession,
    expected: &[newvolim_protocol::LayerSourceAuthority],
) -> Result<(), String> {
    let actual = session
        .layer_channels()
        .into_iter()
        .filter(|layer| layer.visible)
        .map(|layer| {
            Ok(newvolim_protocol::LayerSourceAuthority {
                layer_id: layer.layer_id,
                source: session
                    .source_identity(newvolim_scene::LayerId(layer.layer_id), session.timepoint())
                    .map_err(|error| error.to_string())?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    if actual == expected {
        Ok(())
    } else {
        Err("scene layer authority changed; refresh the dataset before planning".into())
    }
}

pub(crate) fn scene_plan_request(query: &ScenePlanParameters) -> Result<ScenePlanParts, String> {
    validate_render_extent(query.width, query.height, RenderView::Volume)?;
    let levels = query.levels.clone();
    let excluded_channels = query
        .excluded_channels
        .as_ref()
        .cloned()
        .unwrap_or_default();
    let isosurfaces = query.isosurfaces.as_ref().cloned().unwrap_or_default();
    if excluded_channels.len() > 1_024 {
        return Err("excludedChannels has more than 1024 entries".to_owned());
    }
    if isosurfaces.len() > 1_024 {
        return Err("isosurfaces has more than 1024 entries".to_owned());
    }
    if isosurfaces.iter().any(|(_, _, value)| !value.is_finite()) {
        return Err("isosurface values must be finite".to_owned());
    }
    Ok((
        NativePortableDrawRequest {
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: query.width,
            height: query.height,
            orbit_x: query.orbit_x,
            orbit_y: query.orbit_y,
            zoom: query.zoom,
            orientation: query.orientation,
            focus_xyz: query.focus_xyz,
        },
        levels,
        excluded_channels,
        isosurfaces,
    ))
}

pub(crate) fn apply_volume_overrides(
    session: &mut LocalSession,
    excluded: &[(u64, u32)],
    isosurfaces: &[(u64, u32, f32)],
) -> Result<(), String> {
    exclude_volume_channels(session, excluded)?;
    set_volume_isosurfaces(session, isosurfaces)
}

fn exclude_volume_channels(
    session: &mut LocalSession,
    excluded: &[(u64, u32)],
) -> Result<(), String> {
    for &(layer_id, source_index) in excluded {
        let layers = session.layer_channels();
        let layer = layers
            .iter()
            .find(|layer| layer.layer_id == layer_id)
            .ok_or_else(|| format!("volume exclusion refers to absent layer {layer_id}"))?;
        let (channel_index, channel) = layer
            .channels
            .iter()
            .enumerate()
            .find(|(_, channel)| channel.source_index == source_index)
            .ok_or_else(|| {
                format!(
                    "volume exclusion refers to absent channel {source_index} in layer {layer_id}"
                )
            })?;
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer_id),
                channel_index,
                newvolim_scene::ChannelState {
                    enabled: false,
                    color_srgb: channel.color_srgb,
                    window: newvolim_scene::ChannelWindow::new(
                        channel.window_start,
                        channel.window_end,
                    )
                    .map_err(|error| format!("excluded channel window: {error:?}"))?,
                    opacity: channel.opacity,
                    inverted: channel.inverted,
                    volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
                    isosurface_value: ((channel.window_start + channel.window_end) * 0.5) as f32,
                },
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn set_volume_isosurfaces(
    session: &mut LocalSession,
    isosurfaces: &[(u64, u32, f32)],
) -> Result<(), String> {
    for &(layer_id, source_index, isovalue) in isosurfaces {
        let layers = session.layer_channels();
        let layer = layers
            .iter()
            .find(|layer| layer.layer_id == layer_id)
            .ok_or_else(|| format!("isosurface refers to absent layer {layer_id}"))?;
        let (channel_index, channel) = layer
            .channels
            .iter()
            .enumerate()
            .find(|(_, channel)| channel.source_index == source_index)
            .ok_or_else(|| {
                format!("isosurface refers to absent channel {source_index} in layer {layer_id}")
            })?;
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer_id),
                channel_index,
                newvolim_scene::ChannelState {
                    enabled: channel.enabled,
                    color_srgb: channel.color_srgb,
                    window: newvolim_scene::ChannelWindow::new(
                        channel.window_start,
                        channel.window_end,
                    )
                    .map_err(|error| format!("isosurface channel window: {error:?}"))?,
                    opacity: channel.opacity,
                    inverted: channel.inverted,
                    volume_mode: newvolim_scene::ChannelVolumeMode::Isosurface,
                    isosurface_value: isovalue,
                },
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}
