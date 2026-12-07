//! Immutable source-chunk access shared by the 2-D and 3-D browser transports.
//!
//! Display recipes are deliberately absent. A source request validates one layer/channel identity
//! and may select a timepoint on the request-local session clone, but never enables a channel or
//! changes its LUT just to make source pixels readable.

use std::{
    collections::HashMap,
    convert::Infallible,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::{Duration, Instant},
};

use axum::body::{Body, Bytes};
use http_body::{Frame, SizeHint};
use newvolim_portable::{
    render::demand::{
        dataset_chunk_native_plane, dataset_chunk_native_slab, layer_chunk_native_plane,
        layer_chunk_native_plane_regions,
        layer_chunk_words_le_bytes,
    },
    session::{DatasetLevelContent, DatasetPixels, LocalSession, NativeChunkScalar},
};
use newvolim_protocol::{
    RenderStreamId, SceneChunksRequest, SourceContentChunkList, SourceIdentity,
    SourcePlaneChunksRequest, Xyz,
};
use rayon::prelude::*;

pub const MAX_CHUNKS_PER_REQUEST: usize = newvolim_protocol::MAX_SOURCE_CHUNKS_PER_REQUEST;
const MAX_DECODED_BYTES_PER_REQUEST: usize = newvolim_protocol::MAX_SOURCE_CHUNK_BYTES_PER_REQUEST;
const MAX_RESPONSE_BYTES_PER_REQUEST: usize = newvolim_protocol::MAX_SOURCE_CHUNK_BYTES_PER_REQUEST;
/// Admission charge of one maximum-size request: the decoded batch plus two response buffers
/// (see `admit_bytes`), 192 MiB.
pub(crate) const MAX_CHARGE_PER_REQUEST: usize =
    MAX_DECODED_BYTES_PER_REQUEST + 2 * MAX_RESPONSE_BYTES_PER_REQUEST;
/// Default process-wide source byte admission (`--source-chunk-concurrent-bytes`): 4 GiB admits
/// 21 maximum-size requests (most requests are far smaller) so a browser's parallel pane, plane
/// and brick requests queue on the decode pool instead of being refused while slow network
/// storage holds earlier leases. The former 512 MiB admitted only two maximum-size requests.
pub(crate) const DEFAULT_CONCURRENT_SOURCE_BYTES: usize = 4 * 1024 * 1024 * 1024;
const SUPERSEDED_BATCH: &str = "superseded source chunk batch";
const LATEST_BATCH_LIMIT: usize = 4_096;
const LATEST_BATCH_TTL: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct ChunkDecodeKey {
    source: SourceIdentity,
    layer_id: u64,
    level: u32,
    source_index: u32,
    chunk: Xyz<u32>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct BatchKey {
    view_scope: newvolim_protocol::ViewSessionId,
    render_client: newvolim_protocol::RenderClientId,
    source: SourceIdentity,
    layer_id: u64,
    source_index: u32,
    stream: RenderStreamId,
}

#[derive(Clone, Copy, Debug)]
struct LatestBatch {
    generation: u64,
    last_seen: Instant,
    active: usize,
    retired_through: Option<u64>,
}

struct BatchLease<'a> {
    scheduler: &'a ChunkScheduler,
    key: BatchKey,
    generation: u64,
}

#[derive(Debug, Eq, PartialEq)]
enum ChunkSchedulerError {
    Superseded,
    Capacity,
    Internal(String),
}

impl ChunkSchedulerError {
    #[cfg(test)]
    fn message(&self) -> &str {
        match self {
            Self::Superseded => SUPERSEDED_BATCH,
            Self::Capacity => {
                "source batch stream registry is at capacity; retry after stale streams expire"
            }
            Self::Internal(message) => message,
        }
    }
}

impl BatchLease<'_> {
    fn current(&self) -> Result<(), ChunkSchedulerError> {
        self.scheduler.current(&self.key, self.generation)
    }
}

impl Drop for BatchLease<'_> {
    fn drop(&mut self) {
        self.scheduler.finish(&self.key);
    }
}

/// Single-flight key of a content-addressed read: nothing session or instance scoped.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct ContentDecodeKey {
    dataset_id: String,
    content_revision: String,
    level: u32,
    timepoint: u32,
    source_index: u32,
    chunk: Xyz<u32>,
}

#[derive(Default)]
struct ChunkScheduler {
    flights: newvolim_cache::MutexFlightRegistry<ChunkDecodeKey>,
    content_flights: newvolim_cache::MutexFlightRegistry<ContentDecodeKey>,
    latest: Mutex<HashMap<BatchKey, LatestBatch>>,
}

struct SourceByteAdmission {
    in_use: Mutex<usize>,
    maximum: usize,
}

struct SourceByteLease {
    admission: Arc<SourceByteAdmission>,
    charged: usize,
}

/// Configuration for the process-owned source chunk authority. Keeping these limits beside the
/// authority makes test and future deployment configuration explicit without constructing pools
/// or admission state per request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SourceChunkServiceConfig {
    pub(crate) maximum_concurrent_bytes: usize,
    pub(crate) decode_threads: usize,
}

impl Default for SourceChunkServiceConfig {
    fn default() -> Self {
        Self {
            maximum_concurrent_bytes: DEFAULT_CONCURRENT_SOURCE_BYTES,
            decode_threads: 8,
        }
    }
}

struct SourceChunkServiceState {
    scheduler: ChunkScheduler,
    admission: Arc<SourceByteAdmission>,
    decode_pool: rayon::ThreadPool,
}

/// The one process authority for source-chunk cancellation, single-flight decoding, byte
/// admission, and CPU decode capacity. It is built by server bootstrap and injected into the
/// dataset scene application; no request can silently acquire a different global instance.
#[derive(Clone)]
pub(crate) struct SourceChunkService {
    state: Arc<SourceChunkServiceState>,
}

