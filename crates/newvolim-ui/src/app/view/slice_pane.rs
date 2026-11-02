//! Composable base pieces shared by full orthogonal panes and reduced analysis panes.
//!
//! This module deliberately does not own image caches. A pane chooses an existing cached source
//! adapter and this module only presents it. That keeps one dataset-cache authority while allowing
//! any number of independently navigable panes.

use super::ortho_tile_surface::OrthoTileSurface;
use super::raw_plane_surface::RawPlaneSurface;
use crate::app::services::raw_plane_pipeline::RawPlaneState;
use crate::workspace_presentation::PaneId;
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;

/// Stable back-to-front adapter slots. Features may omit slots, but must not reorder them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum SlicePaneAdapter {
    Image,
    Labels,
    Objects,
    Annotations,
    Tools,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) struct SlicePaneCapabilities {
    pub(in crate::app) navigation: bool,
    pub(in crate::app) scale_bar: bool,
    pub(in crate::app) plane_controls: bool,
    pub(in crate::app) time_controls: bool,
    pub(in crate::app) pane_label: bool,
    pub(in crate::app) status_class: &'static str,
    pub(in crate::app) adapters: &'static [SlicePaneAdapter],
}

impl SlicePaneCapabilities {
    pub(in crate::app) const ORTHOGONAL: Self = Self {
        navigation: true,
        scale_bar: true,
        plane_controls: true,
        time_controls: true,
        pane_label: true,
        status_class: "plane-position",
        adapters: &[
            SlicePaneAdapter::Image,
            SlicePaneAdapter::Labels,
            SlicePaneAdapter::Objects,
            SlicePaneAdapter::Annotations,
            SlicePaneAdapter::Tools,
        ],
    };

    pub(in crate::app) const ANALYSIS: Self = Self {
        navigation: true,
        scale_bar: true,
        plane_controls: true,
        time_controls: true,
        pane_label: false,
        status_class: "image-pane-status",
        adapters: &[SlicePaneAdapter::Image, SlicePaneAdapter::Labels],
    };

    pub(in crate::app) fn has(self, adapter: SlicePaneAdapter) -> bool {
        self.adapters.contains(&adapter)
    }
}

/// Navigation-only pointer state. Feature tools keep their own typed state beside this value.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::app) struct SliceNavigationGesture {
    active_pointer: Option<i32>,
    last_client: Option<[i32; 2]>,
    panning: bool,
}

impl SliceNavigationGesture {
    pub(in crate::app) fn begin_pointer(&mut self, pointer: i32) {
        self.active_pointer = Some(pointer);
        self.last_client = None;
        self.panning = false;
    }

    pub(in crate::app) fn begin(&mut self, pointer: i32, client: [i32; 2]) {
        self.begin_pointer(pointer);
        self.set_last(client);
    }

    pub(in crate::app) fn tracks(self, pointer: i32) -> bool {
        self.active_pointer == Some(pointer)
    }

    pub(in crate::app) fn active_pointer(self) -> Option<i32> {
        self.active_pointer
    }

    pub(in crate::app) fn replace_last(
        &mut self,
        pointer: i32,
        client: [i32; 2],
    ) -> Option<[i32; 2]> {
        if !self.tracks(pointer) {
            return None;
        }
        self.last_client.replace(client)
    }

    pub(in crate::app) fn set_last(&mut self, client: [i32; 2]) {
        self.last_client = Some(client);
    }

    pub(in crate::app) fn set_panning(&mut self, value: bool) {
        self.panning = value;
    }

    pub(in crate::app) fn is_panning(self) -> bool {
        self.panning
    }

    pub(in crate::app) fn finish(&mut self, pointer: i32) -> Option<bool> {
        if !self.tracks(pointer) {
            return None;
        }
        let was_panning = self.panning;
        *self = Self::default();
        Some(was_panning)
    }

    pub(in crate::app) fn cancel(&mut self, pointer: i32) -> bool {
        self.finish(pointer).is_some()
    }
}

pub(in crate::app) fn wheel_zoom(
    current: f64,
    delta_y: f64,
    sensitivity: f64,
    minimum: f64,
) -> f64 {
    if !current.is_finite() || !delta_y.is_finite() {
        return current.max(minimum);
    }
    (current * (-delta_y * sensitivity).exp()).max(minimum)
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduced_analysis_capabilities_are_an_ordered_subset() {
        let full = SlicePaneCapabilities::ORTHOGONAL.adapters;
        let analysis = SlicePaneCapabilities::ANALYSIS.adapters;
        assert!(analysis.iter().all(|adapter| full.contains(adapter)));
        let positions = analysis
            .iter()
            .map(|adapter| full.iter().position(|candidate| candidate == adapter).unwrap())
            .collect::<Vec<_>>();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(!SlicePaneCapabilities::ANALYSIS.has(SlicePaneAdapter::Tools));
    }

    #[test]
    fn gesture_is_owned_by_one_pointer_and_cancel_is_total() {
        let mut gesture = SliceNavigationGesture::default();
        gesture.begin(7, [10, 20]);
        assert_eq!(gesture.replace_last(8, [12, 24]), None);
        assert_eq!(gesture.replace_last(7, [12, 24]), Some([10, 20]));
        gesture.set_panning(true);
        assert!(gesture.is_panning());
        assert!(!gesture.cancel(8));
        assert!(gesture.cancel(7));
        assert!(!gesture.tracks(7));
    }

    #[test]
    fn wheel_zoom_is_finite_and_respects_floor() {
        assert!(wheel_zoom(2.0, -100.0, 0.0015, 0.05) > 2.0);
        assert_eq!(wheel_zoom(2.0, 1.0e9, 0.0015, 0.05), 0.05);
        assert_eq!(wheel_zoom(0.01, 0.0, 0.0015, 0.05), 0.05);
    }

    #[test]
    fn shared_surface_does_not_create_cache_authority() {
        let source = include_str!("slice_pane.rs");
        assert!(!source.contains("TileCache::new"));
        assert!(!source.contains("dataset_caches("));
    }
}
