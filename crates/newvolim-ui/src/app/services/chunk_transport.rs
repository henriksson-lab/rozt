//! Shared browser transport for demand-driven volume chunks.

use crate::app::services::http_client::post_route_bytes;
use crate::lifecycle::CancellationToken;
use crate::transport::render::chunks_from_le_bytes;
use crate::transport::retry::TransportRetryState;
use futures::StreamExt;
use newvolim_cache::{FetchFailure, FetchFailureKind, FetchOutcome};
use newvolim_protocol::SceneChunksRequest;
use newvolim_residency::{ChunkFetchClaim, ChunkRequest};
use std::collections::HashMap;

pub(in crate::app) const CHUNKS_PER_REQUEST: usize =
    newvolim_protocol::MAX_SOURCE_CHUNKS_PER_REQUEST;
const CONCURRENT_SOURCE_GROUPS: usize = 4;

type ChunkRoute = newvolim_api_contracts::endpoints::PortableChunks;

async fn fetch_claimed_chunks(
    target: &crate::transport::core::RouteTarget<ChunkRoute>,
    claimed: Vec<(ChunkRequest, ChunkFetchClaim)>,
    batch_generation: u64,
    render_client: newvolim_protocol::RenderClientId,
    render_stream: newvolim_protocol::RenderStreamId,
    cancellation: &CancellationToken,
) -> Result<(), String> {
    cancellation.check()?;
    let first = claimed
        .first()
        .map(|(request, _)| request)
        .ok_or("claimed chunk batch is empty")?;
    let body = SceneChunksRequest {
        render_client,
        batch_generation,
        render_stream,
        source: first.source.clone(),
        layer_id: first.layer_id,
        level: first.level,
        source_index: first.source_index,
        chunks: claimed
            .iter()
            .map(|(request, _)| request.chunk_xyz)
            .collect(),
        compact_uniform: true,
    };
    let seed = (batch_generation as u32)
        ^ first.chunk_index
        ^ first.level.rotate_left(7)
        ^ first.source_index.rotate_left(13);
    let mut retry = TransportRetryState::with_jitter_seed(seed);
    let bytes = loop {
        cancellation.check()?;
        match post_route_bytes(target, &body).await {
            Ok(bytes) => break bytes,
            Err(error) => {
                let failure = error.fetch_failure();
                if let Some(delay) = retry.retry_delay(failure.kind) {
                    cancellation.check()?;
                    gloo_timers::future::TimeoutFuture::new(delay).await;
                    cancellation.check()?;
                    continue;
                }
                // A retryable transport error becomes terminal only after this owner exhausted its
                // bounded budget.  Publishing Permanent prevents N waiters from multiplying that
                // budget; cancellation/drop remains eligible for waiter takeover.
                let failure = if failure.kind == FetchFailureKind::Retryable {
                    FetchFailure::permanent(format!(
                        "{} after {} bounded attempts",
                        failure.message,
                        retry.attempts() + 1
                    ))
                } else {
                    failure
                };
                let message = failure.message.clone();
                for (_, claim) in claimed {
                    claim.fail(failure.clone());
                }
                return Err(message);
            }
        }
    };
    let chunks = match chunks_from_le_bytes(&bytes, claimed.len()) {
        Ok(chunks) => chunks,
        Err(message) => {
            let failure = FetchFailure::permanent(message.clone());
            for (_, claim) in claimed {
                claim.fail(failure.clone());
            }
            return Err(message);
        }
    };
    for ((_, claim), words) in claimed.into_iter().zip(chunks) {
        claim.complete(words);
    }
    Ok(())
}

/// Join existing in-flight claims and fetch only chunks not already owned by another pane.
pub(in crate::app) async fn fetch_chunks(
    origin: &str,
    dataset: &str,
    client: &mut newvolim_residency::ClientResidency,
    missing: &[newvolim_residency::ChunkRequest],
    batch_generation: u64,
    render_client: newvolim_protocol::RenderClientId,
    render_stream: newvolim_protocol::RenderStreamId,
    cancellation: &CancellationToken,
) -> Result<(), String> {
    cancellation.check()?;
    let cache = client.cache();
    fetch_cached_chunks(
        origin,
        dataset,
        cache,
        missing,
        None,
        batch_generation,
        render_client,
        render_stream,
        cancellation,
    )
    .await
}

/// Storage chunk shape of every layer of a source plan, for [`fetch_cached_chunks`].
pub(in crate::app) fn chunk_shapes(
    plan: &newvolim_residency::SourcePlan,
) -> HashMap<u64, [u32; 3]> {
    plan.layers
        .iter()
        .map(|layer| (layer.layer_id, layer.chunk_shape_xyz))
        .collect()
}

