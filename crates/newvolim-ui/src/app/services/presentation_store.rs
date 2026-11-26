//! Bookmark, shared-view and movie presentation service ownership.

use crate::app::core::camera::Camera;
use crate::ui_capabilities::PaneCapability as PanePreset;
use crate::ui_capabilities::{capability, UiCapability};
use crate::workspace_presentation::{Renderer, ViewMode};
use leptos::prelude::*;
use newvolim_protocol::PersistedUiCapability;
use newvolim_protocol::{
    Bookmark, BookmarkSummary, MovieProject, MovieProjectSummary, SceneSnapshot, SharedView,
    SharedViewSummary,
};
use std::collections::HashMap;

fn saved_analysis_split_ratio() -> f64 {
    window()
        .local_storage()
        .ok()
        .flatten()
        .and_then(|storage| storage.get_item("rozt.analysisSplitRatio").ok().flatten())
        .and_then(|value| value.parse().ok())
        .unwrap_or(0.5_f64)
        .clamp(0.2, 0.8)
}

fn saved_grid_split_ratio() -> [f64; 2] {
    let storage = window().local_storage().ok().flatten();
    ["rozt.gridSplitX", "rozt.gridSplitY"].map(|key| {
        storage
            .as_ref()
            .and_then(|storage| storage.get_item(key).ok().flatten())
            .and_then(|value| value.parse().ok())
            .unwrap_or(0.5_f64)
            .clamp(0.2, 0.8)
    })
}

fn saved_vertical_orbit_inverted() -> bool {
    window()
        .local_storage()
        .ok()
        .flatten()
        .and_then(|storage| storage.get_item("rozt.invertVerticalOrbit").ok().flatten())
        .is_some_and(|value| value == "true" || value == "1")
}

fn persist_vertical_orbit_inverted(inverted: bool) {
    if let Ok(Some(storage)) = window().local_storage() {
        let _ = storage.set_item(
            "rozt.invertVerticalOrbit",
            if inverted { "true" } else { "false" },
        );
    }
}

pub(in crate::app) fn encode_pane_preset(
    preset: PanePreset,
    mode: ViewMode,
    restored: Option<PersistedUiCapability>,
) -> PersistedUiCapability {
    let spec = capability(UiCapability::Pane(preset));
    let view_mode = match mode {
        ViewMode::Grid => "grid",
        ViewMode::Xy => "xy",
        ViewMode::Xz => "xz",
        ViewMode::Yz => "yz",
        ViewMode::Volume => "volume",
    };
    let mut envelope = restored
        .filter(|saved| saved.id == spec.id && saved.version == spec.version)
        .unwrap_or_else(|| PersistedUiCapability {
            id: spec.id.into(),
            version: spec.version,
            settings: serde_json::Value::Object(Default::default()),
        });
    if !envelope.settings.is_object() {
        envelope.settings = serde_json::Value::Object(Default::default());
    }
    envelope
        .settings
        .as_object_mut()
        .expect("object assigned above")
        .insert(
            "viewMode".into(),
            serde_json::Value::String(view_mode.into()),
        );
    envelope
}

#[derive(Clone)]
pub(in crate::app) enum PresentationCommand {
    CameraChanged(Camera),
    ViewSelected(ViewMode),
    PaneLayoutSelected(PanePreset),
    RestoredPaneSelected(PersistedUiCapability),
    UnavailablePaneSelected(Option<PersistedUiCapability>),
    PreviousPaneRemembered(Option<PanePreset>),
    AnalysisSplitResized(f64),
    GridSplitResized([f64; 2]),
    CenteredZoomChanged(bool),
    VolumeFocusChanged([f64; 3]),
    VolumeCenterLockChanged(bool),
    VerticalOrbitInversionChanged(bool),
    ImageVolumeVisibilityChanged(bool),
    InteractiveCompressionChanged(bool),
    RendererSelected(Renderer),
    MoviesLoaded(Vec<MovieProjectSummary>),
    BookmarksLoaded(Vec<BookmarkSummary>),
    SharedViewsLoaded(Vec<SharedViewSummary>),
    BookmarkActivated(Option<Bookmark>),
    SharedViewStaged(Option<SharedView>),
    DefaultViewPending(bool),
    MovieLoaded(Option<MovieProject>),
    MovieTimeChanged(f64),
    MoviePlaybackChanged(bool),
    MovieFrameEvaluated(Option<SceneSnapshot>),
    PreviewInvalidated,
    LayerCardDisclosure { id: u64, expanded: bool },
    SamCardDisclosure { id: String, expanded: bool },
    /// Replace one grid slot's configuration (content, center lock, offset, slab).
    PaneSlotChanged(newvolim_protocol::PaneSlotConfig),
    PaneSlotsRestored(Vec<newvolim_protocol::PaneSlotConfig>),
    PlaneBookmarksChanged(Vec<newvolim_protocol::PlaneBookmark>),
    ActivePaneChanged(u8),
    LinkedCursorChanged(bool),
    /// Pointer position for the linked cursor (reference voxel coordinates, continuous), with
    /// the pane it came from; `None` when the pointer left the 2D panes.
    LinkedCursorMoved(Option<LinkedCursorPosition>),
}

