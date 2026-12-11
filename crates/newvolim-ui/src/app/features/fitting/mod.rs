//! Fittings in the viewer: attach `rozt.fitting/1` documents to the open view, draw their link sets in every pane
//! (anchored to layers, so links follow placements and their length is a live residual), apply arrangements as
//! ordinary undoable placement edits, lay layers out on a grid, and save the current placements as a user
//! arrangement the producer reads back. Nothing here interprets scores or categories beyond styling and filtering.
//!
//! State lives in [`FittingState`], provided once at the app root; capture/apply of shared views and the unified
//! selection reach it through [`FittingState::get`].

pub(in crate::app) use crate::fitting_model as model;
pub(in crate::app) mod overlay;
pub(in crate::app) mod volume_links;
#[cfg(feature = "ui-ribbon-fitting")]
pub(in crate::app) mod ribbon;

use crate::app::application::session::Session;
use crate::app::features::annotations::placement::effective_placement;
use crate::app::services::http_client::{get_route, put_route};
use leptos::prelude::*;
use leptos::task::spawn_local;
use model::{DrawnLink, LinkRef, LinkWorld, SegmentHit};
use newvolim_api_contracts::domains::fittings::{
    FittingArrangementPut, FittingGet, FittingGetQuery, FittingListQuery, FittingPartPath, FittingPath,
    FittingWriteQuery, FittingsList,
};
use newvolim_fitting::{api::FittingSummary, Arrangement, Author, Fitting, MemberPlacement};
use newvolim_protocol::{FittingViewState, LayerChannelSummary, OrthogonalPlane as Plane, RigidPlacement};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;

/// One fitting attached to the view: its display state and the loaded document.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct Attached {
    pub view: FittingViewState,
    pub doc: Option<Arc<Fitting>>,
    pub error: Option<String>,
}

