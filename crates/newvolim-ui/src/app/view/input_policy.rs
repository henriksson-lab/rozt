//! Browser input routing policy shared by workspace components.

use crate::ui_capabilities::{PaneCapability, ToolCapability};
use newvolim_protocol::OrthogonalPlane;
use wasm_bindgen::JsCast;

/// The lineage layout treats the normal Pan tool as a click-or-pan gesture: a stationary click
/// inspects the cell beneath it, while crossing the existing drag threshold pans the XY view.
/// Explicit drawing/editing tools keep ownership of their clicks, and Space remains an
/// unconditional temporary pan modifier.
pub(in crate::app) fn implicitly_inspects_lineage(
    preset: PaneCapability,
    plane: OrthogonalPlane,
    tool: ToolCapability,
    temporary_pan: bool,
) -> bool {
    preset == PaneCapability::TwoDLineage
        && plane == OrthogonalPlane::Xy
        && tool == ToolCapability::Pan
        && !temporary_pan
}

pub(in crate::app) fn keyboard_event_edits_field(ev: &web_sys::KeyboardEvent) -> bool {
    let Some(element) = ev
        .target()
        .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
    else {
        return false;
    };
    if matches!(element.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT") {
        return true;
    }
    element
        .closest("[contenteditable]:not([contenteditable=\"false\"])")
        .ok()
        .flatten()
        .is_some()
}
