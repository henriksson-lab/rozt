//! Typed tracking endpoint construction.

use crate::transport::core::{route_path, route_target, RouteTarget};
use newvolim_api_contracts::endpoints;
use newvolim_protocol::{
    GateDefinition, TrackingBandQuery, TrackingLineageQuery, TrackingOverviewQuery,
    TrackingSeriesQuery, TrackingTrailsQuery, TrailEvent, TrailSegment,
};

pub(crate) fn tracking_base(origin: &str, dataset: &str, objects: &str) -> String {
    let path = route_path::<endpoints::TrackingAnnotations>(
        origin,
        &endpoints::DatasetTrackingPath {
            dataset: dataset.into(),
            objects: objects.into(),
        },
    );
    path.strip_suffix("/annotations")
        .unwrap_or(&path)
        .to_owned()
}

pub(crate) fn tracking_track_url(origin: &str, dataset: &str, objects: &str, track: u64) -> String {
    format!(
        "{origin}{}",
        newvolim_api_contracts::render_path::<endpoints::TrackingTrack>(
            &endpoints::DatasetTrackPath {
                dataset: dataset.into(),
                objects: objects.into(),
                track,
            }
        )
        .expect("tracking track path contract")
    )
}

pub(crate) fn tracking_track_target(
    origin: &str,
    dataset: &str,
    objects: &str,
    track: u64,
) -> Result<RouteTarget<endpoints::TrackingTrack>, String> {
    route_target::<endpoints::TrackingTrack>(
        origin,
        &endpoints::DatasetTrackPath {
            dataset: dataset.into(),
            objects: objects.into(),
            track,
        },
        &newvolim_protocol::NoParameters {},
    )
}

pub(crate) fn tracking_annotations_url(origin: &str, dataset: &str, objects: &str) -> String {
    format!(
        "{origin}{}",
        newvolim_api_contracts::render_path::<endpoints::TrackingAnnotations>(
            &endpoints::DatasetTrackingPath {
                dataset: dataset.into(),
                objects: objects.into(),
            }
        )
        .expect("tracking annotations path contract")
    )
}

pub(crate) fn tracking_annotations_target(
    origin: &str,
    dataset: &str,
    objects: &str,
) -> Result<RouteTarget<endpoints::TrackingAnnotations>, String> {
    route_target::<endpoints::TrackingAnnotations>(
        origin,
        &endpoints::DatasetTrackingPath {
            dataset: dataset.into(),
            objects: objects.into(),
        },
        &newvolim_protocol::NoParameters {},
    )
}

pub(crate) fn tracking_lineage_url(
    origin: &str,
    dataset: &str,
    objects: &str,
    track: u64,
    up: Option<u32>,
    down: Option<u32>,
) -> String {
    let path = newvolim_api_contracts::render_path::<endpoints::TrackingLineage>(
        &endpoints::DatasetTrackPath {
            dataset: dataset.into(),
            objects: objects.into(),
            track,
        },
    )
    .expect("tracking lineage path contract");
    let query = serde_urlencoded::to_string(TrackingLineageQuery { up, down })
        .expect("tracking lineage query contract");
    format!("{origin}{path}?{query}")
}

pub(crate) fn tracking_lineage_target(
    origin: &str,
    dataset: &str,
    objects: &str,
    track: u64,
    up: Option<u32>,
    down: Option<u32>,
) -> Result<RouteTarget<endpoints::TrackingLineage>, String> {
    route_target::<endpoints::TrackingLineage>(
        origin,
        &endpoints::DatasetTrackPath {
            dataset: dataset.into(),
            objects: objects.into(),
            track,
        },
        &TrackingLineageQuery { up, down },
    )
}

pub(crate) fn tracking_overview_url(
    origin: &str,
    dataset: &str,
    objects: &str,
    min_branches: usize,
    bubbles: bool,
    bubble_frames: u32,
) -> String {
    let path = newvolim_api_contracts::render_path::<endpoints::TrackingOverview>(
        &endpoints::DatasetTrackingPath {
            dataset: dataset.into(),
            objects: objects.into(),
        },
    )
    .expect("tracking overview path contract");
    let query = serde_urlencoded::to_string(TrackingOverviewQuery {
        min_branches,
        bubbles,
        bubble_frames,
        limit: 2_000,
    })
    .expect("tracking overview query contract");
    format!("{origin}{path}?{query}")
}

pub(crate) fn tracking_resolve_url(origin: &str, dataset: &str, objects: &str, id: u64) -> String {
    format!(
        "{origin}{}",
        newvolim_api_contracts::render_path::<endpoints::TrackingResolve>(
            &endpoints::DatasetTrackingObjectPath {
                dataset: dataset.into(),
                objects: objects.into(),
                id,
            },
        )
        .expect("tracking resolve path contract")
    )
}

