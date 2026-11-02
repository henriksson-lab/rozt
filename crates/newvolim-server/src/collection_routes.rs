use crate::catalog::lifecycle::context::CatalogContext;
use crate::catalog::lifecycle::snapshot::persist_catalog_generation;
use crate::catalog::routes::catalog_service;
use crate::collection_store::CollectionQueryEngine;
use crate::{
    app_state::AppState,
    dataset::metadata::{protocol_metadata_document, resolved_image_group},
    http::{error::CanonicalApiError, response::BinaryRouteResponse},
    server_services::scoped_blocking,
    view_routes::object_table_revision,
};
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderValue, StatusCode},
    Json,
};
use newvolim_api_contracts::endpoints;
use newvolim_portable::{
    routes::{portable_xy_crop_rgba, ChannelStateInput, ChannelStateInputExt},
    session::LocalSession,
};
use newvolim_protocol::CatalogScanMode;

pub(super) async fn list_collections(
    State(state): State<AppState>,
) -> Result<Json<Vec<newvolim_protocol::CollectionSummary>>, CanonicalApiError> {
    state
        .collection_catalog()?
        .summaries()
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))
}

pub(super) async fn get_collection(
    State(state): State<AppState>,
    AxumPath(endpoints::CollectionPath { id }): AxumPath<endpoints::CollectionPath>,
) -> Result<Json<newvolim_protocol::CollectionManifest>, CanonicalApiError> {
    state
        .collection_catalog()?
        .manifest(&newvolim_protocol::CollectionId(id))
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?
        .map(Json)
        .ok_or_else(|| CanonicalApiError::new(StatusCode::NOT_FOUND, "collection not found".into()))
}

