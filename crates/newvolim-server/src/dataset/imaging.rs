use crate::catalog::discovery::zarr_asset_path;
use crate::dataset::context::DatasetSessionRouteState;
use crate::http::limits::MAX_ZARR_ASSET_BYTES;
use crate::http::{error::CanonicalApiError, response::BinaryRouteResponse};
use crate::server_services::scoped_blocking;
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderValue, StatusCode},
    Json,
};
use newvolim_api_contracts::domains::render as endpoints;
use newvolim_portable::{
    render::{
        slices::{portable_plane_line_profile, portable_xy_crop_rgba},
        transfer::ChannelStateInputExt,
    },
    session::LocalSession,
};
use newvolim_protocol::{OrthogonalPlane, TileDisplayRecipe};
use std::collections::HashSet;

pub(crate) const XY_TILE_EDGE: u32 = 512;

const MAX_PROFILE_SAMPLES: usize = 1024;
pub(crate) fn apply_tile_recipe(
    session: &mut LocalSession,
    recipe: Option<&TileDisplayRecipe>,
) -> Result<(), String> {
    let Some(recipe) = recipe else {
        return Ok(());
    };
    let requested_order = recipe.layers.iter().map(|l| l.layer_id).collect::<Vec<_>>();
    for layer in &recipe.layers {
        if let Some(revision) = layer.source_revision.as_deref() {
            let source = session
                .layer_channels()
                .into_iter()
                .find(|s| s.layer_id == layer.layer_id)
                .ok_or("tile source is absent")?;
            if source.source_revision != revision {
                return Err("tile source revision changed".into());
            }
        }
        if let Some(pose) = layer.placement {
            session
                .set_image_layer_placement(newvolim_scene::LayerId(layer.layer_id), pose)
                .map_err(|e| e.to_string())?;
        }
        session
            .set_layer_visible(newvolim_scene::LayerId(layer.layer_id), layer.visible)
            .map_err(|error| error.to_string())?;
        for channel in &layer.channels {
            let source_index = usize::try_from(channel.source_index)
                .map_err(|_| "channel index exceeds this platform")?;
            session
                .set_channel_state(
                    newvolim_scene::LayerId(layer.layer_id),
                    source_index,
                    channel.state.clone().into_state()?,
                )
                .map_err(|error| error.to_string())?;
        }
    }
    if requested_order.len() == session.layer_channels().len() {
        let unique = requested_order.iter().copied().collect::<HashSet<_>>();
        if unique.len() != requested_order.len() {
            return Err("image recipe contains duplicate instances".into());
        }
        for (target, id) in requested_order.into_iter().enumerate() {
            for _ in 0..session.layer_channels().len() {
                let current = session
                    .layer_channels()
                    .iter()
                    .position(|l| l.layer_id == id)
                    .ok_or("recipe image is absent")?;
                if current == target {
                    break;
                }
                session
                    .move_image_layer(
                        newvolim_scene::LayerId(id),
                        if current > target { -1 } else { 1 },
                    )
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

/// A whole-field miniature. Rendering is deliberately separate from plate metadata so opening
/// the file browser or plate layout never reads image chunks. The browser requests these images
/// lazily for visible wells and its HTTP cache reuses them across plate visits.
pub(crate) async fn dataset_thumbnail(
    State(state): State<DatasetSessionRouteState>,
    AxumPath(dataset): AxumPath<String>,
    Query(query): Query<endpoints::ThumbnailQuery>,
) -> Result<BinaryRouteResponse<endpoints::DatasetsThumbnail>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let sessions = state.resolver.sessions();
    let side = query.side.unwrap_or(144).clamp(48, 512);
    let png = scoped_blocking(move || {
        let session = sessions.session_for(&dataset, &root)?;
        let shape = session
            .summary()
            .voxel_shape_xyz
            .ok_or_else(|| "dataset has no spatial shape".to_owned())?;
        let z = u32::try_from(shape[2] / 2).unwrap_or(u32::MAX);
        let crop = portable_xy_crop_rgba(
            &session,
            z,
            [0.0, 0.0, shape[0] as f64, shape[1] as f64],
            side,
        )?;
        let frame = palace_png::RgbaFrame::new(crop.width, crop.height, crop.rgba)
            .map_err(|error| error.to_string())?;
        Ok::<_, String>(palace_png::encode_rgba(&frame))
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "thumbnail task failed".to_owned(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    BinaryRouteResponse::<endpoints::DatasetsThumbnail>::from_parts(
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=86400"),
            ),
        ],
        png,
    )
}

pub(crate) fn parse_profile_channels(encoded: &str) -> Result<Vec<usize>, String> {
    let mut channels = encoded
        .split(',')
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .parse::<usize>()
                .map_err(|_| format!("invalid profile channel {value:?}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    channels.sort_unstable();
    channels.dedup();
    if channels.is_empty() {
        return Err("profile needs at least one channel".into());
    }
    Ok(channels)
}

pub(crate) async fn dataset_plane_profile(
    State(state): State<DatasetSessionRouteState>,
    AxumPath((dataset, plane)): AxumPath<(String, String)>,
    Query(query): Query<endpoints::PlaneProfileQuery>,
) -> Result<Json<newvolim_protocol::LineProfile>, CanonicalApiError> {
    let plane = OrthogonalPlane::from_route_token(&plane).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "plane must be xy, xz, or yz".to_owned(),
        )
    })?;
    let root = state.resolver.resolve_dataset(&dataset)?;
    let channels = parse_profile_channels(&query.channels)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let sessions = state.resolver.sessions();
    let profile = scoped_blocking(move || {
        let session = sessions.session_for(&dataset, &root)?;
        portable_plane_line_profile(
            &session,
            plane,
            query.level,
            [query.u0, query.v0],
            [query.u1, query.v1],
            query.cut,
            &channels,
            MAX_PROFILE_SAMPLES,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "profile task failed".to_owned(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    Ok(Json(profile))
}

pub(crate) async fn dataset_spectrum(
    State(state): State<DatasetSessionRouteState>,
    AxumPath(dataset): AxumPath<String>,
    Json(query): Json<endpoints::SpectrumQuery>,
) -> Result<Json<endpoints::SpectrumResponse>, CanonicalApiError> {
    use std::{process::Stdio, time::Duration};
    use tokio::{io::AsyncWriteExt, process::Command, sync::Semaphore};

    static QUERIES: Semaphore = Semaphore::const_new(2);
    let fail = |status, message: &str| CanonicalApiError::new(status, message.into());
    if query.pixel.is_some() == query.geometry.is_some() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "Choose one pixel or one region",
        ));
    }
    let root = state.resolver.resolve_dataset(&dataset)?;
    let helper = std::env::var_os("ROZT_SPECTRUM_HELPER").ok_or_else(|| {
        fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "Spectral queries are not configured on this server",
        )
    })?;
    let python = std::env::var_os("ROZT_SPECTRUM_PYTHON").unwrap_or_else(|| "python3".into());
    let _permit = QUERIES
        .try_acquire()
        .map_err(|_| fail(StatusCode::TOO_MANY_REQUESTS, "Spectral queries are busy"))?;
    let request = serde_json::to_vec(&query)
        .map_err(|_| fail(StatusCode::BAD_REQUEST, "Invalid spectrum query"))?;
    if request.len() > 256 * 1024 {
        return Err(fail(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Spectrum region is too large",
        ));
    }
    let roots = std::env::join_paths(state.resolver.local_source_roots()).map_err(|_| {
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Cannot pass local source roots to spectrum helper",
        )
    })?;
    let output = tokio::time::timeout(Duration::from_secs(30), async {
        let mut child = Command::new(python)
            .arg(helper)
            .arg(root)
            .env("ROZT_SPECTRUM_ALLOWED_ROOTS", roots)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("Missing helper input"))?;
        input.write_all(&request).await?;
        drop(input);
        child.wait_with_output().await
    })
    .await
    .map_err(|_| fail(StatusCode::GATEWAY_TIMEOUT, "Spectrum query timed out"))?
    .map_err(|error| {
        eprintln!("Cannot run spectrum helper: {error}");
        fail(StatusCode::INTERNAL_SERVER_ERROR, "Spectrum helper failed")
    })?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        let detail = match message.lines().next() {
            Some(line) if !line.starts_with("Traceback") && !line.contains('/') => line,
            _ => "The dataset could not provide this spectrum",
        };
        return Err(fail(StatusCode::BAD_REQUEST, detail));
    }
    serde_json::from_slice(&output.stdout)
        .map(Json)
        .map_err(|_| {
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Invalid spectrum helper response",
            )
        })
}