pub(crate) fn tracking_resolve_target(
    origin: &str,
    dataset: &str,
    objects: &str,
    id: u64,
) -> Result<RouteTarget<endpoints::TrackingResolve>, String> {
    route_target::<endpoints::TrackingResolve>(
        origin,
        &endpoints::DatasetTrackingObjectPath {
            dataset: dataset.into(),
            objects: objects.into(),
            id,
        },
        &newvolim_protocol::NoParameters {},
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn tracking_trails_url(
    origin: &str,
    dataset: &str,
    objects: &str,
    t: u32,
    back: u32,
    forward: u32,
    bounds: [f64; 6],
    drift: bool,
    tracks: Option<&[u64]>,
    any_time: bool,
    max: u32,
) -> String {
    let path = newvolim_api_contracts::render_path::<endpoints::TrackingTrails>(
        &endpoints::DatasetTrackingPath {
            dataset: dataset.into(),
            objects: objects.into(),
        },
    )
    .expect("tracking trails path contract");
    let query = serde_urlencoded::to_string(TrackingTrailsQuery {
        t,
        back,
        forward,
        x0: bounds[0],
        x1: bounds[1],
        y0: bounds[2],
        y1: bounds[3],
        z0: Some(bounds[4]),
        z1: Some(bounds[5]),
        drift,
        max: max as usize,
        tracks: tracks.map(|ids| ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",")),
        any_time,
    })
    .expect("tracking trails query contract");
    format!("{origin}{path}?{query}")
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn tracking_trails_target(
    origin: &str,
    dataset: &str,
    objects: &str,
    t: u32,
    back: u32,
    forward: u32,
    bounds: [f64; 6],
    drift: bool,
    tracks: Option<&[u64]>,
    any_time: bool,
    max: u32,
) -> Result<RouteTarget<endpoints::TrackingTrails>, String> {
    route_target::<endpoints::TrackingTrails>(
        origin,
        &endpoints::DatasetTrackingPath {
            dataset: dataset.into(),
            objects: objects.into(),
        },
        &TrackingTrailsQuery {
            t,
            back,
            forward,
            x0: bounds[0],
            x1: bounds[1],
            y0: bounds[2],
            y1: bounds[3],
            z0: Some(bounds[4]),
            z1: Some(bounds[5]),
            drift,
            max: max as usize,
            tracks: tracks.map(|ids| ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",")),
            any_time,
        },
    )
}

pub(crate) fn tracking_series_url(
    origin: &str,
    dataset: &str,
    objects: &str,
    tracks: &[u64],
    column: &str,
) -> String {
    let query = serde_urlencoded::to_string(TrackingSeriesQuery {
        tracks: tracks
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(","),
        column: column.to_owned(),
    })
    .expect("series query serializes");
    let path = newvolim_api_contracts::render_path::<endpoints::TrackingSeries>(
        &endpoints::DatasetTrackingPath {
            dataset: dataset.into(),
            objects: objects.into(),
        },
    )
    .expect("tracking series path contract");
    format!("{origin}{path}?{query}")
}

pub(crate) fn tracking_series_target(
    origin: &str,
    dataset: &str,
    objects: &str,
    tracks: &[u64],
    column: &str,
) -> Result<RouteTarget<endpoints::TrackingSeries>, String> {
    route_target::<endpoints::TrackingSeries>(
        origin,
        &endpoints::DatasetTrackingPath {
            dataset: dataset.into(),
            objects: objects.into(),
        },
        &TrackingSeriesQuery {
            tracks: tracks
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(","),
            column: column.to_owned(),
        },
    )
}

pub(crate) fn tracking_band_url(
    origin: &str,
    dataset: &str,
    objects: &str,
    column: &str,
    t: u32,
    bounds: [f64; 6],
    gate: Option<&GateDefinition>,
) -> String {
    let query = serde_urlencoded::to_string(TrackingBandQuery {
        column: column.to_owned(),
        t,
        x0: bounds[0],
        x1: bounds[1],
        y0: bounds[2],
        y1: bounds[3],
        z0: Some(bounds[4]),
        z1: Some(bounds[5]),
        gate: gate.cloned().map(newvolim_protocol::QueryValueV1),
        lines: 60,
    })
    .expect("band query serializes");
    let path = newvolim_api_contracts::render_path::<endpoints::TrackingBand>(
        &endpoints::DatasetTrackingPath {
            dataset: dataset.into(),
            objects: objects.into(),
        },
    )
    .expect("tracking band path contract");
    format!("{origin}{path}?{query}")
}

pub(crate) fn tracking_band_target(
    origin: &str,
    dataset: &str,
    objects: &str,
    column: &str,
    t: u32,
    bounds: [f64; 6],
    gate: Option<&GateDefinition>,
) -> Result<RouteTarget<endpoints::TrackingBand>, String> {
    route_target::<endpoints::TrackingBand>(
        origin,
        &endpoints::DatasetTrackingPath {
            dataset: dataset.into(),
            objects: objects.into(),
        },
        &TrackingBandQuery {
            column: column.to_owned(),
            t,
            x0: bounds[0],
            x1: bounds[1],
            y0: bounds[2],
            y1: bounds[3],
            z0: Some(bounds[4]),
            z1: Some(bounds[5]),
            gate: gate.cloned().map(newvolim_protocol::QueryValueV1),
            lines: 60,
        },
    )
}

/// Link kind names, as the tracker encodes them.
pub(crate) fn link_kind_name(kind: u8) -> &'static str {
    match kind {
        0 => "continue",
        1 => "divide",
        2 => "merge",
        3 => "gap",
        _ => "link",
    }
}

/// Track start/end reason names, as the tracker encodes them.
pub(crate) fn track_reason_name(reason: u8, start: bool) -> &'static str {
    match (reason, start) {
        (0, true) => "first frame",
        (0, false) => "last frame",
        (1, true) => "appeared",
        (1, false) => "disappeared",
        (2, _) => "frame gap",
        (3, true) => "division",
        (3, false) => "divides",
        (4, true) => "merge",
        (4, false) => "merges",
        _ => "?",
    }
}

/// The trails one slice pane draws.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PaneTrails {
    pub segments: Vec<TrailSegment>,
    pub events: Vec<TrailEvent>,
}