impl SourceChunkService {
    pub(crate) fn new(config: SourceChunkServiceConfig) -> Result<Self, String> {
        if config.maximum_concurrent_bytes == 0 {
            return Err("source chunk byte capacity must be nonzero".into());
        }
        if config.decode_threads == 0 {
            return Err("source chunk decode thread count must be nonzero".into());
        }
        let decode_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(config.decode_threads)
            .thread_name(|index| format!("rozt-source-chunk-{index}"))
            .build()
            .map_err(|error| format!("could not build source chunk decode pool: {error}"))?;
        Ok(Self {
            state: Arc::new(SourceChunkServiceState {
                scheduler: ChunkScheduler::default(),
                admission: Arc::new(SourceByteAdmission {
                    in_use: Mutex::new(0),
                    maximum: config.maximum_concurrent_bytes,
                }),
                decode_pool,
            }),
        })
    }

    #[cfg(test)]
    pub(crate) fn for_tests() -> Self {
        Self::new(SourceChunkServiceConfig::default()).expect("source chunk test service")
    }
}

impl Drop for SourceByteLease {
    fn drop(&mut self) {
        if let Ok(mut in_use) = self.admission.in_use.lock() {
            *in_use = in_use.saturating_sub(self.charged);
        }
    }
}

/// Keeps the process-wide byte lease alive through response encoding in the route handler.
pub struct AdmittedSourceBatch<T> {
    pub value: T,
    _lease: SourceByteLease,
}

#[derive(Debug)]
pub enum SourceChunkError {
    Invalid(String),
    Superseded,
    Overloaded(String),
    Internal(String),
}

impl From<String> for SourceChunkError {
    fn from(message: String) -> Self {
        Self::Internal(message)
    }
}

impl SourceChunkError {
    pub fn message(&self) -> &str {
        match self {
            Self::Invalid(message) | Self::Overloaded(message) | Self::Internal(message) => message,
            Self::Superseded => SUPERSEDED_BATCH,
        }
    }

    fn scheduler(error: ChunkSchedulerError) -> Self {
        match error {
            ChunkSchedulerError::Superseded => Self::Superseded,
            ChunkSchedulerError::Capacity => Self::Overloaded(
                "source batch stream registry is at capacity; retry after stale streams expire"
                    .to_owned(),
            ),
            ChunkSchedulerError::Internal(message) => Self::Internal(message),
        }
    }
}

pub struct AdmittedSourceBytes {
    bytes: Vec<u8>,
    lease: SourceByteLease,
}

/// A one-frame response body with an exact size hint that owns its byte-admission lease until
/// Hyper has sent or dropped the body.
///
/// `Body::from_stream` reports an unknown size. With Tower's compression middleware the previous
/// two-state stream produced an empty compressed HTTP reply even though the same route succeeded
/// without `Accept-Encoding`. This body has the same lifetime authority but the exact single-frame
/// contract that the response actually uses.
struct LeasedFullBody {
    data: Option<Bytes>,
    _lease: SourceByteLease,
}

impl http_body::Body for LeasedFullBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        _context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Poll::Ready(self.get_mut().data.take().map(|data| Ok(Frame::data(data))))
    }

    fn is_end_stream(&self) -> bool {
        self.data.is_none()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.data.as_ref().map_or(0, |data| data.len() as u64))
    }
}

impl<T> AdmittedSourceBatch<T> {
    pub fn into_bytes(self, bytes: Vec<u8>) -> AdmittedSourceBytes {
        AdmittedSourceBytes {
            bytes,
            lease: self._lease,
        }
    }
}

impl AdmittedSourceBatch<Vec<u8>> {
    /// A batch whose value already is the response body.
    pub fn into_body_bytes(self) -> AdmittedSourceBytes {
        AdmittedSourceBytes {
            bytes: self.value,
            lease: self._lease,
        }
    }
}

impl AdmittedSourceBytes {
    /// The body stream retains admission after yielding its data frame and releases it only when
    /// Hyper polls completion or drops the body. Response buffering therefore remains inside the
    /// same process-wide memory authority as decoding and encoding.
    pub fn into_body(self) -> Body {
        Body::new(LeasedFullBody {
            data: Some(Bytes::from(self.bytes)),
            _lease: self.lease,
        })
    }
}

fn admit_bytes(
    admission: &Arc<SourceByteAdmission>,
    budget: newvolim_portable::session::ChunkTransportBudget,
) -> Result<SourceByteLease, SourceChunkError> {
    if budget.decoded_bytes > MAX_DECODED_BYTES_PER_REQUEST {
        return Err(SourceChunkError::Invalid(format!(
            "source request decodes {} bytes; per-request limit is {}",
            budget.decoded_bytes, MAX_DECODED_BYTES_PER_REQUEST
        )));
    }
    if budget.response_bytes > MAX_RESPONSE_BYTES_PER_REQUEST {
        return Err(SourceChunkError::Invalid(format!(
            "source response is {} bytes; per-request limit is {}",
            budget.response_bytes, MAX_RESPONSE_BYTES_PER_REQUEST
        )));
    }
    // The decoded/native batch and encoded transport buffer coexist while the response is built.
    // Charge both response representations unless the encoder is later changed to consume the
    // batch in place.
    let response_peak = budget
        .response_bytes
        .checked_mul(2)
        .ok_or_else(|| SourceChunkError::Invalid("source response peak overflow".into()))?;
    let charged = budget
        .decoded_bytes
        .checked_add(response_peak)
        .ok_or_else(|| SourceChunkError::Invalid("source request byte charge overflow".into()))?;
    let mut in_use = admission.in_use.lock().map_err(|_| {
        SourceChunkError::Internal("source byte-admission lock was poisoned".into())
    })?;
    let next = in_use.checked_add(charged).ok_or_else(|| {
        SourceChunkError::Internal("concurrent source byte charge overflow".into())
    })?;
    if next > admission.maximum {
        return Err(SourceChunkError::Overloaded(format!(
            "source chunk service is at its {} byte concurrent limit",
            admission.maximum
        )));
    }
    *in_use = next;
    drop(in_use);
    Ok(SourceByteLease {
        admission: admission.clone(),
        charged,
    })
}

fn transport_budget(
    session: &LocalSession,
    selector: &SourceSelector,
    chunks: &[Xyz<u32>],
) -> Result<newvolim_portable::session::ChunkTransportBudget, String> {
    let coordinates = chunks
        .iter()
        .map(|chunk| chunk.0.map(u64::from))
        .collect::<Vec<_>>();
    session
        .layer_chunk_transport_budget(
            newvolim_scene::LayerId(selector.layer_id),
            selector.level,
            selector.source_index,
            &coordinates,
        )
        .map_err(|error| error.to_string())
}