/// Picking data of the last scene drawn in a pane.
#[derive(Clone, Debug, Default)]
struct PaneHits {
    plane: Option<Plane>,
    cut: u32,
    hits: Vec<SegmentHit>,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct FittingState {
    session: Session,
    attached: RwSignal<Vec<Attached>>,
    /// Fittings the server holds (for "Attach").
    available: RwSignal<Vec<FittingSummary>>,
    selected: RwSignal<Option<LinkRef>>,
    /// Search questions by search source, for question titles and states.
    questions: RwSignal<HashMap<String, Vec<newvolim_search_status::Question>>>,
    message: RwSignal<Option<String>>,
    /// World endpoints of every link, per attached fitting (recomputed when layers or documents change).
    pub(in crate::app) worlds: Memo<Arc<Vec<Vec<Vec<Option<LinkWorld>>>>>>,
    /// Links that pass the filters, styled (the details list).
    pub(in crate::app) listed: Memo<Arc<Vec<DrawnLink>>>,
    /// The listed links of fittings whose overlays are shown: what the panes and the 3D view draw.
    pub(in crate::app) drawn: Memo<Arc<Vec<DrawnLink>>>,
    /// `fitting` / `arrangement` from the page URL, applied once the view is ready.
    pending: StoredValue<Option<(String, Option<String>)>>,
    /// Saved views restored so far; the URL's arrangement waits for the first when the URL names a shared view.
    restored: RwSignal<u64>,
    waits_for_view: bool,
    pane_hits: StoredValue<HashMap<u64, PaneHits>>,
    /// Revision of the on-top 3D overlay installed in the view's server session (0: none yet).
    top_overlay_revision: RwSignal<u64>,
}

thread_local! {
    static STATE: Cell<Option<FittingState>> = const { Cell::new(None) };
}

fn query_value(search: &str, key: &str) -> Option<String> {
    let query = search.strip_prefix('?').unwrap_or(search);
    serde_urlencoded::from_str::<Vec<(String, String)>>(query)
        .ok()?
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
        .filter(|v| !v.is_empty())
}

impl FittingState {
    /// Create the state (once, in the app root).
    pub(in crate::app) fn provide(session: Session) -> Self {
        let attached = RwSignal::new(Vec::<Attached>::new());
        let selected = RwSignal::new(None::<LinkRef>);
        let worlds = Memo::new(move |_| {
            // See the pending-arrangement effect: follow the active tab's layer store.
            let _ = session.identity.dataset().get();
            let layers = session.resources.workspace().layers.get();
            Arc::new(attached.with(|attached| {
                attached
                    .iter()
                    .map(|a| a.doc.as_ref().map(|doc| model::link_worlds(doc, &layers)).unwrap_or_default())
                    .collect::<Vec<_>>()
            }))
        });
        let listed = Memo::new(move |_| {
            let worlds = worlds.get();
            let selected = selected.get();
            let pairs: Vec<(FittingViewState, Arc<Fitting>)> = attached.with(|attached| {
                attached
                    .iter()
                    .map(|a| (a.view.clone(), a.doc.clone().unwrap_or_else(|| Arc::new(empty_fitting(&a.view.id)))))
                    .collect()
            });
            Arc::new(model::drawn_links(&pairs, &worlds, selected.as_ref()))
        });
        let drawn = Memo::new(move |_| {
            let shown: Vec<bool> = attached.with(|attached| attached.iter().map(|a| a.view.show_overlays).collect());
            model::overlay_links(&listed.get(), &shown)
        });
        let search = web_sys::window().and_then(|w| w.location().search().ok()).unwrap_or_default();
        let pending = query_value(&search, "fitting").map(|f| (f, query_value(&search, "arrangement")));
        let waits_for_view = query_value(&search, "sharedView").is_some();
        let state = Self {
            session,
            attached,
            available: RwSignal::new(Vec::new()),
            selected,
            questions: RwSignal::new(HashMap::new()),
            message: RwSignal::new(None),
            worlds,
            listed,
            drawn,
            pending: StoredValue::new(pending),
            restored: RwSignal::new(0),
            waits_for_view,
            pane_hits: StoredValue::new(HashMap::new()),
            top_overlay_revision: RwSignal::new(0),
        };
        STATE.with(|cell| cell.set(Some(state)));
        provide_context(state);
        volume_links::install(session, state);
        // A different dataset starts without fittings.
        Effect::new(move |previous: Option<Option<String>>| {
            let dataset = session.identity.dataset().get();
            if previous.is_some_and(|previous| previous != dataset) {
                attached.set(Vec::new());
                selected.set(None);
            }
            dataset
        });
        // The URL's fitting (and arrangement) once the layers and any shared view are in place.
        Effect::new(move |_| {
            // The workspace store belongs to the active dataset tab, which is not itself reactive:
            // track the dataset so this effect subscribes to the new tab's layers once it opens.
            let _ = session.identity.dataset().get();
            let has_layers = session.resources.workspace().layers.with(|layers| !layers.is_empty());
            let restored = state.restored.get();
            let ready = has_layers && (!state.waits_for_view || restored > 0);
            if !ready {
                return;
            }
            let Some((id, arrangement)) = state.pending.get_value() else { return };
            let loaded = attached.with(|attached| attached.iter().find(|a| a.view.id == id).map(|a| a.doc.is_some()));
            match loaded {
                None => state.attach(&id, None),
                Some(false) => {}
                Some(true) => {
                    state.pending.set_value(None);
                    if let Some(arrangement) = arrangement {
                        state.apply_arrangement(&id, &arrangement);
                    }
                }
            }
        });
        state
    }

    pub(in crate::app) fn get() -> Option<Self> {
        STATE.with(Cell::get)
    }

    /// Attached fittings with their display state and documents.
    pub(in crate::app) fn attached(self) -> ReadSignal<Vec<Attached>> {
        self.attached.read_only()
    }

    /// Fittings the server holds.
    pub(in crate::app) fn available(self) -> ReadSignal<Vec<FittingSummary>> {
        self.available.read_only()
    }

    /// The selected link.
    pub(in crate::app) fn selected(self) -> ReadSignal<Option<LinkRef>> {
        self.selected.read_only()
    }

    /// Search questions by search status source.
    pub(in crate::app) fn questions(self) -> ReadSignal<HashMap<String, Vec<newvolim_search_status::Question>>> {
        self.questions.read_only()
    }

    /// The latest notice of a fitting action.
    pub(in crate::app) fn message(self) -> ReadSignal<Option<String>> {
        self.message.read_only()
    }

