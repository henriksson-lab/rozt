use std::collections::HashMap;

/// Backend-neutral ROI table row shared by import codecs and annotation conversion.
pub(super) type RoiRow = HashMap<String, String>;
