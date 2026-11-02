//! Headless tracking selection, trail and series state.

use crate::api::{BandResponse, ObjectSummary, TrackDetail, TrackSeries, TrackingSummary};
use crate::app::feature_store::Label3dMode;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TrackScope {
    #[default]
    Track,
    Ancestors,
    Descendants,
    Lineage,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrackSelection {
    pub objects: String,
    pub track_id: u64,
    pub detail: Option<TrackDetail>,
    pub scope: TrackScope,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TrailSpan {
    #[default]
    Recent,
    WholeTracks,
    WholeMovie,
}

const WHOLE_SERIES: u32 = 100_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrailSettings {
    pub enabled: bool,
    pub in_3d: bool,
    pub back: u32,
    pub forward: u32,
    pub drift: bool,
    pub selected_only: bool,
    pub span: TrailSpan,
}

impl TrailSettings {
    pub fn window(&self) -> (u32, u32) {
        if self.selected_only || self.span != TrailSpan::Recent {
            (WHOLE_SERIES, WHOLE_SERIES)
        } else {
            (self.back, self.forward)
        }
    }

    pub fn any_time(&self) -> bool {
        !self.selected_only && self.span == TrailSpan::WholeMovie
    }

    pub fn max_tracks(&self) -> u32 {
        if self.any_time() {
            10_000
        } else {
            2_000
        }
    }
}

impl Default for TrailSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            in_3d: false,
            back: 5,
            forward: 0,
            drift: true,
            selected_only: false,
            span: TrailSpan::Recent,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SeriesMode {
    #[default]
    Track,
    Lineage,
    Population,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SeriesState {
    pub mode: SeriesMode,
    pub column: Option<String>,
    pub lines: Vec<TrackSeries>,
    pub band: Option<BandResponse>,
    pub loading: bool,
    pub error: Option<String>,
}

pub type TrackingLabelStyles = Vec<(String, bool, bool, Label3dMode, Label3dMode)>;

pub fn is_identity_column(
    name: &str,
    summary: &ObjectSummary,
    tracking: &[TrackingSummary],
) -> bool {
    summary.identity_column.as_deref() == Some(name)
        || matches!(
            name,
            "track_id" | "parent_track_id" | "first_id" | "last_id" | "label_id" | "detection_id"
        )
        || tracking
            .iter()
            .any(|set| set.detections == summary.name && set.track_column == name)
}

#[cfg(test)]
mod tests {
    use super::{TrailSettings, TrailSpan, WHOLE_SERIES};

    #[test]
    fn trail_request_policy_is_independent_of_presentation() {
        let mut settings = TrailSettings::default();
        assert_eq!(settings.window(), (5, 0));
        assert!(!settings.any_time());
        settings.span = TrailSpan::WholeMovie;
        assert_eq!(settings.window(), (WHOLE_SERIES, WHOLE_SERIES));
        assert!(settings.any_time());
        assert_eq!(settings.max_tracks(), 10_000);
    }
}
