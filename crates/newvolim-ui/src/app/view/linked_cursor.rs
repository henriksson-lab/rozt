//! Linked cursor: the 3D point under the pointer in one 2D pane, marked in every other pane.
//!
//! The position is published at most once per animation frame (pointer events arrive faster)
//! and is pure presentation: panes draw it as DOM lines over the image, never re-rendering
//! image data.
use crate::app::application::session::Session;
use crate::app::services::presentation_store::{LinkedCursorPosition, PresentationCommand};
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;
use std::cell::{Cell, RefCell};
use wasm_bindgen::prelude::*;

thread_local! {
    static PENDING: RefCell<Option<Option<LinkedCursorPosition>>> = const { RefCell::new(None) };
    static SCHEDULED: Cell<bool> = const { Cell::new(false) };
}

/// Publish (or clear, with `None`) the linked cursor on the next animation frame. Does nothing
/// while the linked cursor is off.
pub(in crate::app) fn publish(session: Session, position: Option<LinkedCursorPosition>) {
    if !session.resources.presentation().linked_cursor().get_untracked() {
        return;
    }
    PENDING.with(|pending| *pending.borrow_mut() = Some(position));
    if SCHEDULED.with(Cell::get) {
        return;
    }
    let flush = move || {
        SCHEDULED.with(|scheduled| scheduled.set(false));
        if let Some(position) = PENDING.with(|pending| pending.borrow_mut().take()) {
            session
                .resources
                .presentation()
                .apply(PresentationCommand::LinkedCursorMoved(position));
        }
    };
    let callback = Closure::once_into_js(flush);
    let scheduled = web_sys::window()
        .and_then(|window| window.request_animation_frame(callback.unchecked_ref()).ok())
        .is_some();
    if scheduled {
        SCHEDULED.with(|value| value.set(true));
    } else if let Some(position) = PENDING.with(|pending| pending.borrow_mut().take()) {
        session
            .resources
            .presentation()
            .apply(PresentationCommand::LinkedCursorMoved(position));
    }
}

/// How the linked cursor relates to a pane showing `plane` at `cut` with a slab of
/// `before`/`after` slices: its in-plane voxel coordinates and whether the point lies inside
/// the displayed slab (a single plane: the same slice).
pub(in crate::app) fn in_pane(
    position: LinkedCursorPosition,
    plane: Plane,
    cut: u32,
    slab: (u32, u32),
) -> ([f64; 2], bool) {
    let (h, v, c) = plane.axes();
    let slice = position.voxel[c].floor();
    let low = f64::from(cut) - f64::from(slab.0);
    let high = f64::from(cut) + f64::from(slab.1);
    (
        [position.voxel[h], position.voxel[v]],
        slice >= low && slice <= high,
    )
}
