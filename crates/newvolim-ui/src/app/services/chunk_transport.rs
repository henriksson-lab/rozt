//! Shared browser transport for demand-driven volume chunks.

use crate::app::services::http_client::post_route_bytes;
use crate::plane_loading::PlaneRetryState;
use crate::transport::render::chunks_from_le_bytes;
use futures::StreamExt;
use newvolim_protocol::SceneChunksRequest;
use std::collections::HashMap;

pub(in crate::app) const CHUNKS_PER_REQUEST: usize = 256;
const CONCURRENT_SOURCE_GROUPS: usize = 4;

/// Join existing in-flight claims and fetch only chunks not already owned by another pane.
pub(in crate::app) async fn fetch_chunks(
    origin: &str,
    dataset: &str,
    client: &mut newvolim_residency::ClientResidency,
    missing: &[newvolim_residency::ChunkRequest],
    batch_generation: u64,
    render_client: newvolim_protocol::RenderClientId,
    render_stream: newvolim_protocol::RenderStreamId,
) -> Result<(), String> {
    let cache = client.cache();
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
            async move {
                let mut pending = requests;
                while !pending.is_empty() {
                    let rest = if pending.len() > CHUNKS_PER_REQUEST {
                        pending.split_off(CHUNKS_PER_REQUEST)
                    } else {
                        Vec::new()
                    };
                    let batch = std::mem::replace(&mut pending, rest);
                    let body = SceneChunksRequest {
                        render_client,
                        batch_generation,
                        render_stream,
                        source: source.clone(),
                        layer_id,
                        level,
                        source_index,
                        chunks: batch.iter().map(|(request, _)| request.chunk_xyz).collect(),
                    };
                    let mut retry = PlaneRetryState::default();
                    let bytes = loop {
                        match post_route_bytes(&target, &body).await {
                            Ok(bytes) => break bytes,
                            Err(error) => match retry.retry_delay(error.status_code()) {
                                Some(delay) => {
                                    gloo_timers::future::TimeoutFuture::new(delay).await;
                                }
                                None => return Err(error.to_string()),
                            },
                        }
                    };
                    let chunks = chunks_from_le_bytes(&bytes, batch.len())?;
                    for ((_, claim), words) in batch.into_iter().zip(chunks) {
                        claim.complete(words);
                    }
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
        if !cache.wait_fetch(&request).await || cache.get(&request).is_none() {
            return Err(format!(
                "shared chunk fetch ended without inserting chunk {}",
                request.chunk_index
            ));
        }
    }
    Ok(())
}