pub(super) async fn refresh_collection_metadata(
    State(state): State<AppState>,
    AxumPath(endpoints::CollectionPath { id }): AxumPath<endpoints::CollectionPath>,
) -> Result<Json<newvolim_protocol::CollectionManifest>, CanonicalApiError> {
    let worker = state.clone();
    scoped_blocking(move || {
        let _gate = worker
            .catalog_scan
            .gate
            .lock()
            .map_err(|_| "catalog gate failed".to_owned())?;
        let current = worker
            .catalog_snapshot()
            .map_err(CanonicalApiError::into_message)?;
        let catalog = current.collections.detached_generation()?;
        let manifest =
            catalog.refresh_image_metadata(&newvolim_protocol::CollectionId(id), |dataset| {
                let root = worker
                    .resolve_dataset(dataset)
                    .map_err(CanonicalApiError::into_message)?;
                let image_group = resolved_image_group(&root)?;
                let snapshot = blockflow::image_metadata::read_image_metadata(&image_group)
                    .map_err(|error| error.to_string())?;
                Ok((
                    snapshot.revision,
                    protocol_metadata_document(snapshot.document).properties,
                ))
            })?;
        let Some(manifest) = manifest else {
            return Ok(None);
        };
        let mut next = (*current).clone();
        next.collections = catalog;
        next.revision = current.revision.saturating_add(1);
        persist_catalog_generation(&CatalogContext::from_state(&worker), &next)?;
        worker
            .install_catalog(next)
            .map_err(CanonicalApiError::into_message)?;
        if let Ok(mut status) = worker.catalog_scan.status.write() {
            status.catalog_revision = current.revision.saturating_add(1);
        }
        Ok(Some(manifest))
    })
    .await
    .map_err(|error| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?
    .map(Json)
    .ok_or_else(|| CanonicalApiError::new(StatusCode::NOT_FOUND, "collection not found".into()))
}

pub(super) async fn get_collection_embedding(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::CollectionEmbeddingPath>,
    Query(query): Query<newvolim_api_contracts::endpoints::EmbeddingLimitQuery>,
) -> Result<Json<newvolim_protocol::EmbeddingSample>, CanonicalApiError> {
    let id = path.id;
    let embedding_id = path.embedding_id;
    let catalog = state.collection_catalog()?;
    scoped_blocking(move || {
        catalog.embedding_sample(
            &newvolim_protocol::CollectionId(id),
            &newvolim_protocol::EmbeddingId(embedding_id),
            query.limit,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "embedding query task failed".into(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?
    .map(Json)
    .ok_or_else(|| CanonicalApiError::new(StatusCode::NOT_FOUND, "collection not found".into()))
}

pub(super) async fn query_collection_embedding(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::CollectionPath>,
    Json(request): Json<newvolim_protocol::CollectionEmbeddingQuery>,
) -> Result<Json<newvolim_protocol::EmbeddingSample>, CanonicalApiError> {
    let id = path.id;
    let catalog = state.collection_catalog()?;
    scoped_blocking(move || catalog.embedding(&newvolim_protocol::CollectionId(id), &request))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "collection query task failed".into(),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?
        .map(Json)
        .ok_or_else(|| CanonicalApiError::new(StatusCode::NOT_FOUND, "collection not found".into()))
}

pub(super) async fn query_collection_histogram(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::CollectionPath>,
    Json(request): Json<newvolim_protocol::CollectionHistogramRequest>,
) -> Result<Json<newvolim_protocol::CollectionHistogram>, CanonicalApiError> {
    let id = path.id;
    let catalog = state.collection_catalog()?;
    scoped_blocking(move || catalog.histogram(&newvolim_protocol::CollectionId(id), &request))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "histogram query task failed".into(),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?
        .map(Json)
        .ok_or_else(|| CanonicalApiError::new(StatusCode::NOT_FOUND, "collection not found".into()))
}

pub(super) async fn lookup_collection_objects(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::CollectionPath>,
    Json(request): Json<newvolim_protocol::ObservationLookupRequest>,
) -> Result<Json<Vec<newvolim_protocol::LocatedObject>>, CanonicalApiError> {
    let id = path.id;
    if request.objects.len() > 1_000 {
        return Err(CanonicalApiError::from((
            StatusCode::PAYLOAD_TOO_LARGE,
            "at most 1000 objects may be resolved at once".into(),
        )));
    }
    let catalog = state.collection_catalog()?;
    let roots = request
        .objects
        .iter()
        .map(|object| {
            state
                .resolve_features(&object.dataset_id.0)
                .map(|root| (object.clone(), root))
        })
        .collect::<Result<Vec<_>, _>>()?;
    scoped_blocking(move || {
        let id = newvolim_protocol::CollectionId(id);
        roots
            .into_iter()
            .map(|(object, root)| {
                let mut located = catalog
                    .lookup(&id, &object)?
                    .ok_or_else(|| format!("object {} was not found", object.object_id))?;
                located.stale = object_table_revision(&root, &object.table_id.0)
                    .map(|revision| revision != located.source_revision)
                    .unwrap_or(true);
                Ok(located)
            })
            .collect::<Result<Vec<_>, String>>()
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "object lookup task failed".into(),
        )
    })?
    .map(Json)
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))
}

pub(super) async fn get_collection_object_crop(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<newvolim_api_contracts::endpoints::CollectionPath>,
    Query(query): Query<newvolim_api_contracts::endpoints::CollectionObjectCropQuery>,
) -> Result<BinaryRouteResponse<endpoints::CollectionsObjectCrop>, CanonicalApiError> {
    let id = path.id;
    let collection_id = newvolim_protocol::CollectionId(id);
    let catalog = state.collection_catalog()?;
    let manifest = catalog
        .manifest(&collection_id)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?
        .ok_or((StatusCode::NOT_FOUND, "collection not found".into()))?;
    let authority = manifest
        .sources
        .iter()
        .find(|source| {
            source.dataset_id.0 == query.dataset_id
                && source.table_id.0 == query.table_id
                && source.identity_domain.0 == query.identity_domain
                && source.revision == query.source_revision
        })
        .and_then(|source| source.authority.clone());
    let object = newvolim_protocol::ObjectRef {
        authority,
        dataset_id: newvolim_protocol::DatasetId(query.dataset_id),
        table_id: newvolim_protocol::ObjectTableId(query.table_id),
        identity_domain: newvolim_protocol::IdentityDomain(query.identity_domain),
        object_id: query.object_id,
        timepoint: query.timepoint,
    };
    let located = catalog
        .locate(&collection_id, &object)
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?
        .ok_or((StatusCode::NOT_FOUND, "collection not found".into()))?;
    if located.source_revision != query.source_revision {
        return Err(CanonicalApiError::from((
            StatusCode::CONFLICT,
            "the collection changed after this crop was requested; select the object again".into(),
        )));
    }
    if manifest.provenance.created_at_ms != query.collection_created_at_ms {
        return Err(CanonicalApiError::from((
            StatusCode::CONFLICT,
            "the collection changed after this crop was requested; reload the collection".into(),
        )));
    }
    let source = manifest
        .sources
        .iter()
        .find(|source| {
            source.dataset_id == object.dataset_id
                && source.table_id == object.table_id
                && source.identity_domain == object.identity_domain
        })
        .cloned()
        .ok_or((
            StatusCode::BAD_REQUEST,
            "object source is not in collection".into(),
        ))?;
    let dataset = object.dataset_id.0.clone();
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    let side = query.side.clamp(128, 2048);
    if !query.contrast_low.is_finite()
        || !query.contrast_high.is_finite()
        || query.contrast_low < 0.0
        || query.contrast_high > 1.0
        || query.contrast_low >= query.contrast_high
    {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "crop contrast must be an increasing range inside [0, 1]".into(),
        )));
    }
    let contrast = [query.contrast_low, query.contrast_high];
    let invert = query.invert;
    let png = scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        apply_collection_display_recipe(&mut session, &manifest, &object.dataset_id)?;
        if let Some(timepoint) = object.timepoint {
            session
                .set_timepoint(timepoint)
                .map_err(|error| error.to_string())?;
        }
        let mut locator = located.locator;
        let (spacing, _) = session
            .spatial_calibration()
            .map_err(|error| error.to_string())?;
        if source.locator_space == newvolim_protocol::LocatorCoordinateSpace::Physical {
            for axis in 0..3 {
                locator.centroid_xyz[axis] /= spacing[axis];
                locator.bounds_min_xyz[axis] /= spacing[axis];
                locator.bounds_max_xyz[axis] /= spacing[axis];
            }
        }
        let recipe = collection_display_recipe(&manifest, &object.dataset_id);
        let crop_policy = recipe.map(|recipe| recipe.crop.clone()).unwrap_or_default();
        let minimum_width =
            crop_policy.minimum_padding_physical * 2.0 / spacing[0].max(f64::EPSILON);
        let minimum_height =
            crop_policy.minimum_padding_physical * 2.0 / spacing[1].max(f64::EPSILON);
        let center = locator.centroid_xyz;
        let width = (locator.bounds_max_xyz[0] - locator.bounds_min_xyz[0])
            .max(1.0)
            .mul_add(crop_policy.bounds_multiplier, 0.0)
            .max(minimum_width);
        let height = (locator.bounds_max_xyz[1] - locator.bounds_min_xyz[1])
            .max(1.0)
            .mul_add(crop_policy.bounds_multiplier, 0.0)
            .max(minimum_height);
        let extent = width.max(height);
        let bounds = [
            center[0] - extent * 0.5,
            center[1] - extent * 0.5,
            center[0] + extent * 0.5,
            center[1] + extent * 0.5,
        ];
        let z = center[2].round().clamp(0.0, u32::MAX as f64) as u32;
        let crop = auto_contrast_collection_crop(&mut session, z, bounds, side, contrast, invert)?;
        let frame = palace_png::RgbaFrame::new(crop.width, crop.height, crop.rgba)
            .map_err(|error| error.to_string())?;
        Ok::<_, String>(palace_png::encode_rgba(&frame))
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "collection crop task failed".into(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    BinaryRouteResponse::<endpoints::CollectionsObjectCrop>::from_parts(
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

/// Estimate each visible channel's local intensity range from an isolated probe render, then
/// render the crop again from source data. The probe is only a range estimate: the final pass
/// retains the source precision instead of stretching an already quantized PNG in the browser.
/// A probe through a window much wider than the data (e.g. a uint16 dtype-range window over
/// values in the hundreds) has only a few 8-bit levels, so the probe repeats through the
/// narrowed window until the estimate spans most of its levels.
fn auto_contrast_collection_crop(
    session: &mut LocalSession,
    z: u32,
    bounds: [f64; 4],
    side: u32,
    contrast: [f64; 2],
    invert: bool,
) -> Result<newvolim_portable::routes::PortableXyCrop, String> {
    let Some(layer) = session.layer_channels().into_iter().next() else {
        return Err("source dataset has no image layer".into());
    };
    for channel in layer.channels.iter().filter(|channel| channel.enabled) {
        let mut probe = session.clone();
        for candidate in &layer.channels {
            probe
                .set_channel_state(
                    newvolim_scene::LayerId(layer.layer_id),
                    candidate.source_index,
                    ChannelStateInput {
                        enabled: candidate.source_index == channel.source_index,
                        color_srgb: [255, 255, 255],
                        window_start: candidate.window_start,
                        window_end: candidate.window_end,
                        opacity: 1.0,
                        inverted: false,
                    }
                    .into_state()?,
                )
                .map_err(|error| error.to_string())?;
        }
        let mut probe_window = [channel.window_start, channel.window_end];
        let mut estimate = probe_window;
        for _ in 0..4 {
            let probe_crop = portable_xy_crop_rgba(&probe, z, bounds, side)?;
            let Some(fractions) = probe_fractions(&probe_crop.rgba) else {
                break;
            };
            let span = probe_window[1] - probe_window[0];
            estimate = [
                probe_window[0] + fractions[0] * span,
                probe_window[0] + fractions[1] * span,
            ];
            if fractions[1] - fractions[0] >= 0.5 || estimate[1] <= estimate[0] {
                break;
            }
            // widen the narrowed window by one probe level each side so the next
            // percentiles are not clipped at its ends
            let level = span / 255.0;
            probe_window = [estimate[0] - level, estimate[1] + level];
            probe
                .set_channel_state(
                    newvolim_scene::LayerId(layer.layer_id),
                    channel.source_index,
                    ChannelStateInput {
                        enabled: true,
                        color_srgb: [255, 255, 255],
                        window_start: probe_window[0],
                        window_end: probe_window[1],
                        opacity: 1.0,
                        inverted: false,
                    }
                    .into_state()?,
                )
                .map_err(|error| error.to_string())?;
        }
        let estimate_span = estimate[1] - estimate[0];
        let window = [
            estimate[0] + contrast[0] * estimate_span,
            estimate[0] + contrast[1] * estimate_span,
        ];
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer.layer_id),
                channel.source_index,
                ChannelStateInput {
                    enabled: true,
                    color_srgb: channel.color_srgb,
                    window_start: window[0],
                    window_end: window[1],
                    opacity: channel.opacity,
                    inverted: channel.inverted ^ invert,
                }
                .into_state()?,
            )
            .map_err(|error| error.to_string())?;
    }
    portable_xy_crop_rgba(session, z, bounds, side)
}