    /// Picking segments of the last scene drawn in a pane.
    pub(in crate::app) fn pane_hits(self, pane: u64) -> Vec<SegmentHit> {
        self.pane_hits.with_value(|m| m.get(&pane).map(|p| p.hits.clone()).unwrap_or_default())
    }

    fn origin(self) -> String {
        self.session.identity.origin().get_untracked()
    }

    /// Refresh the list of fittings the server holds.
    pub(in crate::app) fn refresh_available(self) {
        let origin = self.origin();
        spawn_local(async move {
            let result = async {
                let target = crate::transport::core::route_target::<FittingsList>(
                    &origin,
                    &newvolim_protocol::NoParameters {},
                    &FittingListQuery::default(),
                )?;
                get_route(&target).await.map_err(|e| e.to_string())
            }
            .await;
            match result {
                Ok(list) => {
                    let _ = self.available.try_set(list.fittings);
                }
                Err(error) => {
                    let _ = self.message.try_set(Some(format!("Fittings could not be listed: {error}")));
                }
            }
        });
    }

    /// Attach a fitting to the view (or reload it when attached) and load its document.
    pub(in crate::app) fn attach(self, id: &str, revision: Option<u64>) {
        let present = self.attached.with_untracked(|a| a.iter().any(|a| a.view.id == id));
        if !present {
            let mut view = FittingViewState::new(id);
            view.revision = revision;
            self.attached.update(|a| a.push(Attached { view, doc: None, error: None }));
        }
        self.load(id);
    }

    pub(in crate::app) fn detach(self, id: &str) {
        self.attached.update(|a| a.retain(|a| a.view.id != id));
        if self.selected.with_untracked(|s| s.as_ref().is_some_and(|s| s.fitting == id)) {
            self.selected.set(None);
        }
    }

    /// (Re)load one attached fitting's document (its pinned revision, else the newest).
    pub(in crate::app) fn load(self, id: &str) {
        let Some(revision) = self.attached.with_untracked(|a| a.iter().find(|a| a.view.id == id).map(|a| a.view.revision))
        else {
            return;
        };
        let origin = self.origin();
        let id = id.to_owned();
        spawn_local(async move {
            let result = async {
                let target = crate::transport::core::route_target::<FittingGet>(
                    &origin,
                    &FittingPath { id: id.clone() },
                    &FittingGetQuery { revision },
                )?;
                get_route(&target).await.map_err(|e| e.to_string())
            }
            .await;
            let source = result.as_ref().ok().and_then(|f| f.search.as_ref().map(|s| s.source.clone()));
            let _ = self.attached.try_update(|attached| {
                if let Some(slot) = attached.iter_mut().find(|a| a.view.id == id) {
                    match result {
                        Ok(doc) => {
                            slot.doc = Some(Arc::new(doc));
                            slot.error = None;
                        }
                        Err(error) => slot.error = Some(error),
                    }
                }
            });
            if let Some(source) = source {
                self.load_questions(source);
            }
        });
    }

    /// Load the questions of a search status source (titles and states for the ribbon).
    pub(in crate::app) fn load_questions(self, source: String) {
        let origin = self.origin();
        spawn_local(async move {
            let result = async {
                let target = crate::transport::core::route_target::<newvolim_api_contracts::endpoints::SearchStatusQuestions>(
                    &origin,
                    &newvolim_api_contracts::endpoints::SearchSourcePath { id: source.clone() },
                    &newvolim_protocol::NoParameters {},
                )?;
                get_route(&target).await.map_err(|e| e.to_string())
            }
            .await;
            if let Ok(queue) = result {
                let _ = self.questions.try_update(|q| {
                    q.insert(source, queue.questions);
                });
            }
        });
    }

    /// Change one attached fitting's display state.
    pub(in crate::app) fn update_view(self, id: &str, edit: impl FnOnce(&mut FittingViewState)) {
        self.attached.update(|attached| {
            if let Some(slot) = attached.iter_mut().find(|a| a.view.id == id) {
                edit(&mut slot.view);
            }
        });
    }

