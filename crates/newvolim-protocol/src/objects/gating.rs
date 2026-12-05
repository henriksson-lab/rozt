//! Reusable object-population gate definitions.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackStat {
    Mean,
    Min,
    Max,
    First,
    Last,
    Delta,
    Length,
}

impl TrackStat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mean => "mean",
            Self::Min => "min",
            Self::Max => "max",
            Self::First => "first",
            Self::Last => "last",
            Self::Delta => "delta",
            Self::Length => "length",
        }
    }
}

impl std::fmt::Display for TrackStat {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl std::str::FromStr for TrackStat {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "mean" => Ok(Self::Mean),
            "min" => Ok(Self::Min),
            "max" => Ok(Self::Max),
            "first" => Ok(Self::First),
            "last" => Ok(Self::Last),
            "delta" => Ok(Self::Delta),
            "length" => Ok(Self::Length),
            _ => Err(format!("unknown track statistic {value:?}")),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GateDefinition {
    #[serde(
        default,
        deserialize_with = "crate::render::wire::deserialize_gate_clauses"
    )]
    pub all: Vec<GateClause>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(untagged)]
pub enum GateClause {
    Range { range: RangeGate },
    Polygon { polygon: PolygonGate },
    Frame { frame: FrameGate },
    Track { track: TrackGate },
    Categories { categories: CategoryGate },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CategoryGate {
    pub column: String,
    #[serde(default, deserialize_with = "crate::render::wire::deserialize_gate_categories")]
    pub excluded: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "crate::render::wire::deserialize_included_categories")]
    pub included: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TrackGate {
    #[serde(default)]
    pub column: String,
    pub stat: TrackStat,
    pub min: f64,
    pub max: f64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FrameGate {
    pub t: u32,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RangeGate {
    pub column: String,
    pub min: f64,
    pub max: f64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PolygonGate {
    pub x: String,
    pub y: String,
    #[serde(deserialize_with = "crate::render::wire::deserialize_gate_vertices")]
    pub vertices: Vec<[f64; 2]>,
}