fn cropped_plane_transport_budget(
    decoded: newvolim_portable::session::ChunkTransportBudget,
    regions: &[newvolim_protocol::SourcePlaneChunkRegion],
) -> Result<newvolim_portable::session::ChunkTransportBudget, String> {
    // Decoding/cache admission remains the exact full three-dimensional storage chunks computed
    // by LocalSession. Only the response side is replaced by the actual crop geometry, charged at
    // the widest supported native scalar (u32/f32) plus conservative framing.
    let response_bytes = regions.iter().try_fold(
        newvolim_protocol::SOURCE_CHUNK_BUDGET_HEADER_BYTES,
        |total, region| {
            if region.extent_uv.contains(&0) {
                return Err("source plane crop extent must be nonzero".to_owned());
            }
            let pixels = (region.extent_uv[0] as usize)
                .checked_mul(region.extent_uv[1] as usize)
                .ok_or_else(|| "source plane crop pixel count overflow".to_owned())?;
            let bytes = pixels
                .checked_mul(4)
                .and_then(|bytes| {
                    bytes.checked_add(newvolim_protocol::SOURCE_CHUNK_BUDGET_RECORD_BYTES)
                })
                .ok_or_else(|| "source plane crop response size overflow".to_owned())?;
            total
                .checked_add(bytes)
                .ok_or_else(|| "source plane crop response size overflow".to_owned())
        },
    )?;
    Ok(newvolim_portable::session::ChunkTransportBudget {
        decoded_bytes: decoded.decoded_bytes,
        response_bytes,
    })
}

impl ChunkScheduler {
    fn retire(
        &self,
        render_client: newvolim_protocol::RenderClientId,
        stream: RenderStreamId,
        through_generation: Option<u64>,
    ) -> Result<(), String> {
        let view_scope = crate::render::context::current_view_scope()
            .ok_or("source stream requests require a bound view session")?;
        let workspace = stream.workspace_retirement_token();
        let mut latest = self
            .latest
            .lock()
            .map_err(|_| "source batch registry lock was poisoned")?;
        let cutoff = through_generation.unwrap_or(u64::MAX);
        for (key, batch) in latest.iter_mut() {
            let matches = key.view_scope == view_scope
                && key.render_client == render_client
                && workspace.map_or(key.stream == stream, |token| {
                    key.stream.belongs_to_workspace(token)
                });
            if matches {
                batch.retired_through =
                    Some(batch.retired_through.map_or(cutoff, |old| old.max(cutoff)));
            }
        }
        Ok(())
    }
    fn begin(
        &self,
        selector: &SourceSelector,
        render_client: newvolim_protocol::RenderClientId,
        stream: RenderStreamId,
        generation: u64,
    ) -> Result<BatchLease<'_>, ChunkSchedulerError> {
        let key = BatchKey {
            view_scope: crate::render::context::current_view_scope().ok_or_else(|| {
                ChunkSchedulerError::Internal(
                    "source chunk requests require a bound view session".into(),
                )
            })?,
            render_client,
            source: selector.source.clone(),
            layer_id: selector.layer_id,
            source_index: selector.source_index,
            stream,
        };
        let mut latest = self.latest.lock().map_err(|_| {
            ChunkSchedulerError::Internal("source batch registry lock was poisoned".into())
        })?;
        let now = Instant::now();
        latest.retain(|_, batch| {
            batch.active != 0 || now.duration_since(batch.last_seen) <= LATEST_BATCH_TTL
        });
        if latest.len() >= LATEST_BATCH_LIMIT && !latest.contains_key(&key) {
            return Err(ChunkSchedulerError::Capacity);
        }
        let known = latest.entry(key.clone()).or_insert(LatestBatch {
            generation,
            last_seen: now,
            active: 0,
            retired_through: None,
        });
        if generation < known.generation
            || known
                .retired_through
                .is_some_and(|cutoff| generation <= cutoff)
        {
            return Err(ChunkSchedulerError::Superseded);
        }
        known.generation = generation;
        known.last_seen = now;
        known.active = known.active.checked_add(1).ok_or_else(|| {
            ChunkSchedulerError::Internal("source batch lease count overflow".into())
        })?;
        Ok(BatchLease {
            scheduler: self,
            key,
            generation,
        })
    }

    fn current(&self, key: &BatchKey, generation: u64) -> Result<(), ChunkSchedulerError> {
        let mut latest = self.latest.lock().map_err(|_| {
            ChunkSchedulerError::Internal("source batch registry lock was poisoned".into())
        })?;
        let Some(known) = latest.get_mut(key) else {
            return Err(ChunkSchedulerError::Superseded);
        };
        if known.generation > generation
            || known
                .retired_through
                .is_some_and(|cutoff| generation <= cutoff)
        {
            Err(ChunkSchedulerError::Superseded)
        } else {
            known.last_seen = Instant::now();
            Ok(())
        }
    }

    fn finish(&self, key: &BatchKey) {
        let Ok(mut latest) = self.latest.lock() else {
            return;
        };
        if let Some(batch) = latest.get_mut(key) {
            batch.active = batch.active.saturating_sub(1);
        }
    }

    fn flights(
        &self,
        selector: &SourceSelector,
        chunks: &[Xyz<u32>],
    ) -> Result<Vec<Arc<Mutex<()>>>, String> {
        let mut keys = chunks
            .iter()
            .copied()
            .map(|chunk| ChunkDecodeKey {
                source: selector.source.clone(),
                layer_id: selector.layer_id,
                level: selector.level,
                source_index: selector.source_index,
                chunk,
            })
            .collect::<Vec<_>>();
        keys.sort_by_key(|key| key.chunk);
        keys.dedup();
        self.flights.acquire_many(keys).map_err(str::to_owned)
    }
}

/// Phase times of one `/chunks` batch, reported to the browser as `Server-Timing`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WordsTiming {
    /// Scheduling, source validation, byte admission and single-flight locks.
    pub(crate) admit_ms: f64,
    /// Of `admit_ms`: scheduling and source validation.
    pub(crate) prepare_ms: f64,
    /// Of `admit_ms`: chunk planning and byte admission (the rest is single-flight waiting).
    pub(crate) budget_ms: f64,
    /// Cached read, XYZ reorder and widening to words.
    pub(crate) read_ms: f64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceSelector {
    pub layer_id: u64,
    pub source: SourceIdentity,
    pub level: u32,
    pub source_index: u32,
}