    /// Show or hide all overlays of an attached fitting (one undo step). The per-set, per-category and style
    /// settings are kept, so showing them again restores what was drawn before.
    pub(in crate::app) fn set_overlays_shown(self, id: &str, shown: bool) {
        let current = self.attached.with_untracked(|a| a.iter().find(|a| a.view.id == id).map(|a| a.view.show_overlays));
        if current.is_none_or(|current| current == shown) {
            return;
        }
        self.update_view(id, |view| view.show_overlays = shown);
        crate::app::services::app_history::record(
            crate::app::services::app_history::HistoryFeature::FittingOverlays { fitting: id.to_owned(), shown },
            if shown { "Show fitting overlays" } else { "Hide fitting overlays" },
        );
    }

    /// Fittings attached to the view, for a saved or shared view.
    pub(in crate::app) fn capture(self) -> Vec<FittingViewState> {
        self.attached.with_untracked(|a| a.iter().map(|a| a.view.clone()).collect())
    }

    /// Replace the attached fittings with a saved view's and load their documents.
    pub(in crate::app) fn restore(self, views: Vec<FittingViewState>) {
        let unchanged = self.attached.with_untracked(|a| a.iter().map(|a| &a.view).eq(views.iter()));
        if unchanged {
            self.restored.update(|n| *n += 1);
            return;
        }
        let ids: Vec<String> = views.iter().map(|v| v.id.clone()).collect();
        self.attached.set(views.into_iter().map(|view| Attached { view, doc: None, error: None }).collect());
        self.selected.set(None);
        for id in ids {
            self.load(&id);
        }
        self.restored.update(|n| *n += 1);
    }

    /// The link a `LinkRef` names, with its set and fitting.
    pub(in crate::app) fn resolve(self, link: &LinkRef) -> Option<(Arc<Fitting>, usize, usize)> {
        self.attached.with_untracked(|a| {
            let doc = a.iter().find(|a| a.view.id == link.fitting)?.doc.clone()?;
            let s = doc.link_sets.iter().position(|s| s.id == link.set)?;
            let l = doc.link_sets[s].links.iter().position(|l| l.id == link.link)?;
            Some((doc, s, l))
        })
    }

    pub(in crate::app) fn link_ref(self, drawn: &DrawnLink) -> Option<LinkRef> {
        self.attached.with_untracked(|a| {
            let doc = a.get(drawn.fitting)?.doc.clone()?;
            let set = doc.link_sets.get(drawn.set)?;
            Some(LinkRef { fitting: doc.id.clone(), set: set.id.clone(), link: set.links.get(drawn.link)?.id.clone() })
        })
    }

    pub(in crate::app) fn select(self, link: Option<LinkRef>) {
        if self.selected.get_untracked() != link {
            self.selected.set(link);
        }
    }

    /// Remember the picking segments of a pane's last scene.
    pub(in crate::app) fn store_pane_hits(self, pane: u64, plane: Plane, cut: u32, hits: Vec<SegmentHit>) {
        self.pane_hits.update_value(|m| {
            m.insert(pane, PaneHits { plane: Some(plane), cut, hits });
        });
    }

    /// Select the link drawn within `radius` (pane units) of `at` in a pane showing `plane` at `cut`.
    pub(in crate::app) fn pick_plane(self, plane: Plane, cut: u32, at: [f64; 2], radius: f64) -> bool {
        let drawn = self.drawn.get_untracked();
        let hit = self.pane_hits.with_value(|m| {
            m.values()
                .filter(|p| p.plane == Some(plane) && p.cut == cut)
                .find_map(|p| model::pick(&p.hits, at, radius))
        });
        match hit.and_then(|i| drawn.get(i)).and_then(|d| self.link_ref(d)) {
            Some(link) => {
                self.select(Some(link));
                true
            }
            None => false,
        }
    }

    /// Revision of the 3D overlay the view's scene must carry (tracked).
    pub(in crate::app) fn top_overlay_revision(self) -> ReadSignal<u64> {
        self.top_overlay_revision.read_only()
    }

    /// Whether any link is drawn in the 3D view.
    pub(in crate::app) fn has_volume_links(self) -> bool {
        let shown: Vec<bool> = self.attached.with_untracked(|a| a.iter().map(|a| a.view.style.show_3d).collect());
        self.drawn.with_untracked(|d| d.iter().any(|d| shown.get(d.fitting).copied().unwrap_or(false)))
    }

