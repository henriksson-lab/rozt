//! SAM application services. HTTP adapters live in `sam::routes`.

mod context;
mod error;
pub(crate) mod work_areas;

pub(crate) use context::SamContext;
pub(crate) use error::{SamError, SamErrorKind};
