//! Application owner for collection-object crop rendering.

use std::path::PathBuf;

use newvolim_portable::{
    render::{slices::portable_xy_crop_rgba, transfer::ChannelStateInputExt},
    session::LocalSession,
};
use newvolim_protocol::{ChannelStateInput, CollectionId, DatasetId, ObjectRef};

use crate::{
    collections::store::CollectionCatalog, server_services::scoped_blocking,
    session_store::SessionStore,
};

fn channel_index(index: u32) -> Result<usize, String> {
    usize::try_from(index).map_err(|_| "channel index exceeds this platform".into())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CollectionCropErrorKind {
    BadRequest,
    Conflict,
    NotFound,
    Internal,
}

#[derive(Debug)]
pub(crate) struct CollectionCropError {
    pub(crate) kind: CollectionCropErrorKind,
    pub(crate) message: String,
}

impl CollectionCropError {
    fn new(kind: CollectionCropErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct CollectionCropApplication {
    catalog: CollectionCatalog,
    sessions: SessionStore,
}

impl CollectionCropApplication {
    pub(crate) fn new(catalog: CollectionCatalog, sessions: SessionStore) -> Self {
        Self { catalog, sessions }
    }

    pub(crate) async fn render(
        &self,
        collection_id: CollectionId,
        query: newvolim_api_contracts::domains::analysis::CollectionObjectCropQuery,
        dataset_root: PathBuf,
    ) -> Result<Vec<u8>, CollectionCropError> {
        let manifest = self
            .catalog
            .manifest(&collection_id)
            .map_err(|message| {
                CollectionCropError::new(CollectionCropErrorKind::Internal, message)
            })?
            .ok_or_else(|| {
                CollectionCropError::new(CollectionCropErrorKind::NotFound, "collection not found")
            })?;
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
        let object = ObjectRef {
            authority,
            dataset_id: DatasetId(query.dataset_id),
            table_id: newvolim_protocol::ObjectTableId(query.table_id),
            identity_domain: newvolim_protocol::IdentityDomain(query.identity_domain),
            object_id: query.object_id,
            timepoint: query.timepoint,
        };
        let located = self
            .catalog
            .locate(&collection_id, &object)
            .map_err(|message| {
                CollectionCropError::new(CollectionCropErrorKind::BadRequest, message)
            })?
            .ok_or_else(|| {
                CollectionCropError::new(CollectionCropErrorKind::NotFound, "collection not found")
            })?;
        if located.source_revision != query.source_revision {
            return Err(CollectionCropError::new(
                CollectionCropErrorKind::Conflict,
                "the collection changed after this crop was requested; select the object again",
            ));
        }
        if manifest.provenance.created_at_ms != query.collection_created_at_ms {
            return Err(CollectionCropError::new(
                CollectionCropErrorKind::Conflict,
                "the collection changed after this crop was requested; reload the collection",
            ));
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
            .ok_or_else(|| {
                CollectionCropError::new(
                    CollectionCropErrorKind::BadRequest,
                    "object source is not in collection",
                )
            })?;
        let side = query.side.clamp(128, 2048);
        if !query.contrast_low.is_finite()
            || !query.contrast_high.is_finite()
            || query.contrast_low < 0.0
            || query.contrast_high > 1.0
            || query.contrast_low >= query.contrast_high
        {
            return Err(CollectionCropError::new(
                CollectionCropErrorKind::BadRequest,
                "crop contrast must be an increasing range inside [0, 1]",
            ));
        }
        let contrast = [query.contrast_low, query.contrast_high];
        let invert = query.invert;
        let sessions = self.sessions.clone();
        let dataset = object.dataset_id.0.clone();
        scoped_blocking(move || {
            let mut session = sessions.session_for(&dataset, &dataset_root)?;
            apply_display_recipe(&mut session, &manifest, &object.dataset_id)?;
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
            let crop_policy = display_recipe(&manifest, &object.dataset_id)
                .map(|recipe| recipe.crop.clone())
                .unwrap_or_default();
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
            let crop = auto_contrast_crop(&mut session, z, bounds, side, contrast, invert)?;
            let frame = palace_png::RgbaFrame::new(crop.width, crop.height, crop.rgba)
                .map_err(|error| error.to_string())?;
            Ok::<_, String>(palace_png::encode_rgba(&frame))
        })
        .await
        .map_err(|_| {
            CollectionCropError::new(
                CollectionCropErrorKind::Internal,
                "collection crop task failed",
            )
        })?
        .map_err(|message| CollectionCropError::new(CollectionCropErrorKind::BadRequest, message))
    }
}

fn auto_contrast_crop(
    session: &mut LocalSession,
    z: u32,
    bounds: [f64; 4],
    side: u32,
    contrast: [f64; 2],
    invert: bool,
) -> Result<newvolim_portable::render::model::PortableXyCrop, String> {
    let Some(layer) = session.layer_channels().into_iter().next() else {
        return Err("source dataset has no image layer".into());
    };
    for channel in layer.channels.iter().filter(|channel| channel.enabled) {
        let mut probe = session.clone();
        for candidate in &layer.channels {
            probe
                .set_channel_state(
                    newvolim_scene::LayerId(layer.layer_id),
                    channel_index(candidate.source_index)?,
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
            let level = span / 255.0;
            probe_window = [estimate[0] - level, estimate[1] + level];
            probe
                .set_channel_state(
                    newvolim_scene::LayerId(layer.layer_id),
                    channel_index(channel.source_index)?,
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
                channel_index(channel.source_index)?,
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

fn display_recipe<'a>(
    manifest: &'a newvolim_protocol::CollectionManifest,
    dataset: &DatasetId,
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

fn apply_display_recipe(
    session: &mut LocalSession,
    manifest: &newvolim_protocol::CollectionManifest,
    dataset: &DatasetId,
) -> Result<(), String> {
    let Some(recipe) = display_recipe(manifest, dataset) else {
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
                channel_index(channel.source_index)?,
                state.into_state()?,
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}