#[derive(Clone, Copy)]
pub(in crate::app) struct PresentationDomainStore {
    camera: RwSignal<Camera>,
    view_mode: RwSignal<ViewMode>,
    pane_preset: RwSignal<PanePreset>,
    restored_pane: StoredValue<Option<PersistedUiCapability>>,
    unavailable_pane: RwSignal<Option<PersistedUiCapability>>,
    previous_preset: StoredValue<Option<PanePreset>>,
    analysis_split_ratio: RwSignal<f64>,
    grid_split_ratio: RwSignal<[f64; 2]>,
    centered_2d_zoom: RwSignal<bool>,
    volume_focus: RwSignal<[f64; 3]>,
    volume_center_locked: RwSignal<bool>,
    vertical_orbit_inverted: RwSignal<bool>,
    image_volume_visible: RwSignal<bool>,
    lossy_interactive_volume: RwSignal<bool>,
    renderer: RwSignal<Renderer>,
    movies: RwSignal<Vec<MovieProjectSummary>>,
    bookmarks: RwSignal<Vec<BookmarkSummary>>,
    shared_views: RwSignal<Vec<SharedViewSummary>>,
    active_bookmark: RwSignal<Option<Bookmark>>,
    pending_shared_view: StoredValue<Option<SharedView>>,
    pending_default_view: StoredValue<bool>,
    movie: RwSignal<Option<MovieProject>>,
    movie_time: RwSignal<f64>,
    movie_playing: RwSignal<bool>,
    movie_frame_scene: RwSignal<Option<SceneSnapshot>>,
    preview_generation: StoredValue<u64>,
    layer_card_expanded: RwSignal<HashMap<u64, bool>>,
    sam_card_expanded: RwSignal<HashMap<String, bool>>,
    pane_slots: RwSignal<Vec<newvolim_protocol::PaneSlotConfig>>,
    /// Only the per-slot content choice, so layout rebuilds ignore slab/offset edits.
    slot_contents: Memo<[Option<newvolim_protocol::PaneSlotContent>; 4]>,
    plane_bookmarks: RwSignal<Vec<newvolim_protocol::PlaneBookmark>>,
    active_pane: RwSignal<u8>,
    linked_cursor: RwSignal<bool>,
    linked_cursor_position: RwSignal<Option<LinkedCursorPosition>>,
}

/// Where the pointer is in the reference image: continuous voxel coordinates (voxel centres at
/// n + 0.5), and the slot of the pane it hovers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) struct LinkedCursorPosition {
    pub(in crate::app) pane: u8,
    pub(in crate::app) voxel: [f64; 3],
}

macro_rules! read_signal { ($($name:ident : $ty:ty),+ $(,)?) => {$(pub(in crate::app) fn $name(self) -> ReadSignal<$ty> { self.$name.read_only() })+}; }

