//! Shared-cache tile surface for every orthogonal pane.

use super::raw_plane_components::RawPlaneCanvas;
use crate::app::features::annotations::instance_overlays::InstanceOverlayPlane;
use crate::workspace_presentation::PaneId;
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;

#[component]
pub(in crate::app) fn OrthoTileSurface(
    plane: Plane,
    pane_id: PaneId,
    cut: Signal<u32>,
    content_bounds: Signal<Option<[f64; 4]>>,
) -> impl IntoView {
    // RawPlaneCanvas resolves all three cache handles from SessionResources. This wrapper must
    // remain projection-only: constructing a cache here would split authority across panes.
    view! {
        <RawPlaneCanvas plane=plane cut=cut pane_id=pane_id/>
        <InstanceOverlayPlane plane=plane bounds=content_bounds/>
    }
}
