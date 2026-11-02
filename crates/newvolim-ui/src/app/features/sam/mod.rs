//! Interactive SAM browser adapters. Native prompt/correction transitions live in
//! `segmentation_state`; these modules translate pointer and server events to typed commands.

#[cfg(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam"))]
pub(in crate::app) mod areas;
#[cfg(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam"))]
pub(in crate::app) mod preview;
#[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
mod unavailable;
