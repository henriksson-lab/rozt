use crate::transport::core::{dataset_route_path, route_path, websocket_target};
use newvolim_api_contracts::domains::render as endpoints;
use newvolim_protocol::{LayerChannelSummary, OrthogonalPlane};

pub(crate) fn api_origin(
    location_protocol: &str,
    location_origin: &str,
    entered: &str,
) -> Result<String, String> {
    let raw = entered.trim();
    let candidate = if raw.is_empty() {
        if location_protocol == "http:" || location_protocol == "https:" {
            location_origin.to_owned()
        } else {
            return Err("this page has no HTTP origin; enter the server URL".into());
        }
    } else {
        raw.to_owned()
    };
    let (scheme, rest) = candidate
        .split_once("://")
        .ok_or_else(|| format!("{candidate:?} is not an http(s) URL"))?;
    if scheme != "http" && scheme != "https" {
        return Err("the server URL must use http: or https:".into());
    }
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() || host.contains('?') || host.contains('#') || host.contains('@') {
        return Err(format!("{candidate:?} has no plain host"));
    }
    Ok(format!("{scheme}://{host}"))
}

/// The frame socket for an origin: same host, `ws`/`wss`.
pub(crate) fn frames_socket_url(origin: &str) -> String {
    let empty = newvolim_protocol::NoParameters {};
    scoped_url(
        websocket_target::<endpoints::FrameSocket>(origin, &empty, &empty)
            .expect("frame WebSocket route")
            .to_string(),
    )
}

/// Keep a source-aligned tile near one physical screen tile across zoom levels. At ordinary
/// pyramid scales 512px tiles minimize requests; once level zero is magnified, smaller tiles
/// prevent one request from reading and encoding a large off-screen area.

pub(crate) fn plane_profile_url(
    origin: &str,
    dataset: &str,
    plane: OrthogonalPlane,
    level: u32,
    from: [f64; 2],
    to: [f64; 2],
    cut: f64,
    channels: &[usize],
) -> String {
    let channels = channels
        .iter()
        .map(usize::to_string)
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{}?level={level}&u0={}&v0={}&u1={}&v1={}&cut={cut}&channels={channels}",
        route_path::<endpoints::DatasetPlaneProfile>(
            origin,
            &endpoints::DatasetPlanePath {
                dataset: dataset.into(),
                plane: plane.route_token().into()
            }
        ),
        from[0],
        from[1],
        to[0],
        to[1]
    )
}

/// Choose the coarsest pyramid level that still provides one source pixel per physical screen
/// pixel. If even level zero is undersampled, keep level zero and let the browser enlarge it.

pub(crate) fn layers_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::DisplayLayerAdd>(origin, dataset)
}

pub(crate) fn layers_state_url(origin: &str, dataset: &str) -> String {
    format!("{}/state", layers_url(origin, dataset))
}

pub(crate) fn settings_url(origin: &str, dataset: &str) -> String {
    format!(
        "{origin}{}",
        newvolim_api_contracts::render_path::<endpoints::GetSceneSettings>(
            &endpoints::DatasetPath {
                dataset: dataset.into()
            }
        )
        .expect("settings path contract")
    )
}

/// The depth slider is logarithmic: position log10(0.05)..2 is scale 0.05..100.

pub(crate) fn scene_chunks_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::PortableChunks>(origin, dataset)
}

pub(crate) fn layer_source_authorities(
    layers: &[LayerChannelSummary],
    timepoint: u32,
) -> Result<Vec<newvolim_protocol::LayerSourceAuthority>, String> {
    layers
        .iter()
        .filter(|layer| layer.visible)
        .map(|layer| {
            Ok(newvolim_protocol::LayerSourceAuthority {
                layer_id: layer.layer_id,
                source: newvolim_protocol::SourceIdentity {
                    dataset_id: newvolim_protocol::CanonicalDatasetId::new(
                        layer.dataset_id.clone(),
                    )?,
                    publication: layer.publication,
                    source_revision: layer.source_revision.clone(),
                    layer_instance: layer.instance_id.clone(),
                    timepoint,
                },
            })
        })
        .collect()
}

pub(crate) fn source_chunks_url(origin: &str, dataset: &str) -> String {
    dataset_route_path::<endpoints::PortableSourceChunks>(origin, dataset)
}