impl From<&SceneChunksRequest> for SourceSelector {
    fn from(request: &SceneChunksRequest) -> Self {
        Self {
            layer_id: request.layer_id,
            source: request.source.clone(),
            level: request.level,
            source_index: request.source_index,
        }
    }
}

impl From<&SourcePlaneChunksRequest> for SourceSelector {
    fn from(request: &SourcePlaneChunksRequest) -> Self {
        Self {
            layer_id: request.layer_id,
            source: request.source.clone(),
            level: request.level,
            source_index: request.source_index,
        }
    }
}

pub fn validate_chunk_count(count: usize) -> Result<(), String> {
    if (1..=MAX_CHUNKS_PER_REQUEST).contains(&count) {
        Ok(())
    } else {
        Err(format!(
            "ask for 1..={MAX_CHUNKS_PER_REQUEST} chunks per request"
        ))
    }
}

/// Apply request-scoped time selection and prove that the immutable source identity still matches
/// the plan from which the browser obtained its chunk coordinates.
pub fn prepare(session: &mut LocalSession, selector: &SourceSelector) -> Result<(), String> {
    session
        .set_timepoint(selector.source.timepoint)
        .map_err(|error| error.to_string())?;
    let channels = session
        .image_layer_channel_count(newvolim_scene::LayerId(selector.layer_id))
        .ok_or("chunk source instance is absent")?;
    if selector.source_index as usize >= channels {
        return Err("chunk source channel is absent".into());
    }
    let actual = session
        .source_identity(
            newvolim_scene::LayerId(selector.layer_id),
            session.timepoint(),
        )
        .map_err(|error| error.to_string())?;
    if selector.source != actual {
        return Err("chunk source identity changed; replan the frame".into());
    }
    Ok(())
}

impl SourceChunkService {
    pub(crate) fn retire_stream(
        &self,
        render_client: newvolim_protocol::RenderClientId,
        stream: RenderStreamId,
        through_generation: Option<u64>,
    ) -> Result<(), String> {
        self.state
            .scheduler
            .retire(render_client, stream, through_generation)
    }

