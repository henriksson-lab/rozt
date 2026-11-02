// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use crate::SceneError;
use serde::{Deserialize, Serialize};

/// Display interval in native sample units.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct ChannelWindow {
    pub start: f64,
    pub end: f64,
}

impl ChannelWindow {
    pub fn new(start: f64, end: f64) -> Result<Self, SceneError> {
        if !start.is_finite() || !end.is_finite() || start > end {
            return Err(SceneError::InvalidWindow { start, end });
        }
        Ok(Self { start, end })
    }
}
