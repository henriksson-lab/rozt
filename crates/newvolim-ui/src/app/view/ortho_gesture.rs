//! Typed pointer-gesture state for an orthogonal pane.

use super::raw_plane_components::AnnotationDrag;
use super::slice_pane::SliceNavigationGesture;
use crate::app::services::plane_viewport::PlaneViewport;
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use leptos::prelude::{GetValue, RwSignal, Set, SetValue, StoredValue, UpdateValue};

#[derive(Clone, Copy)]
pub(in crate::app) struct ClickPanGesture {
    pub(in crate::app) tool: AnnotationTool,
    pub(in crate::app) at: [f64; 2],
    pub(in crate::app) client: [i32; 2],
    pub(in crate::app) additive: bool,
    pub(in crate::app) annotation: Option<u64>,
    pub(in crate::app) annotation_layer: Option<u64>,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct OrthoGestureController {
    navigation: StoredValue<SliceNavigationGesture>,
    pending_click: StoredValue<Option<ClickPanGesture>>,
    annotation_drag: StoredValue<Option<AnnotationDrag>>,
    sam_pick_mode: StoredValue<Option<newvolim_protocol::SamMaskMode>>,
    sam_brush_cursor: RwSignal<Option<[f64; 2]>>,
    proof_paint_cursor: RwSignal<Option<[f64; 2]>>,
    /// Immutable camera authority for a pointer gesture. Deriving every move from the gesture
    /// origin makes a returning drag restore the exact focus bits; incrementally adding and
    /// subtracting voxel deltas accumulated enough floating-point drift to cross tile boundaries.
    pan_reference: StoredValue<Option<([i32; 2], PlaneViewport)>>,
}

pub(in crate::app) struct FinishedPointerGesture {
    pub(in crate::app) click: Option<ClickPanGesture>,
    pub(in crate::app) was_panning: bool,
}

impl OrthoGestureController {
    pub(in crate::app) fn new() -> Self {
        Self {
            navigation: StoredValue::new(SliceNavigationGesture::default()),
            pending_click: StoredValue::new(None),
            annotation_drag: StoredValue::new(None),
            sam_pick_mode: StoredValue::new(None),
            sam_brush_cursor: RwSignal::new(None),
            proof_paint_cursor: RwSignal::new(None),
            pan_reference: StoredValue::new(None),
        }
    }

    pub(in crate::app) fn begin_pointer(self, pointer: i32) {
        self.navigation
            .update_value(|navigation| navigation.begin_pointer(pointer));
    }

    pub(in crate::app) fn set_pan_reference(self, client: [i32; 2], viewport: PlaneViewport) {
        self.pan_reference.set_value(Some((client, viewport)));
    }

    pub(in crate::app) fn pan_focus(self, client: [i32; 2]) -> Option<[f64; 3]> {
        let (origin, viewport) = self.pan_reference.get_value()?;
        Some(viewport.focus_after_pan([
            f64::from(client[0] - origin[0]),
            f64::from(client[1] - origin[1]),
        ]))
    }

    pub(in crate::app) fn tracks(self, pointer: i32) -> bool {
        self.navigation.get_value().tracks(pointer)
    }

    pub(in crate::app) fn set_last(self, client: [i32; 2]) {
        self.navigation
            .update_value(|navigation| navigation.set_last(client));
    }

    pub(in crate::app) fn replace_last(self, client: [i32; 2]) -> Option<[i32; 2]> {
        let pointer = self.active_pointer()?;
        self.navigation
            .try_update_value(|navigation| navigation.replace_last(pointer, client))
            .flatten()
    }

    pub(in crate::app) fn begin_click(self, click: ClickPanGesture) {
        self.pending_click.set_value(Some(click));
        self.set_last(click.client);
    }

    pub(in crate::app) fn pending_click(self) -> Option<ClickPanGesture> {
        self.pending_click.get_value()
    }

    pub(in crate::app) fn set_panning(self, value: bool) {
        self.navigation
            .update_value(|navigation| navigation.set_panning(value));
    }

    pub(in crate::app) fn is_panning(self) -> bool {
        self.navigation.get_value().is_panning()
    }

    pub(in crate::app) fn set_annotation_drag(self, drag: Option<AnnotationDrag>) {
        self.annotation_drag.set_value(drag);
    }

    pub(in crate::app) fn annotation_drag(self) -> Option<AnnotationDrag> {
        self.annotation_drag.get_value()
    }

    pub(in crate::app) fn set_sam_pick_mode(self, mode: Option<newvolim_protocol::SamMaskMode>) {
        self.sam_pick_mode.set_value(mode);
    }

    pub(in crate::app) fn sam_pick_mode(self) -> Option<newvolim_protocol::SamMaskMode> {
        self.sam_pick_mode.get_value()
    }

    pub(in crate::app) fn finish(self, pointer: i32) -> Option<FinishedPointerGesture> {
        if !self.tracks(pointer) {
            return None;
        }
        let was_panning = self
            .navigation
            .try_update_value(|navigation| navigation.finish(pointer))
            .flatten()?;
        let result = FinishedPointerGesture {
            click: self.pending_click.get_value(),
            was_panning,
        };
        self.pending_click.set_value(None);
        self.pan_reference.set_value(None);
        Some(result)
    }

    pub(in crate::app) fn cancel(self, pointer: i32) -> bool {
        if !self.tracks(pointer) {
            return false;
        }
        self.navigation.update_value(|navigation| {
            navigation.cancel(pointer);
        });
        self.pending_click.set_value(None);
        self.annotation_drag.set_value(None);
        self.sam_pick_mode.set_value(None);
        self.pan_reference.set_value(None);
        true
    }

    fn active_pointer(self) -> Option<i32> {
        self.navigation.get_value().active_pointer()
    }

    pub(in crate::app) fn clear_cursors(self) {
        self.sam_brush_cursor.set(None);
        self.proof_paint_cursor.set(None);
    }

    pub(in crate::app) fn sam_brush_cursor(self) -> RwSignal<Option<[f64; 2]>> {
        self.sam_brush_cursor
    }

    pub(in crate::app) fn proof_paint_cursor(self) -> RwSignal<Option<[f64; 2]>> {
        self.proof_paint_cursor
    }
}