pub(crate) fn retire_source_stream_url(
    origin: &str,
    dataset: &str,
    render_client: newvolim_protocol::RenderClientId,
    render_stream: newvolim_protocol::RenderStreamId,
    through_generation: Option<u64>,
) -> String {
    let query = serde_urlencoded::to_string(newvolim_protocol::RenderStreamRetireQuery {
        render_client,
        render_stream,
        through_generation,
    })
    .expect("stream retirement query serializes");
    format!(
        "{}?{query}",
        dataset_route_path::<endpoints::PortableSourceStreamRetire>(origin, dataset)
    )
}

/// Little-endian bytes to words; the server's binary routes are whole `u32`s.
pub(crate) fn words_from_le_bytes(bytes: &[u8]) -> Result<Vec<u32>, String> {
    if bytes.len() % 4 != 0 {
        return Err(format!("{} bytes are not whole words", bytes.len()));
    }
    Ok(bytes
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect())
}

/// The chunk route's reply: per chunk a word count then the words, in request order. A uniform
/// chunk may instead be `[UNIFORM_CHUNK_MARKER, count, value]`.
pub(crate) fn chunks_from_le_bytes(bytes: &[u8], expected: usize) -> Result<Vec<Vec<u32>>, String> {
    let words = words_from_le_bytes(bytes)?;
    let mut chunks = Vec::with_capacity(expected);
    let mut at = 0_usize;
    while chunks.len() < expected {
        let count = *words.get(at).ok_or("chunk reply ended before its count")?;
        if count == newvolim_protocol::UNIFORM_CHUNK_MARKER {
            let record = words
                .get(at + 1..at + 3)
                .ok_or("chunk reply ended inside a uniform record")?;
            chunks.push(vec![record[1]; record[0] as usize]);
            at += 3;
            continue;
        }
        let count = count as usize;
        let end = at + 1 + count;
        let body = words
            .get(at + 1..end)
            .ok_or("chunk reply ended inside a chunk")?;
        chunks.push(body.to_vec());
        at = end;
    }
    if at != words.len() {
        return Err("chunk reply has trailing words".into());
    }
    Ok(chunks)
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static VIEW_SESSION: std::cell::RefCell<String> = const {
        std::cell::RefCell::new(String::new())
    };
    static RENDER_CLIENT: std::cell::Cell<Option<newvolim_protocol::RenderClientId>> =
        const { std::cell::Cell::new(None) };
}

/// Server-issued scope unique to this page connection. Source identity is independent of it.
#[cfg(target_arch = "wasm32")]
pub(crate) fn view_scope() -> String {
    VIEW_SESSION.with(|token| token.borrow().clone())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn install_view_scope(scope: &newvolim_protocol::ViewSessionId) {
    VIEW_SESSION.with(|token| *token.borrow_mut() = scope.as_str().to_owned());
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn install_render_client(client: newvolim_protocol::RenderClientId) {
    RENDER_CLIENT.with(|slot| slot.set(Some(client)));
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn render_client() -> Option<newvolim_protocol::RenderClientId> {
    RENDER_CLIENT.with(std::cell::Cell::get)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn install_view_scope(_scope: &newvolim_protocol::ViewSessionId) {}
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn install_render_client(_client: newvolim_protocol::RenderClientId) {}
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn render_client() -> Option<newvolim_protocol::RenderClientId> {
    None
}
pub(crate) fn scoped_url(url: String) -> String {
    #[cfg(target_arch = "wasm32")]
    {
        let separator = if url.contains('?') { '&' } else { '?' };
        format!("{url}{separator}viewScope={}", view_scope())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        url
    }
}

/// The source manifest lists hidden channels, but pixel I/O admits only channels contributing
/// to the current frame.
pub(crate) fn raw_plane_channel_enabled(
    layers: &[LayerChannelSummary],
    layer_id: u64,
    source_index: u32,
) -> bool {
    layers
        .iter()
        .find(|layer| layer.layer_id == layer_id && layer.visible)
        .is_some_and(|layer| {
            layer
                .channels
                .iter()
                .any(|channel| channel.source_index as u32 == source_index && channel.enabled)
        })
}