impl PresentationDomainStore {
    read_signal!(camera: Camera, view_mode: ViewMode, pane_preset: PanePreset, unavailable_pane: Option<PersistedUiCapability>, analysis_split_ratio: f64,
        grid_split_ratio: [f64; 2], centered_2d_zoom: bool, volume_focus: [f64; 3], volume_center_locked: bool, vertical_orbit_inverted: bool,
        image_volume_visible: bool, lossy_interactive_volume: bool, renderer: Renderer, movies: Vec<MovieProjectSummary>,
        bookmarks: Vec<BookmarkSummary>, shared_views: Vec<SharedViewSummary>, active_bookmark: Option<Bookmark>,
        movie: Option<MovieProject>, movie_time: f64, movie_playing: bool, movie_frame_scene: Option<SceneSnapshot>,
        layer_card_expanded: HashMap<u64, bool>, sam_card_expanded: HashMap<String, bool>,
        pane_slots: Vec<newvolim_protocol::PaneSlotConfig>, plane_bookmarks: Vec<newvolim_protocol::PlaneBookmark>,
        active_pane: u8, linked_cursor: bool, linked_cursor_position: Option<LinkedCursorPosition>);
    pub(in crate::app) fn slot_contents(self) -> Memo<[Option<newvolim_protocol::PaneSlotContent>; 4]> {
        self.slot_contents
    }
    /// One grid slot's configuration; defaults for slots never configured.
    pub(in crate::app) fn pane_slot(self, slot: u8) -> newvolim_protocol::PaneSlotConfig {
        self.pane_slots
            .with(|slots| slots.iter().find(|config| config.slot == slot).copied())
            .unwrap_or_else(|| newvolim_protocol::PaneSlotConfig::new(slot))
    }
    pub(in crate::app) fn pane_slot_untracked(self, slot: u8) -> newvolim_protocol::PaneSlotConfig {
        self.pane_slots
            .with_untracked(|slots| slots.iter().find(|config| config.slot == slot).copied())
            .unwrap_or_else(|| newvolim_protocol::PaneSlotConfig::new(slot))
    }
    pub(in crate::app) fn previous_preset(self) -> Option<PanePreset> {
        self.previous_preset.get_value()
    }
    pub(in crate::app) fn restored_pane(self) -> Option<PersistedUiCapability> {
        self.restored_pane.get_value()
    }
    pub(in crate::app) fn pending_shared_view(self) -> Option<SharedView> {
        self.pending_shared_view.get_value()
    }
    pub(in crate::app) fn pending_default_view(self) -> bool {
        self.pending_default_view.get_value()
    }
    pub(in crate::app) fn preview_generation(self) -> u64 {
        self.preview_generation.get_value()
    }
    pub(in crate::app) fn apply(self, command: PresentationCommand) {
        match command {
            PresentationCommand::CameraChanged(v) => self.camera.set(v),
            PresentationCommand::ViewSelected(v) => self.view_mode.set(v),
            PresentationCommand::PaneLayoutSelected(v) => {
                self.unavailable_pane.set(None);
                self.restored_pane.set_value(None);
                self.pane_preset.set(v);
            }
            PresentationCommand::RestoredPaneSelected(v) => {
                self.unavailable_pane.set(None);
                self.restored_pane.set_value(Some(v));
            }
            PresentationCommand::UnavailablePaneSelected(v) => self.unavailable_pane.set(v),
            PresentationCommand::PreviousPaneRemembered(v) => self.previous_preset.set_value(v),
            PresentationCommand::AnalysisSplitResized(v) => self.analysis_split_ratio.set(v),
            PresentationCommand::GridSplitResized(v) => self.grid_split_ratio.set(v),
            PresentationCommand::CenteredZoomChanged(v) => self.centered_2d_zoom.set(v),
            PresentationCommand::VolumeFocusChanged(v) => self.volume_focus.set(v),
            PresentationCommand::VolumeCenterLockChanged(v) => self.volume_center_locked.set(v),
            PresentationCommand::VerticalOrbitInversionChanged(v) => {
                self.vertical_orbit_inverted.set(v);
                persist_vertical_orbit_inverted(v);
            }
            PresentationCommand::ImageVolumeVisibilityChanged(v) => {
                self.image_volume_visible.set(v)
            }
            PresentationCommand::InteractiveCompressionChanged(v) => {
                self.lossy_interactive_volume.set(v)
            }
            PresentationCommand::RendererSelected(v) => self.renderer.set(v),
            PresentationCommand::MoviesLoaded(v) => self.movies.set(v),
            PresentationCommand::BookmarksLoaded(v) => self.bookmarks.set(v),
            PresentationCommand::SharedViewsLoaded(v) => self.shared_views.set(v),
            PresentationCommand::BookmarkActivated(v) => self.active_bookmark.set(v),
            PresentationCommand::SharedViewStaged(v) => self.pending_shared_view.set_value(v),
            PresentationCommand::DefaultViewPending(v) => self.pending_default_view.set_value(v),
            PresentationCommand::MovieLoaded(v) => self.movie.set(v),
            PresentationCommand::MovieTimeChanged(v) => self.movie_time.set(v),
            PresentationCommand::MoviePlaybackChanged(v) => self.movie_playing.set(v),
            PresentationCommand::MovieFrameEvaluated(v) => self.movie_frame_scene.set(v),
            PresentationCommand::PreviewInvalidated => self
                .preview_generation
                .update_value(|v| *v = v.wrapping_add(1)),
            PresentationCommand::LayerCardDisclosure { id, expanded } => {
                self.layer_card_expanded.update(|m| {
                    m.insert(id, expanded);
                })
            }
            PresentationCommand::SamCardDisclosure { id, expanded } => {
                self.sam_card_expanded.update(|m| {
                    m.insert(id, expanded);
                })
            }
            PresentationCommand::PaneSlotChanged(config) => self.pane_slots.update(|slots| {
                slots.retain(|existing| existing.slot != config.slot);
                if config != newvolim_protocol::PaneSlotConfig::new(config.slot) {
                    slots.push(config);
                    slots.sort_by_key(|existing| existing.slot);
                }
            }),
            PresentationCommand::PaneSlotsRestored(slots) => self.pane_slots.set(slots),
            PresentationCommand::PlaneBookmarksChanged(bookmarks) => self.plane_bookmarks.set(bookmarks),
            PresentationCommand::LinkedCursorChanged(enabled) => {
                self.linked_cursor.set(enabled);
                if !enabled {
                    self.linked_cursor_position.set(None);
                }
            }
            PresentationCommand::LinkedCursorMoved(position) => {
                if self.linked_cursor_position.get_untracked() != position {
                    self.linked_cursor_position.set(position);
                }
            }
            PresentationCommand::ActivePaneChanged(slot) => {
                if self.active_pane.get_untracked() != slot {
                    self.active_pane.set(slot)
                }
            }
        }
    }

