//! Annotation persistence, validation, and prepared render geometry.

mod document;
mod io;

#[cfg(test)]
pub(in crate::session) use document::MAX_ANNOTATION_VERTICES;
