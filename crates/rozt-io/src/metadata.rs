use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DatasetMetadata {
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub multiscales: Vec<Multiscale>,
    #[serde(default)]
    pub omero: Option<OmeroMetadata>,
    #[serde(default)]
    pub scene: Option<SceneMetadata>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Multiscale {
    /// Legacy 0.4/0.5 axes. For 0.6 documents this is populated from the
    /// intrinsic coordinate system while parsing root metadata.
    #[serde(default)]
    pub axes: Vec<Axis>,
    #[serde(default, rename = "coordinateSystems")]
    pub coordinate_systems: Vec<CoordinateSystem>,
    pub datasets: Vec<MultiscaleDataset>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, rename = "coordinateTransformations")]
    pub coordinate_transformations: Vec<CoordinateTransformation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Axis {
    pub name: String,
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub discrete: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CoordinateSystem {
    pub name: String,
    pub axes: Vec<Axis>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CoordinateSystemRef {
    pub name: String,
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SceneMetadata {
    #[serde(default, rename = "coordinateSystems")]
    pub coordinate_systems: Vec<CoordinateSystem>,
    #[serde(default, rename = "coordinateTransformations")]
    pub coordinate_transformations: Vec<SceneTransformation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneTransformation {
    #[serde(rename = "type")]
    pub kind: String,
    pub input: CoordinateSystemRef,
    pub output: CoordinateSystemRef,
    #[serde(flatten)]
    pub parameters: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MultiscaleDataset {
    pub path: String,
    #[serde(default, rename = "coordinateTransformations")]
    pub coordinate_transformations: Vec<CoordinateTransformation>,
}

/// Legacy NGFF coordinate-transform entries. They are also the operations used by named
/// coordinate-system graph edges below.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum CoordinateTransformation {
    #[serde(rename = "identity")]
    Identity,
    #[serde(rename = "scale")]
    Scale { scale: Vec<f64> },
    #[serde(rename = "translation")]
    Translation { translation: Vec<f64> },
    #[serde(rename = "affine")]
    Affine { matrix: Vec<Vec<f64>> },
    #[serde(rename = "sequence")]
    Sequence {
        transformations: Vec<CoordinateTransformation>,
    },
    #[serde(rename = "coordinates")]
    Coordinates { path: String },
    #[serde(rename = "byDimension")]
    ByDimension {
        transformations: Vec<DimensionTransformation>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DimensionTransformation {
    pub transformation: Box<CoordinateTransformation>,
    #[serde(rename = "inputAxes")]
    pub input_axes: Vec<usize>,
    #[serde(rename = "outputAxes")]
    pub output_axes: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OmeroMetadata {
    #[serde(default)]
    pub channels: Vec<OmeroChannel>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OmeroChannel {
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub window: Option<OmeroWindow>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct OmeroWindow {
    pub start: f64,
    pub end: f64,
    pub min: f64,
    pub max: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArrayInfo {
    pub shape: Vec<u64>,
    pub chunks: Vec<u64>,
    pub dtype: String,
    #[serde(default)]
    pub order: Option<String>,
    #[serde(default)]
    pub compressor: Option<serde_json::Value>,
    /// Zarr v2 `dimension_separator` (`"."` when absent); `None` for a v3 array, whose chunk
    /// key encoding is `default` with a `/` separator as far as this reader is concerned.
    #[serde(default)]
    pub dimension_separator: Option<String>,
    /// Shard (storage object) shape of a Zarr v3 `sharding_indexed` array, whose `chunks` are
    /// then its inner chunks: the smallest independently readable unit, and the unit every
    /// reader of this crate addresses. `None` for an unsharded array.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shard_shape: Option<Vec<u64>>,
}