    /// Centre the view on a link's midpoint.
    pub(in crate::app) fn jump_to(self, link: &LinkRef) {
        let Some((doc, s, l)) = self.resolve(link) else { return };
        let index = self.attached.with_untracked(|a| a.iter().position(|a| a.view.id == doc.id));
        let world = index.and_then(|f| self.worlds.with_untracked(|w| w.get(f)?.get(s)?.get(l).copied().flatten()));
        let Some(world) = world else {
            self.message.set(Some("A layer of this link is hidden or not loaded".into()));
            return;
        };
        let middle: [f64; 3] = std::array::from_fn(|d| 0.5 * (world.a[d] + world.b[d]));
        if let Some(voxel) = crate::app::features::layer_pose::world_to_voxel(self.session, middle) {
            self.session.set_focus(voxel);
        }
    }

    fn layers(self) -> Vec<LayerChannelSummary> {
        self.session.resources.workspace().layers.get_untracked()
    }

    fn doc(self, id: &str) -> Option<Arc<Fitting>> {
        self.attached.with_untracked(|a| a.iter().find(|a| a.view.id == id).and_then(|a| a.doc.clone()))
    }

    /// The reference layer (fixed) and the member it shows.
    fn reference(doc: &Fitting, layers: &[LayerChannelSummary], members: &[Option<usize>]) -> Option<(usize, Option<String>)> {
        let reference = layers.iter().position(|l| l.instance_id == "primary" || l.layer_id == 0)?;
        let member = members.iter().position(|m| *m == Some(reference)).map(|i| doc.members[i].id.clone());
        Some((reference, member))
    }

    /// Apply an arrangement: its placements become the layers' placements (one undo step, saved like any pose
    /// edit), relative to the fixed reference layer.
    pub(in crate::app) fn apply_arrangement(self, fitting: &str, arrangement: &str) {
        let Some(doc) = self.doc(fitting) else { return };
        let Some(arr) = doc.arrangements.iter().find(|a| a.id == arrangement) else {
            self.message.set(Some("That arrangement is no longer in the fitting".into()));
            return;
        };
        let layers = self.layers();
        let members = model::resolve_members(&doc, &layers);
        let Some((reference, reference_member)) = Self::reference(&doc, &layers, &members) else { return };
        let poses = model::arrangement_poses(arr, reference_member.as_deref(), effective_placement(&layers[reference]));
        let mut edits = Vec::new();
        let mut missing = 0;
        for (member, pose, visible) in poses {
            let Some(index) = doc.members.iter().position(|m| m.id == member).and_then(|i| members[i]) else {
                missing += 1;
                continue;
            };
            let layer = &layers[index];
            if let Some(visible) = visible {
                if layer.visible != visible {
                    self.session.set_layer_visible(layer.layer_id, visible);
                }
            }
            if index != reference {
                edits.push((layer.layer_id, effective_placement(layer), pose));
            }
        }
        crate::app::features::layer_pose::commit_poses(self.session, &edits);
        self.update_view(fitting, |v| v.active_arrangement = Some(arrangement.to_owned()));
        self.message.set((missing > 0).then(|| format!("{missing} member(s) of this arrangement are not loaded")));
    }

