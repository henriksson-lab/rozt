use newvolim_scene::Annotation;
use serde::{Deserialize, Serialize};

/// A portable, deliberately small annotation document. The canonical dataset root prevents an
/// import from silently attaching physical coordinates to a different volume.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::session) struct AnnotationDocument {
    pub(in crate::session) format_version: u32,
    pub(in crate::session) dataset_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::session) coordinate_units: Option<String>,
    pub(in crate::session) annotations: Vec<Annotation>,
}

pub(in crate::session) const ANNOTATION_DOCUMENT_VERSION: u32 = 2;
pub(in crate::session) const MAX_ANNOTATION_VERTICES: usize = 4_096;
