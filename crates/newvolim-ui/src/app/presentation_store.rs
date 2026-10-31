//! Bookmark, shared-view and movie presentation ownership.

use super::*;

#[derive(Clone, Copy)]
pub(super) struct PresentationDomainStore {
    pub movies: RwSignal<Vec<MovieProjectSummary>>,
    pub bookmarks: RwSignal<Vec<BookmarkSummary>>,
    pub shared_views: RwSignal<Vec<SharedViewSummary>>,
    pub active_bookmark: RwSignal<Option<Bookmark>>,
    pub pending_shared_view: StoredValue<Option<SharedView>>,
    pub pending_default_view: StoredValue<bool>,
    pub movie: RwSignal<Option<MovieProject>>,
    pub movie_time: RwSignal<f64>,
    pub movie_playing: RwSignal<bool>,
    pub movie_frame_scene: RwSignal<Option<SceneSnapshot>>,
    pub preview_generation: StoredValue<u64>,
}

impl PresentationDomainStore {
    pub fn new() -> Self {
        Self {
            movies: RwSignal::new(Vec::new()),
            bookmarks: RwSignal::new(Vec::new()),
            shared_views: RwSignal::new(Vec::new()),
            active_bookmark: RwSignal::new(None),
            pending_shared_view: StoredValue::new(None),
            pending_default_view: StoredValue::new(false),
            movie: RwSignal::new(None),
            movie_time: RwSignal::new(0.0),
            movie_playing: RwSignal::new(false),
            movie_frame_scene: RwSignal::new(None),
            preview_generation: StoredValue::new(0),
        }
    }
}
