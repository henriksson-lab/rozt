#[cfg(feature = "ui-page-analysis")]
pub(in crate::app) mod components;
#[cfg(any(feature = "ui-page-analysis", test))]
pub(in crate::app) mod display_state;
#[cfg(feature = "ui-page-analysis")]
mod embedding_components;
#[cfg(feature = "ui-page-analysis")]
mod inspector_components;
pub(in crate::app) mod model;
#[cfg(feature = "ui-page-analysis")]
mod projection_components;