/// Source transport shared by browser 3D and oblique 2D reslicing. The caller supplies the
/// existing authority-bound cache; no pane allocates its own store or in-flight registry.
///
/// `chunk_shapes` (storage chunk shape per layer id) splits each layer's requests under the
/// server's per-request byte budget as well as its chunk count; without it (or for a layer it
/// does not name) only the count bounds a request.
pub(in crate::app) async fn fetch_cached_chunks(
    origin: &str,
    dataset: &str,
    cache: &newvolim_residency::ChunkCache,
    missing: &[ChunkRequest],
    chunk_shapes: Option<&HashMap<u64, [u32; 3]>>,
    batch_generation: u64,
    render_client: newvolim_protocol::RenderClientId,
    render_stream: newvolim_protocol::RenderStreamId,
    cancellation: &CancellationToken,
) -> Result<(), String> {
    cancellation.check()?;
    let mut owners = Vec::new();
    let mut waiters = Vec::new();
    for request in missing {
        if cache.get(request).is_some() {
            continue;
        }
        if let Some(claim) = cache.claim_fetch(request) {
            owners.push((request.clone(), claim));
        } else {
            waiters.push(request.clone());
        }
    }
    let mut groups = HashMap::<(u64, u32, u32, newvolim_protocol::SourceIdentity), Vec<_>>::new();
    for (request, claim) in owners {
        groups
            .entry((
                request.layer_id,
                request.level,
                request.source_index,
                request.source.clone(),
            ))
            .or_default()
            .push((request, claim));
    }
    let target =
        crate::transport::core::route_target::<newvolim_api_contracts::endpoints::PortableChunks>(
            origin,
            &newvolim_api_contracts::endpoints::DatasetPath {
                dataset: dataset.to_owned(),
            },
            &newvolim_protocol::NoParameters {},
        )?;
    let fetches = groups
        .into_iter()
        .map(|((layer_id, level, source_index, source), requests)| {
            let target = target.clone();
            let sizes = match chunk_shapes.and_then(|shapes| shapes.get(&layer_id)) {
                Some(&shape) => crate::source_batching::source_batch_ranges(
                    std::iter::repeat_n(shape, requests.len()),
                )
                .map(|ranges| ranges.into_iter().map(|range| range.len()).collect::<Vec<_>>()),
                None => Ok((0..requests.len())
                    .step_by(CHUNKS_PER_REQUEST)
                    .map(|start| CHUNKS_PER_REQUEST.min(requests.len() - start))
                    .collect()),
            };
            async move {
                let mut pending = requests;
                for size in sizes? {
                    let rest = pending.split_off(size);
                    let batch = std::mem::replace(&mut pending, rest);
                    debug_assert!(batch.iter().all(|(request, _)| request.layer_id == layer_id
                        && request.level == level
                        && request.source_index == source_index
                        && request.source == source));
                    fetch_claimed_chunks(
                        &target,
                        batch,
                        batch_generation,
                        render_client,
                        render_stream,
                        cancellation,
                    )
                    .await?;
                }
                Ok::<(), String>(())
            }
        });
    let outcomes = futures::stream::iter(fetches)
        .buffer_unordered(CONCURRENT_SOURCE_GROUPS)
        .collect::<Vec<_>>()
        .await;
    if let Some(error) = outcomes.into_iter().find_map(Result::err) {
        return Err(error.to_string());
    }
    for request in waiters {
        loop {
            cancellation.check()?;
            if cache.get(&request).is_some() {
                break;
            }
            match cache.wait_fetch(&request).await {
                FetchOutcome::Ready if cache.get(&request).is_some() => break,
                // `Ready` is a completion notification, not a cache pin. Another admitted value
                // may evict it before this waiter runs; recover through the same atomic claim path
                // instead of manufacturing a secondary missing-value error.
                FetchOutcome::Ready => {}
                FetchOutcome::Failed(failure)
                    if matches!(
                        failure.kind,
                        FetchFailureKind::Retryable | FetchFailureKind::Cancelled
                    ) =>
                {
                    if let Some(claim) = cache.claim_fetch(&request) {
                        fetch_claimed_chunks(
                            &target,
                            vec![(request.clone(), claim)],
                            batch_generation,
                            render_client,
                            render_stream,
                            cancellation,
                        )
                        .await?;
                    }
                    // Another waiter may have won the atomic claim.  Loop and subscribe to its
                    // exact outcome rather than returning a secondary missing-chunk error.
                }
                FetchOutcome::Failed(failure) => return Err(failure.message),
            }
        }
    }
    Ok(())
}
