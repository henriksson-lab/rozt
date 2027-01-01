//! Annotation persistence, validation, and prepared render geometry.

pub(in crate::session) mod document;

#[cfg(test)]
pub(in crate::session) use document::MAX_ANNOTATION_VERTICES;