/// The 1st and 99th percentile of a probe render's intensity (its alpha), as fractions of the
/// probe window; the full range when those are within one level. `None` for a flat probe.
fn probe_fractions(rgba: &[u8]) -> Option<[f64; 2]> {
    let mut alpha = rgba
        .chunks_exact(4)
        .map(|pixel| pixel[3])
        .collect::<Vec<_>>();
    if alpha.len() < 2 {
        return None;
    }
    alpha.sort_unstable();
    let percentile = |numerator: usize| {
        f64::from(alpha[alpha.len().saturating_sub(1) * numerator / 100]) / 255.0
    };
    let mut fractions = [percentile(1), percentile(99)];
    if fractions[1] - fractions[0] < 1.0 / 255.0 {
        fractions = [
            f64::from(alpha[0]) / 255.0,
            f64::from(*alpha.last().unwrap_or(&alpha[0])) / 255.0,
        ];
    }
    (fractions[1] > fractions[0]).then_some(fractions)
}

fn collection_display_recipe<'a>(
    manifest: &'a newvolim_protocol::CollectionManifest,
    dataset: &newvolim_protocol::DatasetId,
) -> Option<&'a newvolim_protocol::ImageDisplayRecipe> {
    let recipe_id = manifest
        .dataset_display_recipes
        .iter()
        .find(|binding| &binding.dataset_id == dataset)?
        .recipe_id
        .clone();
    manifest
        .display_recipes
        .iter()
        .find(|recipe| recipe.id == recipe_id)
}

