//! Dataset-local label images, object tables, and atlas metadata.
//!
//! The image renderer treats intensities as floats. Labels deliberately use a separate path so
//! an id above 2^24 is never rounded on its way to picking, outlining, or an atlas lookup.

#[cfg(test)]
use std::path::Path;

#[cfg(test)]
use newvolim_protocol::{FrameGate, GatePlotKind, PolygonGate, RangeGate, TrackGate};
#[cfg(test)]
use ngff_label_map::ScopedId;
use ngff_object_table::{DType as NativeDType, TableReader as NativeTableReader};

mod dense_label_edits;
mod label_map_adapter;
mod label_metadata;
mod measured_features;
mod overlay_loader;
mod review;
mod table_metadata;
pub(crate) mod table_revision;
pub(super) mod tracking;
mod trash;
#[cfg(test)]
use store::labels::segment_map;

#[cfg(test)]
pub(crate) use segment_map::fixture as segment_map_fixture;
#[cfg(test)]
pub(crate) use segment_map::split_fixture as segment_map_split_fixture;

mod model;
#[cfg(test)]
use self::model::{ObjectTable, ReviewDisk, ReviewFlags};
mod operations;
#[cfg(test)]
use operations::decimation_threshold;

#[cfg(test)]
impl ReviewDisk {
    pub(super) fn flags(&self, id: u64, timepoint: Option<u32>) -> ReviewFlags {
        timepoint
            .and_then(|timepoint| {
                self.scoped_states
                    .get(&ScopedId::at_time(timepoint, id))
                    .copied()
            })
            .or_else(|| self.states.get(&id).copied())
            .unwrap_or_default()
    }
}

pub(crate) mod store;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FeatureMutationErrorKind {
    Invalid,
    Conflict,
}

#[derive(Debug)]
pub(crate) struct FeatureMutationError {
    kind: FeatureMutationErrorKind,
    message: String,
}

impl FeatureMutationError {
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self {
            kind: FeatureMutationErrorKind::Invalid,
            message: message.into(),
        }
    }

    pub(crate) fn conflict(message: impl Into<String>) -> Self {
        Self {
            kind: FeatureMutationErrorKind::Conflict,
            message: message.into(),
        }
    }

    pub(crate) fn kind(&self) -> FeatureMutationErrorKind {
        self.kind
    }

    pub(crate) fn into_message(self) -> String {
        self.message
    }
}

impl From<String> for FeatureMutationError {
    fn from(message: String) -> Self {
        Self::invalid(message)
    }
}

impl From<&'static str> for FeatureMutationError {
    fn from(message: &'static str) -> Self {
        Self::invalid(message)
    }
}

impl std::fmt::Display for FeatureMutationError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.message)
    }
}

mod segmentation_summary;

mod discovery;
mod object_io;
#[cfg(test)]
use object_io::read_csv_table_with_identity;
#[cfg(test)]
use object_io::read_object_cache;

#[cfg(test)]
fn read_csv_table(path: &Path, name: String) -> Result<ObjectTable, String> {
    read_csv_table_with_identity(path, name, None)
}

#[cfg(test)]
mod segment_map_tests;
#[cfg(test)]
mod tests;