    /// Save the current placements of the fitting's loaded members as a new user arrangement, in the frame of the
    /// active arrangement (so the producer reads it in its own frame).
    pub(in crate::app) fn save_current(self, fitting: &str, label: String) {
        let Some(doc) = self.doc(fitting) else { return };
        let layers = self.layers();
        let members = model::resolve_members(&doc, &layers);
        let Some((reference, reference_member)) = Self::reference(&doc, &layers, &members) else { return };
        let active = self.attached.with_untracked(|a| {
            a.iter().find(|a| a.view.id == fitting).and_then(|a| a.view.active_arrangement.clone())
        });
        let anchor = active
            .as_deref()
            .and_then(|id| doc.arrangements.iter().find(|a| a.id == id))
            .and_then(|a| a.placements.iter().find(|p| Some(&p.member) == reference_member.as_ref()))
            .and_then(|p| RigidPlacement::new(p.placement.rotation_xyzw, p.placement.translation_xyz).ok())
            .unwrap_or(RigidPlacement::IDENTITY);
        let reference_now = effective_placement(&layers[reference]);
        let placements: Vec<MemberPlacement> = doc
            .members
            .iter()
            .zip(&members)
            .filter_map(|(member, index)| {
                let layer = &layers[(*index)?];
                Some(MemberPlacement {
                    member: member.id.clone(),
                    placement: model::arrangement_placement(effective_placement(layer), reference_now, anchor)?,
                    visible: Some(layer.visible),
                })
            })
            .collect();
        let now = js_sys::Date::now() as u64;
        let id = format!("user-{now}");
        let arrangement = Arrangement {
            id: id.clone(),
            label: if label.trim().is_empty() { format!("Saved {}", js_sys::Date::new_0().to_locale_string("en-GB", &wasm_bindgen::JsValue::UNDEFINED)) } else { label },
            kind: "user".into(),
            author: Author::User,
            score: None,
            placements,
            created_at_ms: 0,
            metadata: serde_json::json!({ "basedOn": active, "savedFrom": "rozt" }),
        };
        let origin = self.origin();
        let fitting = fitting.to_owned();
        let saved_label = arrangement.label.clone();
        spawn_local(async move {
            let result = async {
                let target = crate::transport::core::route_target::<FittingArrangementPut>(
                    &origin,
                    &FittingPartPath { id: fitting.clone(), part: id.clone() },
                    &FittingWriteQuery::default(),
                )?;
                put_route(&target, &arrangement).await.map_err(|e| e.to_string())
            }
            .await;
            match result {
                Ok(receipt) => {
                    self.update_view(&fitting, |v| {
                        v.active_arrangement = Some(id.clone());
                        if v.revision.is_some() {
                            v.revision = Some(receipt.revision);
                        }
                    });
                    self.message.set(Some(format!("Saved \u{201c}{saved_label}\u{201d}")));
                    self.load(&fitting);
                }
                Err(error) => self.message.set(Some(format!("Saving failed: {error}"))),
            }
        });
    }

    /// Lay every layer out on a grid: one row per group (the fitting's member groups, else the layer name without
    /// its trailing letters) or, with `by_group` false, a square grid in name order. One undo step.
    pub(in crate::app) fn lay_out(self, by_group: bool) {
        let layers = self.layers();
        let groups: HashMap<usize, (Option<String>, Option<f64>)> = self.attached.with_untracked(|attached| {
            let mut out = HashMap::new();
            for doc in attached.iter().filter_map(|a| a.doc.as_ref()) {
                for (member, index) in doc.members.iter().zip(model::resolve_members(doc, &layers)) {
                    if let Some(index) = index {
                        out.entry(index).or_insert((member.group.clone(), member.order));
                    }
                }
            }
            out
        });
        let reference = layers.iter().position(|l| l.instance_id == "primary" || l.layer_id == 0);
        let mut items = Vec::new();
        let mut ids = Vec::new();
        for (index, layer) in layers.iter().enumerate() {
            let Some((centre_local, size_local)) = model::layer_box(layer) else { continue };
            let name = crate::app::features::selection::display_name(layer);
            let (group, order) = groups.get(&index).cloned().unwrap_or((None, None));
            items.push(model::LayoutItem {
                group: by_group.then(|| group.unwrap_or_else(|| model::name_group(&name))),
                order,
                name,
                centre_local,
                size_local,
                current: effective_placement(layer),
                reference: Some(index) == reference,
            });
            ids.push(layer.layer_id);
        }
        let poses = model::grid_layout(&items);
        let edits: Vec<_> = ids
            .iter()
            .zip(&items)
            .zip(poses)
            .filter(|((_, item), _)| !item.reference)
            .map(|((id, item), pose)| (*id, item.current, pose))
            .collect();
        crate::app::features::layer_pose::commit_poses(self.session, &edits);
    }
}

fn empty_fitting(id: &str) -> Fitting {
    Fitting {
        schema: newvolim_fitting::SCHEMA.into(),
        id: id.into(),
        title: String::new(),
        revision: 0,
        updated_at_ms: 0,
        members: Vec::new(),
        arrangements: Vec::new(),
        link_sets: Vec::new(),
        search: None,
        questions: Vec::new(),
        view: None,
        metadata: serde_json::Value::Null,
    }
}