    pub fn new() -> Self {
        let pane_slots = RwSignal::new(Vec::new());
        Self {
            camera: RwSignal::new(Camera::default()),
            view_mode: RwSignal::new(ViewMode::Grid),
            pane_preset: RwSignal::new(PanePreset::VolumeReview),
            restored_pane: StoredValue::new(None),
            unavailable_pane: RwSignal::new(None),
            previous_preset: StoredValue::new(None),
            analysis_split_ratio: RwSignal::new(saved_analysis_split_ratio()),
            grid_split_ratio: RwSignal::new(saved_grid_split_ratio()),
            centered_2d_zoom: RwSignal::new(true),
            volume_focus: RwSignal::new([0.0; 3]),
            volume_center_locked: RwSignal::new(true),
            vertical_orbit_inverted: RwSignal::new(saved_vertical_orbit_inverted()),
            image_volume_visible: RwSignal::new(true),
            // This enables the adaptive controller, not unconditional loss. It sends one lossy
            // trial only on a delivery-bound link and falls back when encode cost is not repaid.
            lossy_interactive_volume: RwSignal::new(true),
            renderer: RwSignal::new(Renderer::Server),
            movies: RwSignal::new(Vec::new()),
            bookmarks: RwSignal::new(Vec::new()),
            shared_views: RwSignal::new(Vec::new()),
            active_bookmark: RwSignal::new(None),
            pending_shared_view: StoredValue::new(None),
            pending_default_view: StoredValue::new(false),
            movie: RwSignal::new(None),
            pane_slots,
            slot_contents: Memo::new(move |_| {
                pane_slots.with(|slots| {
                    std::array::from_fn(|slot| {
                        slots
                            .iter()
                            .find(|config| usize::from(config.slot) == slot)
                            .and_then(|config| config.content)
                    })
                })
            }),
            plane_bookmarks: RwSignal::new(Vec::new()),
            active_pane: RwSignal::new(0),
            linked_cursor: RwSignal::new(false),
            linked_cursor_position: RwSignal::new(None),
            movie_time: RwSignal::new(0.0),
            movie_playing: RwSignal::new(false),
            movie_frame_scene: RwSignal::new(None),
            preview_generation: StoredValue::new(0),
            layer_card_expanded: RwSignal::new(HashMap::new()),
            sam_card_expanded: RwSignal::new(HashMap::new()),
        }
    }
}