/// Serve a configured dataset asset without exposing its local path. This is intentionally a
/// narrow byte transport: NGFF metadata interpretation and codec selection stay in the browser
/// client, while source authorization remains at the server boundary.
pub(crate) async fn read_zarr_asset(
    State(state): State<DatasetSessionRouteState>,
    AxumPath((dataset, asset)): AxumPath<(String, String)>,
) -> Result<BinaryRouteResponse<endpoints::DatasetZarr>, CanonicalApiError> {
    let root = state.resolver.resolve_dataset(&dataset)?;
    let path = zarr_asset_path(&root, &asset)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    let metadata = std::fs::metadata(&path).map_err(|_| {
        (
            StatusCode::NOT_FOUND,
            "Zarr asset does not exist".to_owned(),
        )
    })?;
    if !metadata.is_file() {
        return Err(CanonicalApiError::new(
            StatusCode::NOT_FOUND,
            "Zarr asset is not a file".to_owned(),
        ));
    }
    if metadata.len() > MAX_ZARR_ASSET_BYTES {
        return Err(CanonicalApiError::from((
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("Zarr asset exceeds {MAX_ZARR_ASSET_BYTES}-byte service limit"),
        )));
    }
    let bytes = scoped_blocking(move || std::fs::read(path))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Zarr read task failed".to_owned(),
            )
        })?
        .map_err(|_| {
            (
                StatusCode::NOT_FOUND,
                "Zarr asset could not be read".to_owned(),
            )
        })?;
    let content_type = if asset.ends_with("zarr.json") {
        HeaderValue::from_static("application/json")
    } else {
        HeaderValue::from_static("application/octet-stream")
    };
    BinaryRouteResponse::<endpoints::DatasetZarr>::from_parts(
        [(header::CONTENT_TYPE, content_type)],
        bytes,
    )
}