fn apply_collection_display_recipe(
    session: &mut LocalSession,
    manifest: &newvolim_protocol::CollectionManifest,
    dataset: &newvolim_protocol::DatasetId,
) -> Result<(), String> {
    let Some(recipe) = collection_display_recipe(manifest, dataset) else {
        return Ok(());
    };
    let Some(layer) = session.layer_channels().into_iter().next() else {
        return Err("source dataset has no image layer".into());
    };
    for channel in layer.channels {
        let matched = recipe.channels.iter().find(|candidate| {
            candidate.channel_id.as_deref() == Some(&channel.source_index.to_string())
                || channel.label.as_ref().is_some_and(|label| {
                    candidate
                        .channel_name
                        .iter()
                        .chain(&candidate.fallback_names)
                        .any(|name| name.eq_ignore_ascii_case(label))
                })
        });
        let state = if let Some(candidate) = matched {
            let window = candidate
                .window
                .unwrap_or([channel.window_start, channel.window_end]);
            ChannelStateInput {
                enabled: candidate.visible,
                color_srgb: candidate.color,
                window_start: window[0],
                window_end: window[1],
                opacity: channel.opacity,
                inverted: candidate.inverted,
            }
        } else {
            ChannelStateInput {
                enabled: recipe.channels.is_empty() && channel.enabled,
                color_srgb: channel.color_srgb,
                window_start: channel.window_start,
                window_end: channel.window_end,
                opacity: channel.opacity,
                inverted: channel.inverted,
            }
        };
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer.layer_id),
                channel.source_index,
                state.into_state()?,
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

pub(super) async fn rescan_collections(
    State(state): State<AppState>,
) -> Result<Json<Vec<newvolim_protocol::CollectionSummary>>, CanonicalApiError> {
    // Collections and datasets are one publication. Reusing the unified scan prevents this
    // compatibility endpoint from exposing new collection manifests beside an old dataset map.
    catalog_service(state.clone())
        .rescan_now(false, true, CatalogScanMode::FullAudit)
        .await
        .map_err(crate::catalog::routes::catalog_command_error_to_api)?;
    state
        .collection_catalog()?
        .summaries()
        .map(Json)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))
}
