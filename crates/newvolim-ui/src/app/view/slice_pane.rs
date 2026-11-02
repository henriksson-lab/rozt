//! Composable base pieces shared by full orthogonal panes and reduced analysis panes.
//!
//! This module deliberately does not own image caches. A pane chooses an existing cached source
//! adapter and this module only presents it. That keeps one dataset-cache authority while allowing
//! any number of independently navigable panes.

use super::ortho_tile_surface::OrthoTileSurface;
use super::raw_plane_surface::RawPlaneSurface;
use crate::app::services::raw_plane_pipeline::RawPlaneState;
pub(in crate::app) use crate::slice_pane_model::{
    wheel_zoom, SliceNavigationGesture, SlicePaneCapabilities,
};
use crate::workspace_presentation::PaneId;
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;

#[derive(Clone)]
pub(in crate::app) enum SlicePaneImageSource {
    Cached {
        pane_id: PaneId,
        cut: Signal<u32>,
        content_bounds: Signal<Option<[f64; 4]>>,
    },
    Raw {
        source: Signal<Option<(RawPlaneState, u32)>, LocalStorage>,
    },
}

#[component]
pub(in crate::app) fn SlicePaneSurface(
    plane: Plane,
    source: SlicePaneImageSource,
) -> impl IntoView {
    match source {
        SlicePaneImageSource::Cached {
            pane_id,
            cut,
            content_bounds,
        } => view! {
            <OrthoTileSurface plane=plane pane_id=pane_id cut=cut content_bounds=content_bounds/>
        }
        .into_any(),
        SlicePaneImageSource::Raw { source } => {
            view! { <RawPlaneSurface plane=plane source=source/> }.into_any()
        }
    }
}
#[component]
pub(in crate::app) fn SlicePaneChrome(
    plane: Plane,
    capabilities: SlicePaneCapabilities,
    scale_bar: Signal<Option<(f64, String)>>,
    status: Signal<String>,
    #[prop(optional)] zoom: Option<Signal<f64>>,
) -> impl IntoView {
    view! {
        <Show when=move || capabilities.scale_bar>
            <div class="scale-bar-row">
                {move || scale_bar.get().map(|(width, label)| view! {
                    <div class="scale-bar" style:width=format!("{width}px")><span>{label}</span></div>
                })}
                <Show when=move || capabilities.plane_controls>
                    <span class=capabilities.status_class>{move || status.get()}</span>
                </Show>
            </div>
        </Show>
        <Show when=move || capabilities.pane_label>
            <span class="pane-label">{plane.label()}</span>
        </Show>
        {zoom.map(|zoom| view! {
            <span class="pane-zoom">{move || format!("{:.2}×", zoom.get())}</span>
        })}
    }
}
