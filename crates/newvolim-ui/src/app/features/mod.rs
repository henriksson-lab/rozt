//! Statically compiled feature adapters, grouped by scientific capability.

pub(in crate::app) mod analysis;
pub(in crate::app) mod annotations;
pub(in crate::app) mod jobs;
pub(in crate::app) mod labels;
pub(in crate::app) mod measurements;
pub(in crate::app) mod movies;
pub(in crate::app) mod plates;
pub(in crate::app) mod sam;
pub(in crate::app) mod tracking;

pub(in crate::app) use crate::ui_capabilities::{
    capability, compiled_capabilities, UiCapability, UiCapabilityClass,
};
