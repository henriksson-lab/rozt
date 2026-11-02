use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub enum TransformError {
    CoordinateFieldRequiresSampling,
    DimensionMismatch { expected: usize, actual: usize },
    DimensionUnknown,
    EmptyCoordinateSystem,
    InvalidAffineShape,
    InvalidDimensionMapping,
    NoTransformPath { from: String, to: String },
    NonFiniteValue,
    NonInvertible,
    UnknownCoordinateSystem,
    UnknownLevel(usize),
}

impl fmt::Display for TransformError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CoordinateFieldRequiresSampling => write!(
                formatter,
                "coordinate-field transform requires sampling its referenced array"
            ),
            Self::DimensionMismatch { expected, actual } => {
                write!(
                    formatter,
                    "expected {expected} transform dimensions, got {actual}"
                )
            }
            Self::DimensionUnknown => {
                write!(formatter, "coordinate system has no transform dimension")
            }
            Self::EmptyCoordinateSystem => {
                write!(formatter, "coordinate-system name must not be empty")
            }
            Self::InvalidAffineShape => {
                write!(formatter, "affine matrix must be finite and square")
            }
            Self::InvalidDimensionMapping => write!(
                formatter,
                "byDimension axes must be in range and cover every output exactly once"
            ),
            Self::NoTransformPath { from, to } => {
                write!(formatter, "no transform path from {from} to {to}")
            }
            Self::NonFiniteValue => write!(formatter, "transform values must be finite"),
            Self::NonInvertible => write!(formatter, "affine transform is not invertible"),
            Self::UnknownCoordinateSystem => write!(formatter, "unknown coordinate system"),
            Self::UnknownLevel(level) => write!(formatter, "unknown multiscale level {level}"),
        }
    }
}

impl std::error::Error for TransformError {}
