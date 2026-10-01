//! Shared wire contracts used by both the ROZT server and browser.
//!
//! Query types live here so Rust checks both ends of a request. All public query contracts reject
//! unknown fields: a spelling mismatch must become a visible HTTP 400 rather than silently
//! disabling a filter.

use serde::{Deserialize, Serialize};

pub const DEFAULT_OBJECT_LIMIT: usize = 100_000;

const fn default_object_limit() -> usize {
    DEFAULT_OBJECT_LIMIT
}

const fn default_label_opacity() -> f32 {
    0.65
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ObjectsQuery {
    pub x0: f64,
    pub x1: f64,
    pub y0: f64,
    pub y1: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z0: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z1: Option<f64>,
    #[serde(default = "default_object_limit")]
    pub max: usize,
    #[serde(default)]
    pub toggled_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabelTileQuery {
    /// Explicit browser cache generation. The renderer does not otherwise consume it.
    #[serde(default)]
    pub v: u64,
    #[serde(default)]
    pub outline: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<u64>,
    #[serde(default = "default_label_opacity")]
    pub opacity: f32,
    #[serde(default)]
    pub z: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objects: Option<String>,
    #[serde(default)]
    pub toggled_only: bool,
    /// Explicit cache identity for the durable review state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight_gate: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ObjectOverlayRequest {
    pub name: String,
    pub color: [u8; 3],
    pub bounds: [f64; 6],
    #[serde(default)]
    pub toggled_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_by: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_range: Option<[f64; 2]>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_query_has_one_strict_camel_case_wire_contract() {
        let query = ObjectsQuery {
            x0: 1.0,
            x1: 2.0,
            y0: 3.0,
            y1: 4.0,
            z0: None,
            z1: None,
            max: 50,
            toggled_only: true,
            gate: None,
        };
        let wire = serde_urlencoded::to_string(&query).unwrap();
        assert!(wire.contains("toggledOnly=true"));
        assert!(!wire.contains("toggled_only"));
        assert_eq!(
            serde_urlencoded::from_str::<ObjectsQuery>(&wire).unwrap(),
            query
        );
        assert!(serde_urlencoded::from_str::<ObjectsQuery>(
            "x0=1&x1=2&y0=3&y1=4&toggled_only=true"
        )
        .is_err());
    }

    #[test]
    fn object_overlay_has_one_strict_camel_case_wire_contract() {
        let overlay = ObjectOverlayRequest {
            name: "detections".into(),
            color: [1, 2, 3],
            bounds: [0.0, 10.0, 0.0, 20.0, 0.0, 30.0],
            toggled_only: true,
            gate: Some(r#"{"all":[]}"#.into()),
            color_by: Some(4),
            color_range: Some([2.0, 8.0]),
        };
        let wire = serde_json::to_value(&overlay).unwrap();
        assert_eq!(wire["toggledOnly"], true);
        assert_eq!(wire["colorBy"], 4);
        assert_eq!(wire["colorRange"], serde_json::json!([2.0, 8.0]));
        assert_eq!(
            serde_json::from_value::<ObjectOverlayRequest>(wire).unwrap(),
            overlay
        );
        assert!(
            serde_json::from_value::<ObjectOverlayRequest>(serde_json::json!({
                "name": "detections",
                "color": [1, 2, 3],
                "bounds": [0, 10, 0, 20, 0, 30],
                "toggled_only": true
            }))
            .is_err()
        );
    }

    #[test]
    fn label_cache_fields_are_declared_contract_members() {
        let query = LabelTileQuery {
            v: 9,
            outline: true,
            selected: None,
            opacity: 0.5,
            z: 3,
            table: None,
            column: None,
            min: None,
            max: None,
            objects: Some("cells".into()),
            toggled_only: true,
            review_revision: Some(7),
            gate: None,
            highlight_gate: None,
        };
        let wire = serde_urlencoded::to_string(&query).unwrap();
        assert!(wire.contains("reviewRevision=7"));
        assert_eq!(
            serde_urlencoded::from_str::<LabelTileQuery>(&wire).unwrap(),
            query
        );
    }
}