    pub(crate) fn read_words(
        &self,
        session: &mut LocalSession,
        request: &SceneChunksRequest,
        timing: &mut WordsTiming,
    ) -> Result<AdmittedSourceBatch<Vec<u8>>, SourceChunkError> {
        let started = Instant::now();
        validate_chunk_count(request.chunks.len()).map_err(SourceChunkError::Invalid)?;
        let selector = SourceSelector::from(request);
        let batch = self
            .state
            .scheduler
            .begin(
                &selector,
                request.render_client,
                request.render_stream,
                request.batch_generation,
            )
            .map_err(SourceChunkError::scheduler)?;
        prepare(session, &selector).map_err(SourceChunkError::Invalid)?;
        let prepared = Instant::now();
        timing.prepare_ms = (prepared - started).as_secs_f64() * 1_000.0;
        let lease = admit_bytes(
            &self.state.admission,
            transport_budget(session, &selector, &request.chunks)
                .map_err(SourceChunkError::Invalid)?,
        )?;
        timing.budget_ms = prepared.elapsed().as_secs_f64() * 1_000.0;
        let flights = self
            .state
            .scheduler
            .flights(&selector, &request.chunks)
            .map_err(SourceChunkError::Internal)?;
        let _guards = flights
            .iter()
            .map(|flight| {
                flight
                    .lock()
                    .map_err(|_| "source chunk flight lock was poisoned".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(SourceChunkError::Internal)?;
        batch.current().map_err(SourceChunkError::scheduler)?;
        let read_started = Instant::now();
        timing.admit_ms = (read_started - started).as_secs_f64() * 1_000.0;
        // Chunks are independent: read, reorder and widen them on the decode pool, then frame
        // them in request order.
        let pool = &self.state.decode_pool;
        let group_size = request
            .chunks
            .len()
            .div_ceil(pool.current_num_threads())
            .max(1);
        let groups = pool
            .install(|| {
                request
                    .chunks
                    .par_chunks(group_size)
                    .map(|group| {
                        layer_chunk_words_le_bytes(
                            session,
                            request.layer_id,
                            request.level,
                            request.source_index,
                            group,
                            request.compact_uniform,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(SourceChunkError::Internal)?;
        let value = if groups.len() == 1 {
            groups.into_iter().next().unwrap_or_default()
        } else {
            let mut value = Vec::with_capacity(groups.iter().map(Vec::len).sum());
            for group in groups {
                value.extend_from_slice(&group);
            }
            value
        };
        timing.read_ms = read_started.elapsed().as_secs_f64() * 1_000.0;
        Ok(AdmittedSourceBatch {
            value,
            _lease: lease,
        })
    }

    pub(crate) fn read_plane(
        &self,
        session: &mut LocalSession,
        request: &SourcePlaneChunksRequest,
    ) -> Result<AdmittedSourceBatch<(NativeChunkScalar, Vec<Vec<u8>>)>, SourceChunkError> {
        let mut coordinates = match (request.chunks.is_empty(), request.regions.is_empty()) {
            (false, true) => request.chunks.clone(),
            (true, false) => request.regions.iter().map(|region| region.chunk).collect(),
            _ => {
                return Err(SourceChunkError::Invalid(
                    "source plane request must contain exactly one of chunks or regions".into(),
                ))
            }
        };
        coordinates.sort_unstable_by_key(|chunk| chunk.0);
        coordinates.dedup();
        validate_chunk_count(if request.regions.is_empty() {
            request.chunks.len()
        } else {
            request.regions.len()
        })
        .map_err(SourceChunkError::Invalid)?;
        let selector = SourceSelector::from(request);
        let batch = self
            .state
            .scheduler
            .begin(
                &selector,
                request.render_client,
                request.render_stream,
                request.batch_generation,
            )
            .map_err(SourceChunkError::scheduler)?;
        prepare(session, &selector).map_err(SourceChunkError::Invalid)?;
        let budget = transport_budget(session, &selector, &coordinates)
            .map_err(SourceChunkError::Invalid)?;
        let budget = if request.regions.is_empty() {
            budget
        } else {
            cropped_plane_transport_budget(budget, &request.regions)
                .map_err(SourceChunkError::Invalid)?
        };
        let lease = admit_bytes(&self.state.admission, budget)?;
        let flights = self
            .state
            .scheduler
            .flights(&selector, &coordinates)
            .map_err(SourceChunkError::Internal)?;
        let _guards = flights
            .iter()
            .map(|flight| {
                flight
                    .lock()
                    .map_err(|_| "source chunk flight lock was poisoned".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(SourceChunkError::Internal)?;
        batch.current().map_err(SourceChunkError::scheduler)?;
        let frame = request.plane.frame();
        let pool = &self.state.decode_pool;
        let item_count = if request.regions.is_empty() {
            request.chunks.len()
        } else {
            request.regions.len()
        };
        let group_size = item_count.div_ceil(pool.current_num_threads()).max(1);
        let groups = pool
            .install(|| {
                if request.regions.is_empty() {
                    request
                        .chunks
                        .par_chunks(group_size)
                        .map(|group| {
                            layer_chunk_native_plane(
                                session,
                                request.layer_id,
                                request.level,
                                request.source_index,
                                group,
                                frame,
                                request.cut,
                            )
                        })
                        .collect::<Result<Vec<_>, _>>()
                } else {
                    request
                        .regions
                        .par_chunks(group_size)
                        .map(|group| {
                            layer_chunk_native_plane_regions(
                                session,
                                request.layer_id,
                                request.level,
                                request.source_index,
                                group,
                                frame,
                                request.cut,
                            )
                        })
                        .collect::<Result<Vec<_>, _>>()
                }
            })
            .map_err(SourceChunkError::Internal)?;
        let scalar = groups.first().map(|group| group.0).ok_or_else(|| {
            SourceChunkError::Internal("native chunk request produced no groups".into())
        })?;
        let mut chunks = Vec::with_capacity(request.chunks.len());
        for (group_scalar, group_chunks) in groups {
            if group_scalar != scalar {
                return Err(SourceChunkError::Internal(
                    "native chunk groups disagree on scalar type".into(),
                ));
            }
            chunks.extend(group_chunks);
        }
        Ok(AdmittedSourceBatch {
            value: (scalar, chunks),
            _lease: lease,
        })
    }

    /// Content-addressed plane read: no session, layer, view scope or stream generation. The
    /// array is resolved from the dataset root and level by the caller; admission, single-flight
    /// decoding and the decode pool are the same as for [`Self::read_plane`]. Superseding is the
    /// client's concern (it aborts the GET), so there is no generation check.
    pub(crate) fn read_content_plane(
        &self,
        content: &ContentPlaneRead<'_>,
    ) -> Result<AdmittedSourceBatch<(NativeChunkScalar, Vec<Vec<u8>>)>, SourceChunkError> {
        let ContentPlaneRead {
            dataset_id,
            content_revision,
            source,
            pixels,
            source_index,
            plane,
            cut,
            list,
            slab,
        } = *content;
        validate_content_geometry(source, plane, cut, list).map_err(SourceChunkError::Invalid)?;
        let mut coordinates = list.chunk_coordinates();
        coordinates.sort_unstable_by_key(|chunk| chunk.0);
        coordinates.dedup();
        let grid = coordinates
            .iter()
            .map(|chunk| chunk.0.map(u64::from))
            .collect::<Vec<_>>();
        let budget = source
            .transport_budget(source_index, &grid)
            .map_err(|error| SourceChunkError::Invalid(error.to_string()))?;
        let (chunks, regions): (&[Xyz<u32>], &[newvolim_protocol::SourcePlaneChunkRegion]) =
            match list {
                SourceContentChunkList::Chunks(chunks) => (chunks, &[]),
                SourceContentChunkList::Regions(regions) => (&[], regions),
            };
        let budget = if regions.is_empty() {
            budget
        } else {
            cropped_plane_transport_budget(budget, regions).map_err(SourceChunkError::Invalid)?
        };
        let lease = admit_bytes(&self.state.admission, budget)?;
        let flights = self
            .state
            .scheduler
            .content_flights
            .acquire_many(coordinates.iter().map(|chunk| ContentDecodeKey {
                dataset_id: dataset_id.to_owned(),
                content_revision: content_revision.to_owned(),
                level: source.source().level,
                timepoint: source.source().timepoint,
                source_index,
                chunk: *chunk,
            }))
            .map_err(|message| SourceChunkError::Internal(message.to_owned()))?;
        let _guards = flights
            .iter()
            .map(|flight| {
                flight
                    .lock()
                    .map_err(|_| "source chunk flight lock was poisoned".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(SourceChunkError::Internal)?;
        let frame = plane.frame();
        let read_group = |chunks: &[Xyz<u32>], regions: &[newvolim_protocol::SourcePlaneChunkRegion]| {
            match slab {
                Some(slab) => dataset_chunk_native_slab(
                    source,
                    pixels,
                    source_index,
                    chunks,
                    regions,
                    frame,
                    cut,
                    slab,
                ),
                None => dataset_chunk_native_plane(
                    source,
                    pixels,
                    source_index,
                    chunks,
                    regions,
                    frame,
                    cut,
                ),
            }
        };
        let pool = &self.state.decode_pool;
        let group_size = list.len().div_ceil(pool.current_num_threads()).max(1);
        let groups = pool
            .install(|| {
                if regions.is_empty() {
                    chunks
                        .par_chunks(group_size)
                        .map(|group| {
                            read_group(group, &[])
                        })
                        .collect::<Result<Vec<_>, _>>()
                } else {
                    regions
                        .par_chunks(group_size)
                        .map(|group| {
                            read_group(&[], group)
                        })
                        .collect::<Result<Vec<_>, _>>()
                }
            })
            // Geometry was validated above; what remains is storage or decoding.
            .map_err(SourceChunkError::Internal)?;
        let scalar = groups.first().map(|group| group.0).ok_or_else(|| {
            SourceChunkError::Internal("native chunk request produced no groups".into())
        })?;
        let mut planes = Vec::with_capacity(list.len());
        for (group_scalar, group_planes) in groups {
            if group_scalar != scalar {
                return Err(SourceChunkError::Internal(
                    "native chunk groups disagree on scalar type".into(),
                ));
            }
            planes.extend(group_planes);
        }
        Ok(AdmittedSourceBatch {
            value: (scalar, planes),
            _lease: lease,
        })
    }
}

/// Reject a cut outside the array, chunks outside the grid or off the cut, and crops outside
/// their chunk, before any admission or IO, so the read's remaining failures are server-side.
fn validate_content_geometry(
    source: &DatasetLevelContent,
    plane: newvolim_protocol::OrthogonalPlane,
    cut: u32,
    list: &SourceContentChunkList,
) -> Result<(), String> {
    let frame = plane.frame();
    let dimensions = Xyz(source.dimensions_xyz());
    let chunk_shape = Xyz(source.chunk_shape_xyz());
    if cut >= dimensions[frame.cut] {
        return Err(format!(
            "plane cut {cut} is outside source dimension {}",
            dimensions[frame.cut]
        ));
    }
    let extent_of = |chunk: Xyz<u32>| -> Result<Xyz<u32>, String> {
        let mut extent = Xyz([0_u32; 3]);
        for axis in 0..3 {
            let origin = chunk.0[axis]
                .checked_mul(chunk_shape.0[axis])
                .filter(|origin| *origin < dimensions.0[axis])
                .ok_or_else(|| format!("chunk {chunk:?} is outside the source grid"))?;
            extent.0[axis] = chunk_shape.0[axis].min(dimensions.0[axis] - origin);
        }
        let origin = chunk[frame.cut] * chunk_shape[frame.cut];
        if cut < origin || cut >= origin + extent[frame.cut] {
            return Err(format!(
                "chunk {chunk:?} does not intersect plane cut {cut}"
            ));
        }
        Ok(extent)
    };
    match list {
        SourceContentChunkList::Chunks(chunks) => {
            for chunk in chunks {
                extent_of(*chunk)?;
            }
        }
        SourceContentChunkList::Regions(regions) => {
            for region in regions {
                let extent = extent_of(region.chunk)?;
                let limits = [extent[frame.horizontal], extent[frame.vertical]];
                for axis in 0..2 {
                    if region.offset_uv[axis]
                        .checked_add(region.extent_uv[axis])
                        .is_none_or(|end| end > limits[axis])
                    {
                        return Err(format!(
                            "plane region {:?}+{:?} is outside chunk {:?}",
                            region.offset_uv, region.extent_uv, region.chunk
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Inputs of one content-addressed plane read.
#[derive(Clone, Copy)]
pub(crate) struct ContentPlaneRead<'a> {
    pub(crate) dataset_id: &'a str,
    pub(crate) content_revision: &'a str,
    pub(crate) source: &'a DatasetLevelContent,
    pub(crate) pixels: &'a DatasetPixels,
    pub(crate) source_index: u32,
    pub(crate) plane: newvolim_protocol::OrthogonalPlane,
    pub(crate) cut: u32,
    pub(crate) list: &'a SourceContentChunkList,
    /// Thick-slab projection around `cut`; `None` is the single plane.
    pub(crate) slab: Option<newvolim_protocol::SourceSlabRange>,
}

#[cfg(test)]
mod tests {
    use http_body::Body as _;
    use newvolim_portable::session::ChunkTransportBudget;
    use newvolim_protocol::{
        Axis3, OrthogonalPlane, RenderStreamId, SourceIdentity, SourcePlaneChunkRegion, Xyz,
    };

    use crate::render::source_chunks::BatchKey;
    use crate::render::source_chunks::ChunkScheduler;
    use crate::render::source_chunks::SourceChunkService;
    use crate::render::source_chunks::SourceSelector;
    use crate::render::source_chunks::SUPERSEDED_BATCH;

    #[test]
    fn byte_admission_rejects_cost_before_source_io() {
        let service = SourceChunkService::for_tests();
        let error = super::admit_bytes(
            &service.state.admission,
            ChunkTransportBudget {
                decoded_bytes: crate::render::source_chunks::MAX_DECODED_BYTES_PER_REQUEST + 1,
                response_bytes: 0,
            },
        )
        .err()
        .expect("oversized decoded source batch must be rejected");
        assert!(error.message().contains("per-request limit"));

        let error = super::admit_bytes(
            &service.state.admission,
            ChunkTransportBudget {
                decoded_bytes: 0,
                response_bytes: crate::render::source_chunks::MAX_RESPONSE_BYTES_PER_REQUEST + 1,
            },
        )
        .err()
        .expect("oversized encoded source batch must be rejected");
        assert!(error.message().contains("per-request limit"));
    }

    #[test]
    fn default_admission_holds_many_maximum_size_requests_and_keeps_per_request_cap() {
        let config = super::SourceChunkServiceConfig::default();
        assert_eq!(config.maximum_concurrent_bytes, 4 * 1024 * 1024 * 1024);
        assert_eq!(super::MAX_CHARGE_PER_REQUEST, 192 * 1024 * 1024);
        let service = SourceChunkService::new(config).unwrap();
        let full = ChunkTransportBudget {
            decoded_bytes: crate::render::source_chunks::MAX_DECODED_BYTES_PER_REQUEST,
            response_bytes: crate::render::source_chunks::MAX_RESPONSE_BYTES_PER_REQUEST,
        };
        let admitted = config.maximum_concurrent_bytes / super::MAX_CHARGE_PER_REQUEST;
        assert!(admitted >= 16, "only {admitted} maximum-size requests fit");
        let leases = (0..admitted)
            .map(|_| super::admit_bytes(&service.state.admission, full).unwrap())
            .collect::<Vec<_>>();
        let error = super::admit_bytes(&service.state.admission, full)
            .err()
            .expect("the byte authority stays bounded");
        assert!(matches!(error, super::SourceChunkError::Overloaded(_)));
        drop(leases);
        super::admit_bytes(&service.state.admission, full).unwrap();
        let error = super::admit_bytes(
            &service.state.admission,
            ChunkTransportBudget {
                decoded_bytes: full.decoded_bytes + 1,
                response_bytes: 0,
            },
        )
        .err()
        .expect("the per-request cap is independent of the concurrent limit");
        assert!(error.message().contains("per-request limit"));
    }

    #[test]
    fn cropped_plane_admission_keeps_full_decode_charge_but_uses_crop_response_bytes() {
        let budget = super::cropped_plane_transport_budget(
            ChunkTransportBudget {
                decoded_bytes: 32 * 1024 * 1024,
                response_bytes: 64 * 1024 * 1024,
            },
            &[
                SourcePlaneChunkRegion {
                    chunk: Xyz::new(0, 0, 0),
                    offset_uv: [0, 0],
                    extent_uv: [128, 128],
                },
                SourcePlaneChunkRegion {
                    chunk: Xyz::new(0, 0, 0),
                    offset_uv: [128, 0],
                    extent_uv: [128, 128],
                },
            ],
        )
        .unwrap();
        assert_eq!(budget.decoded_bytes, 32 * 1024 * 1024);
        assert_eq!(budget.response_bytes, 16 + 2 * (128 * 128 * 4 + 8));
        assert!(budget.response_bytes < 1_000_000);
    }

    #[test]
    fn cloned_services_share_the_configured_byte_authority() {
        let service = SourceChunkService::new(super::SourceChunkServiceConfig {
            maximum_concurrent_bytes: 12,
            decode_threads: 1,
        })
        .unwrap();
        let clone = service.clone();
        let lease = super::admit_bytes(
            &service.state.admission,
            ChunkTransportBudget {
                decoded_bytes: 4,
                response_bytes: 4,
            },
        )
        .unwrap();
        let error = super::admit_bytes(
            &clone.state.admission,
            ChunkTransportBudget {
                decoded_bytes: 1,
                response_bytes: 1,
            },
        )
        .err()
        .expect("shared byte authority must reject the second lease");
        assert!(matches!(error, super::SourceChunkError::Overloaded(_)));
        drop(lease);
        super::admit_bytes(
            &clone.state.admission,
            ChunkTransportBudget {
                decoded_bytes: 1,
                response_bytes: 1,
            },
        )
        .unwrap();
    }

    #[test]
    fn admitted_response_is_one_exact_frame_and_holds_its_byte_lease() {
        let service = SourceChunkService::new(super::SourceChunkServiceConfig {
            maximum_concurrent_bytes: 64,
            decode_threads: 1,
        })
        .unwrap();
        let lease = super::admit_bytes(
            &service.state.admission,
            ChunkTransportBudget {
                decoded_bytes: 4,
                response_bytes: 4,
            },
        )
        .unwrap();
        let body = super::AdmittedSourceBatch {
            value: (),
            _lease: lease,
        }
        .into_bytes(vec![1, 2, 3, 4])
        .into_body();
        assert_eq!(body.size_hint().exact(), Some(4));
        assert_eq!(*service.state.admission.in_use.lock().unwrap(), 12);
        drop(body);
        assert_eq!(*service.state.admission.in_use.lock().unwrap(), 0);
    }

    #[test]
    fn planes_have_one_axis_per_role() {
        for plane in [
            OrthogonalPlane::Xy,
            OrthogonalPlane::Xz,
            OrthogonalPlane::Yz,
        ] {
            let frame = plane.frame();
            assert_ne!(frame.horizontal, frame.vertical);
            assert_ne!(frame.horizontal, frame.cut);
            assert_ne!(frame.vertical, frame.cut);
            let xyz = frame.plane_to_xyz_typed([11, 22], 33);
            assert_eq!(frame.xyz_to_plane_typed(xyz), ([11, 22], 33));
            assert_eq!(
                [xyz[Axis3::X], xyz[Axis3::Y], xyz[Axis3::Z]],
                xyz.into_array()
            );
        }
    }

    #[test]
    fn scheduler_single_flights_typed_chunks_and_cancels_waiting_old_batches() {
        let scheduler = ChunkScheduler::default();
        let selector = SourceSelector {
            layer_id: 7,
            source: SourceIdentity {
                dataset_id: newvolim_protocol::CanonicalDatasetId::new("ds_cells".into()).unwrap(),
                publication: newvolim_protocol::PinnedDatasetVersion::try_from(
                    newvolim_protocol::DatasetVersion(1),
                )
                .unwrap(),
                source_revision: "rev-2".into(),
                layer_instance: "primary".into(),
                timepoint: 3,
            },
            level: 1,
            source_index: 0,
        };
        let chunks = [Xyz::new(2, 1, 0), Xyz::new(2, 1, 0)];
        let first = scheduler.flights(&selector, &chunks).unwrap();
        let second = scheduler.flights(&selector, &chunks).unwrap();
        assert_eq!(first.len(), 1, "duplicates have one decode plan");
        assert!(std::sync::Arc::ptr_eq(&first[0], &second[0]));

        let scope = newvolim_protocol::ViewSessionId::from_server_token(
            "00000000-0000-0000-0000-000000000010".into(),
        )
        .unwrap();
        crate::render::context::REQUEST_VIEW_SCOPE.sync_scope(Some(scope), || {
            let client = newvolim_protocol::RenderClientId::new(std::num::NonZeroU64::MIN);
            let old = scheduler
                .begin(&selector, client, RenderStreamId::pane(0), 4)
                .unwrap();
            scheduler
                .begin(&selector, client, RenderStreamId::pane(0), 5)
                .unwrap();
            assert_eq!(old.current().unwrap_err().message(), SUPERSEDED_BATCH);
            // Plane and volume streams share decode flights but not cancellation generations.
            assert!(scheduler
                .begin(&selector, client, RenderStreamId::VOLUME, 1)
                .is_ok());
        });
    }

    #[test]
    fn workspace_retirement_removes_every_owned_plane_stream_only() {
        let scheduler = ChunkScheduler::default();
        let selector = SourceSelector {
            layer_id: 7,
            source: SourceIdentity {
                dataset_id: newvolim_protocol::CanonicalDatasetId::new("ds_cells".into()).unwrap(),
                publication: newvolim_protocol::PinnedDatasetVersion::try_from(
                    newvolim_protocol::DatasetVersion(1),
                )
                .unwrap(),
                source_revision: "rev-2".into(),
                layer_instance: "primary".into(),
                timepoint: 3,
            },
            level: 1,
            source_index: 0,
        };
        let scope = newvolim_protocol::ViewSessionId::from_server_token(
            "00000000-0000-0000-0000-000000000011".into(),
        )
        .unwrap();
        crate::render::context::REQUEST_VIEW_SCOPE.sync_scope(Some(scope), || {
            let client = newvolim_protocol::RenderClientId::new(std::num::NonZeroU64::MIN);
            scheduler
                .begin(&selector, client, RenderStreamId::workspace_pane(11, 0), 1)
                .unwrap();
            scheduler
                .begin(&selector, client, RenderStreamId::workspace_pane(11, 2), 1)
                .unwrap();
            scheduler
                .begin(&selector, client, RenderStreamId::workspace_pane(12, 0), 1)
                .unwrap();
            scheduler
                .begin(&selector, client, RenderStreamId::analysis_pane(0), 1)
                .unwrap();

            scheduler
                .retire(client, RenderStreamId::workspace_volume(11), None)
                .unwrap();
        });
        let latest = scheduler.latest.lock().unwrap();
        assert_eq!(latest.len(), 4);
        assert!(latest
            .iter()
            .filter(|(key, _)| key.stream.belongs_to_workspace(11))
            .all(|(_, batch)| batch.retired_through == Some(u64::MAX)));
        assert!(latest
            .keys()
            .any(|key| key.stream == RenderStreamId::workspace_pane(12, 0)));
        assert!(latest
            .keys()
            .any(|key| key.stream == RenderStreamId::analysis_pane(0)));
    }

    #[test]
    fn delayed_workspace_retirement_cannot_remove_a_resumed_generation() {
        let scheduler = ChunkScheduler::default();
        let selector = SourceSelector {
            layer_id: 7,
            source: SourceIdentity {
                dataset_id: newvolim_protocol::CanonicalDatasetId::new("ds_cells".into()).unwrap(),
                publication: newvolim_protocol::PinnedDatasetVersion::try_from(
                    newvolim_protocol::DatasetVersion(1),
                )
                .unwrap(),
                source_revision: "rev-2".into(),
                layer_instance: "primary".into(),
                timepoint: 3,
            },
            level: 1,
            source_index: 0,
        };
        let scope = newvolim_protocol::ViewSessionId::from_server_token(
            "00000000-0000-0000-0000-000000000012".into(),
        )
        .unwrap();
        crate::render::context::REQUEST_VIEW_SCOPE.sync_scope(Some(scope), || {
            let client = newvolim_protocol::RenderClientId::new(std::num::NonZeroU64::MIN);
            let stream = RenderStreamId::workspace_pane(21, 0);
            scheduler.begin(&selector, client, stream, 8).unwrap();
            scheduler
                .retire(client, RenderStreamId::workspace_volume(21), Some(7))
                .unwrap();
            assert!(scheduler.latest.lock().unwrap().contains_key(&BatchKey {
                view_scope: crate::render::context::current_view_scope().unwrap(),
                render_client: client,
                source: selector.source.clone(),
                layer_id: selector.layer_id,
                source_index: selector.source_index,
                stream,
            }));
        });
    }

    #[test]
    fn retirement_is_a_tombstone_while_an_admitted_batch_lease_exists() {
        let scheduler = ChunkScheduler::default();
        let selector = SourceSelector {
            layer_id: 3,
            source: SourceIdentity {
                dataset_id: newvolim_protocol::CanonicalDatasetId::new("ds_cells".into()).unwrap(),
                publication: newvolim_protocol::PinnedDatasetVersion::try_from(
                    newvolim_protocol::DatasetVersion(1),
                )
                .unwrap(),
                source_revision: "rev".into(),
                layer_instance: "primary".into(),
                timepoint: 0,
            },
            level: 0,
            source_index: 0,
        };
        let scope = newvolim_protocol::ViewSessionId::from_server_token(
            "00000000-0000-0000-0000-000000000013".into(),
        )
        .unwrap();
        crate::render::context::REQUEST_VIEW_SCOPE.sync_scope(Some(scope), || {
            let client = newvolim_protocol::RenderClientId::new(std::num::NonZeroU64::MIN);
            let stream = RenderStreamId::pane(0);
            let lease = scheduler.begin(&selector, client, stream, 4).unwrap();
            scheduler.retire(client, stream, Some(4)).unwrap();
            assert_eq!(lease.current().unwrap_err().message(), SUPERSEDED_BATCH);
            drop(lease);
            assert_eq!(
                scheduler
                    .begin(&selector, client, stream, 4)
                    .err()
                    .unwrap()
                    .message(),
                SUPERSEDED_BATCH
            );
        });
    }

    #[test]
    fn retirement_is_scoped_to_the_owning_render_client() {
        let scheduler = ChunkScheduler::default();
        let selector = SourceSelector {
            layer_id: 4,
            source: SourceIdentity {
                dataset_id: newvolim_protocol::CanonicalDatasetId::new("ds_cells".into()).unwrap(),
                publication: newvolim_protocol::PinnedDatasetVersion::try_from(
                    newvolim_protocol::DatasetVersion(1),
                )
                .unwrap(),
                source_revision: "rev".into(),
                layer_instance: "primary".into(),
                timepoint: 0,
            },
            level: 0,
            source_index: 0,
        };
        let scope = newvolim_protocol::ViewSessionId::from_server_token(
            "00000000-0000-0000-0000-000000000014".into(),
        )
        .unwrap();
        crate::render::context::REQUEST_VIEW_SCOPE.sync_scope(Some(scope), || {
            let first =
                newvolim_protocol::RenderClientId::new(std::num::NonZeroU64::new(1).unwrap());
            let second =
                newvolim_protocol::RenderClientId::new(std::num::NonZeroU64::new(2).unwrap());
            let stream = RenderStreamId::pane(0);
            let first_lease = scheduler.begin(&selector, first, stream, 1).unwrap();
            let second_lease = scheduler.begin(&selector, second, stream, 1).unwrap();
            scheduler.retire(first, stream, None).unwrap();
            assert_eq!(
                first_lease.current().unwrap_err().message(),
                SUPERSEDED_BATCH
            );
            second_lease.current().unwrap();
        });
    }
}
