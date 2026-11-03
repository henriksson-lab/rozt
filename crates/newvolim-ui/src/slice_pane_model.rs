//! DOM-independent contract for composing orthogonal image panes.

/// Stable back-to-front adapter slots. Features may omit slots, but must not reorder them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlicePaneAdapter {
    Image,
    Labels,
    Objects,
    Annotations,
    Tools,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlicePaneCapabilities {
    pub(crate) navigation: bool,
    pub(crate) scale_bar: bool,
    pub(crate) plane_controls: bool,
    pub(crate) time_controls: bool,
    pub(crate) pane_label: bool,
    pub(crate) status_class: &'static str,
    pub(crate) adapters: &'static [SlicePaneAdapter],
}

impl SlicePaneCapabilities {
    pub(crate) const ORTHOGONAL: Self = Self {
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

    pub(crate) const ANALYSIS: Self = Self {
        navigation: true,
        scale_bar: true,
        plane_controls: true,
        time_controls: true,
        pane_label: false,
        status_class: "image-pane-status",
        adapters: &[SlicePaneAdapter::Image, SlicePaneAdapter::Labels],
    };

    pub(crate) fn has(self, adapter: SlicePaneAdapter) -> bool {
        self.adapters.contains(&adapter)
    }
}

/// Navigation-only pointer state. Feature tools keep their own typed state beside this value.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SliceNavigationGesture {
    active_pointer: Option<i32>,
    last_client: Option<[i32; 2]>,
    panning: bool,
}

impl SliceNavigationGesture {
    pub(crate) fn begin_pointer(&mut self, pointer: i32) {
        self.active_pointer = Some(pointer);
        self.last_client = None;
        self.panning = false;
    }

    pub(crate) fn begin(&mut self, pointer: i32, client: [i32; 2]) {
        self.begin_pointer(pointer);
        self.set_last(client);
    }

    pub(crate) fn tracks(self, pointer: i32) -> bool {
        self.active_pointer == Some(pointer)
    }

    pub(crate) fn active_pointer(self) -> Option<i32> {
        self.active_pointer
    }

    pub(crate) fn replace_last(&mut self, pointer: i32, client: [i32; 2]) -> Option<[i32; 2]> {
        if !self.tracks(pointer) {
            return None;
        }
        self.last_client.replace(client)
    }

    pub(crate) fn set_last(&mut self, client: [i32; 2]) {
        self.last_client = Some(client);
    }

    pub(crate) fn set_panning(&mut self, value: bool) {
        self.panning = value;
    }

    pub(crate) fn is_panning(self) -> bool {
        self.panning
    }

    pub(crate) fn finish(&mut self, pointer: i32) -> Option<bool> {
        if !self.tracks(pointer) {
            return None;
        }
        let was_panning = self.panning;
        *self = Self::default();
        Some(was_panning)
    }

    pub(crate) fn cancel(&mut self, pointer: i32) -> bool {
        self.finish(pointer).is_some()
    }
}

pub(crate) fn wheel_zoom(current: f64, delta_y: f64, sensitivity: f64, minimum: f64) -> f64 {
    if !current.is_finite() || !delta_y.is_finite() {
        return current.max(minimum);
    }
    (current * (-delta_y * sensitivity).exp()).max(minimum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slice_pane_analysis_capabilities_are_an_ordered_subset() {
        let full = SlicePaneCapabilities::ORTHOGONAL.adapters;
        let analysis = SlicePaneCapabilities::ANALYSIS.adapters;
        assert!(analysis.iter().all(|adapter| full.contains(adapter)));
        let positions = analysis
            .iter()
            .map(|adapter| {
                full.iter()
                    .position(|candidate| candidate == adapter)
                    .unwrap()
            })
            .collect::<Vec<_>>();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(!SlicePaneCapabilities::ANALYSIS.has(SlicePaneAdapter::Tools));
    }

    #[test]
    fn slice_pane_gesture_is_owned_by_one_pointer_and_cancel_is_total() {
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
    fn slice_pane_wheel_zoom_is_finite_and_respects_floor() {
        assert!(wheel_zoom(2.0, -100.0, 0.0015, 0.05) > 2.0);
        assert_eq!(wheel_zoom(2.0, 1.0e9, 0.0015, 0.05), 0.05);
        assert_eq!(wheel_zoom(0.01, 0.0, 0.0015, 0.05), 0.05);
    }

    #[test]
    fn slice_pane_presenter_does_not_create_cache_authority() {
        let source = include_str!("app/view/slice_pane.rs");
        assert!(!source.contains("TileCache::new"));
        assert!(!source.contains("dataset_caches("));
    }
}
