use crate::identity::{AnnotationId, LayerId, PhysicalVec3};
use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub enum SceneError {
    DuplicateLayerId(LayerId),
    MissingLayer(LayerId),
    DuplicateLabelValue(u32),
    DuplicateAnnotationId(AnnotationId),
    InvalidOpacity(f32),
    InvalidScale(PhysicalVec3),
    InvalidTranslation(PhysicalVec3),
    InvalidPlacement(String),
    InvalidWindow { start: f64, end: f64 },
    InvalidAnnotationCoordinate,
    InvalidAnnotationBasis,
    InvalidAnnotationMesh,
    InvalidMeshAsset(String),
    TooFewAnnotationPoints,
}

impl fmt::Display for SceneError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateLayerId(id) => write!(formatter, "duplicate layer id {}", id.0),
            Self::MissingLayer(id) => write!(formatter, "scene has no layer {}", id.0),
            Self::DuplicateLabelValue(value) => {
                write!(formatter, "duplicate label palette value {value}")
            }
            Self::DuplicateAnnotationId(id) => {
                write!(formatter, "duplicate annotation id {}", id.0)
            }
            Self::InvalidOpacity(opacity) => write!(formatter, "invalid opacity {opacity}"),
            Self::InvalidScale(scale) => write!(formatter, "invalid physical scale {scale:?}"),
            Self::InvalidTranslation(translation) => {
                write!(formatter, "invalid physical translation {translation:?}")
            }
            Self::InvalidPlacement(message) => {
                write!(formatter, "invalid rigid placement: {message}")
            }
            Self::InvalidWindow { start, end } => {
                write!(formatter, "invalid channel window [{start}, {end}]")
            }
            Self::InvalidAnnotationCoordinate => {
                write!(formatter, "annotation coordinates must be finite")
            }
            Self::InvalidAnnotationBasis => write!(
                formatter,
                "rectangle and ellipse axes must be finite, non-zero, and non-collinear"
            ),
            Self::InvalidAnnotationMesh => write!(
                formatter,
                "mesh requires finite nondegenerate indexed triangles (at most 4096 vertices and 1024 faces)"
            ),
            Self::InvalidMeshAsset(message) => write!(formatter, "invalid mesh asset: {message}"),
            Self::TooFewAnnotationPoints => {
                write!(formatter, "annotation geometry has too few points")
            }
        }
    }
}

impl std::error::Error for SceneError {}
