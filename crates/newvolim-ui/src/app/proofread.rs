//! Proofreading of a label layer's fragment -> segment map: the Proofread ribbon tab, its
//! tools (select, merge, split, detach), undo/redo, "show fragments", and the label context
//! menu's proofreading commands. Every edit is sent with the map revision this client last
//! saw; a 409 (another edit got there first) refreshes the status and says so.

use super::*;

/// The active proofreading tool. Clicks go to it while the annotation tool is Select.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProofTool {
    Select,
    /// Click segment A, then segment B.
    Merge,
    /// Place seed points of part A and part B inside one segment, then Apply.
    Split,
    /// Click a fragment to move it into a new segment.
    Detach,
}

impl ProofTool {
    pub fn label(self) -> &'static str {
        match self {
            Self::Select => "Select",
            Self::Merge => "Merge",
            Self::Split => "Split",
            Self::Detach => "Detach",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Select => "Select a segment (V)",
            Self::Merge => "Merge: click segment A, then segment B (M)",
            Self::Split => "Split: click seeds of part A and part B inside one segment, then Apply or Enter; Esc cancels (S)",
            Self::Detach => "Detach: click a fragment to move it into a new segment (D)",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Select => "v",
            Self::Merge => "m",
            Self::Split => "s",
            Self::Detach => "d",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SeedSide {
    #[default]
    A,
    B,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProofreadState {
    /// The label layer being proofread; `None` picks the first with a segment map.
    pub layer: Option<String>,
    pub tool: Option<ProofTool>,
    pub merge_first: Option<u64>,
    /// The segment the split seeds lie in (set by the first seed).
    pub split_segment: Option<u64>,
    /// Seeds as level-0 voxels `[x, y, z]`.
    pub seeds_a: Vec<[u32; 3]>,
    pub seeds_b: Vec<[u32; 3]>,
    pub side: SeedSide,
    pub selected: Option<u64>,
    pub selected_fragments: Option<usize>,
    pub show_fragments: bool,
    /// The last result or error, shown in the ribbon.
    pub message: Option<String>,
    pub busy: bool,
}

/// Proofreading commands carried by the label context menu.
#[derive(Clone, Debug, PartialEq)]
pub struct ProofContext {
    pub layer: String,
    pub segment: u64,
    pub xyz: [u32; 3],
}

fn conflict_message(action: &str, message: &str) -> String {
    if message.contains(" 409 ") || message.contains("revision conflict") {
        format!("{action}: the map was edited elsewhere; refreshed, try again")
    } else {
        format!("{action} failed: {message}")
    }
}

impl Session {
    /// The label layer the Proofread tab acts on.
    pub(super) fn proof_layer(self) -> Option<LabelUiState> {
        let wanted = self.proofread.with_untracked(|state| state.layer.clone());
        Self::pick_proof_layer(&self.label_layers.get_untracked(), wanted.as_deref())
    }

    pub(super) fn pick_proof_layer(
        layers: &[LabelUiState],
        wanted: Option<&str>,
    ) -> Option<LabelUiState> {
        let candidates = || {
            layers.iter().filter(|layer| {
                layer.summary.has_segment_map
                    || layer.segment_map.as_ref().is_some_and(|m| m.present)
            })
        };
        wanted
            .and_then(|name| candidates().find(|layer| layer.summary.name == name))
            .or_else(|| candidates().next())
            .cloned()
    }

    /// Whether "show fragments" applies to tiles of label `name`.
    pub(super) fn shows_fragments(self, name: &str) -> bool {
        let (show, wanted) = self
            .proofread
            .with(|state| (state.show_fragments, state.layer.clone()));
        show && Self::pick_proof_layer(&self.label_layers.get(), wanted.as_deref())
            .is_some_and(|layer| layer.summary.name == name)
    }

    pub(super) fn set_proof_tool(self, tool: Option<ProofTool>) {
        if tool.is_some() {
            self.annotation_tool.set(AnnotationTool::Select);
            self.annotation_draft.set(Vec::new());
        }
        self.proofread.update(|state| {
            state.tool = tool;
            state.merge_first = None;
            if tool != Some(ProofTool::Split) {
                state.split_segment = None;
                state.seeds_a.clear();
                state.seeds_b.clear();
                state.side = SeedSide::A;
            }
        });
    }

    fn proof_message(self, message: impl Into<String>) {
        let message = message.into();
        self.proofread.update(|state| {
            state.message = Some(message);
            state.busy = false;
        });
    }

    fn proof_failed(self, name: &str, action: &str, message: String) {
        let text = conflict_message(action, &message);
        self.proof_message(text.clone());
        self.fail(text);
        let _ = name;
        self.refresh_segment_maps(false);
    }

    fn proof_revision(self, name: &str) -> u64 {
        self.label_layers
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == name)
            .and_then(|layer| layer.segment_map.as_ref().map(|m| m.revision))
            .unwrap_or(0)
    }

    fn proof_url(self, name: &str, suffix: &str) -> Option<String> {
        let dataset = self.dataset.get_untracked()?;
        Some(format!(
            "{}{suffix}",
            segment_map_url(&self.origin.get_untracked(), &dataset, name)
        ))
    }

    /// Select segment `id` of the proofread layer and fetch its fragment count.
    pub(super) fn select_proof_segment(self, name: String, id: u64) {
        self.proofread.update(|state| {
            state.selected = (id != 0).then_some(id);
            state.selected_fragments = None;
        });
        self.label_layers.update(|layers| {
            if let Some(layer) = layers.iter_mut().find(|layer| layer.summary.name == name) {
                layer.selected = (id != 0).then(|| LabelInspection {
                    id,
                    name: None,
                    acronym: None,
                    fragment: None,
                });
            }
        });
        self.feature_generation.update(|v| *v = v.wrapping_add(1));
        if id == 0 {
            return;
        }
        let Some(url) = self.proof_url(&name, &format!("/segments/{id}")) else {
            return;
        };
        spawn_local(async move {
            if let Ok(info) = get_json::<SegmentInfo>(&url).await {
                self.proofread.update(|state| {
                    if state.selected == Some(info.segment) {
                        state.selected_fragments = Some(info.fragment_count);
                    }
                });
            }
        });
    }

    /// Show only segment `id` of label `name`.
    pub(super) fn isolate_proof_segment(self, name: String, id: u64) {
        self.select_proof_segment(name.clone(), id);
        self.label_layers.update(|layers| {
            if let Some(layer) = layers.iter_mut().find(|layer| layer.summary.name == name) {
                layer.isolate = true;
            }
        });
        self.feature_generation.update(|v| *v = v.wrapping_add(1));
    }

    /// A click on the proofread layer while a proofreading tool is active. Returns whether the
    /// click was consumed.
    pub(super) fn proof_click(self, name: &str, value: &LabelInspection, xyz: [u32; 3]) -> bool {
        let Some(tool) = self.proofread.with_untracked(|state| state.tool) else {
            return false;
        };
        if self.annotation_tool.get_untracked() != AnnotationTool::Select
            || self
                .proof_layer()
                .is_none_or(|layer| layer.summary.name != name)
        {
            return false;
        }
        let id = value.id;
        match tool {
            ProofTool::Select => self.select_proof_segment(name.to_owned(), id),
            ProofTool::Merge => {
                if id == 0 {
                    return true;
                }
                match self.proofread.with_untracked(|state| state.merge_first) {
                    None => {
                        self.proofread.update(|state| {
                            state.merge_first = Some(id);
                            state.message = Some(format!("Merge {id} with: click segment B"));
                        });
                        self.select_proof_segment(name.to_owned(), id);
                    }
                    Some(first) if first != id => {
                        self.proofread.update(|state| state.merge_first = None);
                        self.proof_merge(name.to_owned(), first, id);
                    }
                    Some(_) => {}
                }
            }
            ProofTool::Split => self.add_split_seed(name, id, xyz),
            ProofTool::Detach => {
                if id != 0 {
                    self.proof_detach(name.to_owned(), xyz);
                }
            }
        }
        true
    }

    /// Add a seed at `xyz` (in segment `id`) to the active side.
    pub(super) fn add_split_seed(self, name: &str, id: u64, xyz: [u32; 3]) {
        if id == 0 {
            self.proof_message("Split seeds must lie inside a segment");
            return;
        }
        let segment = self.proofread.with_untracked(|state| state.split_segment);
        if segment.is_some_and(|segment| segment != id) {
            self.proof_message(format!(
                "That point is in segment {id}; the split seeds are in segment {}",
                segment.unwrap_or(0)
            ));
            return;
        }
        let first = segment.is_none();
        self.proofread.update(|state| {
            state.split_segment = Some(id);
            match state.side {
                SeedSide::A => state.seeds_a.push(xyz),
                SeedSide::B => state.seeds_b.push(xyz),
            }
            // The usual split is one seed per side: after the first A seed, go to B.
            if first && state.side == SeedSide::A {
                state.side = SeedSide::B;
            }
            state.message = Some(format!(
                "Split {id}: {} A seed(s), {} B seed(s){}",
                state.seeds_a.len(),
                state.seeds_b.len(),
                if state.seeds_a.is_empty() || state.seeds_b.is_empty() {
                    ""
                } else {
                    " (Enter applies)"
                }
            ));
        });
        if first {
            self.select_proof_segment(name.to_owned(), id);
        }
    }

    /// Start split mode with the point `xyz` of segment `id` as the first A seed.
    pub(super) fn start_split_at(self, name: String, id: u64, xyz: [u32; 3]) {
        self.proofread
            .update(|state| state.layer = Some(name.clone()));
        self.set_proof_tool(Some(ProofTool::Split));
        self.proofread.update(|state| {
            state.split_segment = None;
            state.seeds_a.clear();
            state.seeds_b.clear();
            state.side = SeedSide::A;
        });
        self.add_split_seed(&name, id, xyz);
    }

    pub(super) fn cancel_split(self) {
        self.proofread.update(|state| {
            state.split_segment = None;
            state.seeds_a.clear();
            state.seeds_b.clear();
            state.side = SeedSide::A;
            state.merge_first = None;
            state.message = Some("Cancelled".into());
        });
    }

    pub(super) fn proof_merge(self, name: String, a: u64, b: u64) {
        let Some(url) = self.proof_url(&name, "/merge") else {
            return;
        };
        let request = SegmentMergeRequest {
            expected_revision: self.proof_revision(&name),
            a,
            b,
        };
        self.proofread.update(|state| state.busy = true);
        spawn_local(async move {
            match post_json::<serde_json::Value, _>(&url, &request).await {
                Ok(response) => {
                    let survivor = response
                        .pointer("/edit/segments/0")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(a);
                    if let Some(status) = response
                        .get("status")
                        .cloned()
                        .and_then(|v| serde_json::from_value::<SegmentMapStatus>(v).ok())
                    {
                        self.set_segment_map_status(&name, status);
                    }
                    self.proof_message(format!("Merged {a} and {b} into {survivor}"));
                    self.select_proof_segment(name, survivor);
                }
                Err(message) => self.proof_failed(&name, &format!("Merge {a} + {b}"), message),
            }
        });
    }

    /// Merge segment `id` into the selected segment.
    pub(super) fn merge_with_selected(self, name: String, id: u64) {
        match self.proofread.with_untracked(|state| state.selected) {
            Some(selected) if selected != id => self.proof_merge(name, selected, id),
            Some(_) => self.proof_message("That is the selected segment"),
            None => self.proof_message("Select a segment first"),
        }
    }

    pub(super) fn apply_split(self) {
        let Some(layer) = self.proof_layer() else {
            return;
        };
        let name = layer.summary.name.clone();
        let (segment, seeds_a, seeds_b) = self.proofread.with_untracked(|state| {
            (
                state.split_segment,
                state.seeds_a.clone(),
                state.seeds_b.clone(),
            )
        });
        if seeds_a.is_empty() || seeds_b.is_empty() {
            self.proof_message("A split needs at least one A seed and one B seed");
            return;
        }
        let Some(url) = self.proof_url(&name, "/split") else {
            return;
        };
        let zyx = |seeds: Vec<[u32; 3]>| seeds.into_iter().map(|[x, y, z]| [z, y, x]).collect();
        let request = SegmentSplitRequest {
            expected_revision: self.proof_revision(&name),
            segment,
            seeds_a: zyx(seeds_a),
            seeds_b: zyx(seeds_b),
            t: self.timepoint.get_untracked(),
        };
        self.proofread.update(|state| {
            state.busy = true;
            state.message = Some("Splitting…".into());
        });
        spawn_local(async move {
            match post_json::<SegmentSplitResponse, _>(&url, &request).await {
                Ok(response) => {
                    self.set_segment_map_status(&name, response.status.clone());
                    self.proofread.update(|state| {
                        state.split_segment = None;
                        state.seeds_a.clear();
                        state.seeds_b.clear();
                        state.side = SeedSide::A;
                    });
                    self.proof_message(format!(
                        "Split: {} keeps {} fragment(s), new segment {} has {} ({} faces cut)",
                        response.segment_a,
                        response.fragments_a,
                        response.segment_b,
                        response.fragments_b,
                        response.cut_edges
                    ));
                    self.select_proof_segment(name, response.segment_a);
                }
                Err(message) => self.proof_failed(&name, "Split", message),
            }
        });
    }

    pub(super) fn proof_detach(self, name: String, [x, y, z]: [u32; 3]) {
        let Some(url) = self.proof_url(&name, "/detach") else {
            return;
        };
        let request = SegmentDetachRequest {
            expected_revision: self.proof_revision(&name),
            point: [z, y, x],
            t: self.timepoint.get_untracked(),
        };
        self.proofread.update(|state| state.busy = true);
        spawn_local(async move {
            match post_json::<serde_json::Value, _>(&url, &request).await {
                Ok(response) => {
                    let new_id = response
                        .pointer("/edit/segments/0")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    if let Some(status) = response
                        .get("status")
                        .cloned()
                        .and_then(|v| serde_json::from_value::<SegmentMapStatus>(v).ok())
                    {
                        self.set_segment_map_status(&name, status);
                    }
                    self.proof_message(format!("Detached the fragment into segment {new_id}"));
                    self.select_proof_segment(name, new_id);
                }
                Err(message) => self.proof_failed(&name, "Detach", message),
            }
        });
    }

    /// Undo (`redo == false`) or redo the proofread layer's latest map edit.
    pub(super) fn proof_history(self, redo: bool) {
        let Some(layer) = self.proof_layer() else {
            return;
        };
        let name = layer.summary.name.clone();
        let suffix = if redo { "/redo" } else { "/undo" };
        let Some(url) = self.proof_url(&name, suffix) else {
            return;
        };
        let request = SegmentUndoRequest {
            expected_revision: self.proof_revision(&name),
        };
        let action = if redo { "Redo" } else { "Undo" };
        self.proofread.update(|state| state.busy = true);
        spawn_local(async move {
            match post_json::<serde_json::Value, _>(&url, &request).await {
                Ok(response) => {
                    if let Some(status) = response
                        .get("status")
                        .cloned()
                        .and_then(|v| serde_json::from_value::<SegmentMapStatus>(v).ok())
                    {
                        self.set_segment_map_status(&name, status);
                    }
                    let op = response
                        .pointer("/edit/segments")
                        .map(|v| v.to_string())
                        .unwrap_or_default();
                    self.proof_message(format!("{action} done (segments {op})"));
                    let selected = self.proofread.with_untracked(|state| state.selected);
                    if let Some(selected) = selected {
                        self.select_proof_segment(name, selected);
                    }
                }
                Err(message) => self.proof_failed(&name, action, message),
            }
        });
    }

    /// Keyboard shortcuts of the Proofread tab; returns whether the key was handled.
    pub(super) fn proof_shortcut(self, ev: &web_sys::KeyboardEvent) -> bool {
        if self.proof_layer().is_none() {
            return false;
        }
        let tool = self.proofread.with_untracked(|state| state.tool);
        let key = ev.key();
        let plain = !(ev.ctrl_key() || ev.meta_key() || ev.alt_key());
        if (ev.ctrl_key() || ev.meta_key()) && tool.is_some() {
            if key.eq_ignore_ascii_case("z") {
                self.proof_history(ev.shift_key());
                return true;
            }
            if key.eq_ignore_ascii_case("y") {
                self.proof_history(true);
                return true;
            }
            return false;
        }
        if !plain {
            return false;
        }
        if tool == Some(ProofTool::Split) {
            match key.as_str() {
                "Enter" => {
                    self.apply_split();
                    return true;
                }
                "Escape" => {
                    let pending = self.proofread.with_untracked(|state| {
                        !state.seeds_a.is_empty() || !state.seeds_b.is_empty()
                    });
                    if pending {
                        self.cancel_split();
                        return true;
                    }
                }
                "a" | "A" => {
                    self.proofread.update(|state| state.side = SeedSide::A);
                    return true;
                }
                "b" | "B" => {
                    self.proofread.update(|state| state.side = SeedSide::B);
                    return true;
                }
                _ => {}
            }
        }
        if key == "Escape" && tool == Some(ProofTool::Merge) {
            if self
                .proofread
                .with_untracked(|state| state.merge_first.is_some())
            {
                self.cancel_split();
                return true;
            }
        }
        if key == "Escape" && tool.is_some() {
            self.set_proof_tool(None);
            return false;
        }
        for candidate in [
            ProofTool::Select,
            ProofTool::Merge,
            ProofTool::Split,
            ProofTool::Detach,
        ] {
            if key.eq_ignore_ascii_case(candidate.key()) {
                self.set_proof_tool(Some(candidate));
                return true;
            }
        }
        if key.eq_ignore_ascii_case("f") {
            self.proofread
                .update(|state| state.show_fragments = !state.show_fragments);
            self.tile_generation.update(|v| *v = v.wrapping_add(1));
            return true;
        }
        false
    }
}

/// The Proofread ribbon tab.
#[component]
pub fn ProofreadTab() -> impl IntoView {
    let session = expect_context::<Session>();
    let state = session.proofread;
    let layers = move || {
        session
            .label_layers
            .get()
            .into_iter()
            .filter(|layer| {
                layer.summary.has_segment_map
                    || layer.segment_map.as_ref().is_some_and(|m| m.present)
            })
            .collect::<Vec<_>>()
    };
    let current = move || {
        let wanted = state.with(|s| s.layer.clone());
        Session::pick_proof_layer(&session.label_layers.get(), wanted.as_deref())
    };
    let can_split = move || {
        current().is_some_and(|layer| {
            layer.summary.has_region_graph
                || layer.segment_map.as_ref().is_some_and(|m| m.region_graph)
        })
    };
    let tool_button = move |tool: ProofTool| {
        view! {
            <button class="tool-button" title=tool.title() aria-label=tool.label()
                disabled=move || session.readonly() && tool != ProofTool::Select
                    || (tool == ProofTool::Split && !can_split())
                class:active=move || state.with(|s| s.tool == Some(tool))
                    && session.annotation_tool.get() == AnnotationTool::Select
                on:click=move |_| {
                    let active = state.with_untracked(|s| s.tool == Some(tool));
                    session.set_proof_tool(if active { None } else { Some(tool) });
                }>{tool.label()}</button>
        }
    };
    view! {
        <Show when=move || { layers().len() > 1 }>
            <RibbonGroupView label="Layer">
                <select aria-label="Proofread layer" on:change=move |ev| {
                    let name = event_target_value(&ev);
                    state.update(|s| s.layer = Some(name));
                    session.tile_generation.update(|v| *v = v.wrapping_add(1));
                }>
                    {move || {
                        let selected = current().map(|layer| layer.summary.name);
                        layers().into_iter().map(|layer| {
                            let name = layer.summary.name.clone();
                            let is = selected.as_deref() == Some(name.as_str());
                            view! { <option value=name.clone() prop:selected=is>{name.clone()}</option> }
                        }).collect_view()
                    }}
                </select>
            </RibbonGroupView>
        </Show>
        <RibbonGroupView label="Tools">
            {[ProofTool::Select, ProofTool::Merge, ProofTool::Split, ProofTool::Detach]
                .into_iter().map(tool_button).collect_view()}
        </RibbonGroupView>
        <Show when=move || state.with(|s| s.tool == Some(ProofTool::Split))>
            <RibbonGroupView label="Split">
                <button class="tool-button proof-seed-a" title="Clicks add part A seeds (A)"
                    class:active=move || state.with(|s| s.side == SeedSide::A)
                    on:click=move |_| state.update(|s| s.side = SeedSide::A)>
                    {move || format!("A ({})", state.with(|s| s.seeds_a.len()))}</button>
                <button class="tool-button proof-seed-b" title="Clicks add part B seeds (B)"
                    class:active=move || state.with(|s| s.side == SeedSide::B)
                    on:click=move |_| state.update(|s| s.side = SeedSide::B)>
                    {move || format!("B ({})", state.with(|s| s.seeds_b.len()))}</button>
                <button class="tool-button" title="Split the segment between the A and B seeds (Enter)"
                    disabled=move || state.with(|s| s.busy || s.seeds_a.is_empty() || s.seeds_b.is_empty())
                    on:click=move |_| session.apply_split()>"Apply"</button>
                <button class="tool-button" title="Clear the seeds (Esc)"
                    on:click=move |_| session.cancel_split()>"Cancel"</button>
            </RibbonGroupView>
        </Show>
        <RibbonGroupView label="History">
            <button class="tool-button" title="Undo the latest map edit (Ctrl+Z while a proofreading tool is active)"
                aria-label="Undo map edit"
                disabled=move || session.readonly() || !current().and_then(|l| l.segment_map).is_some_and(|m| m.can_undo)
                on:click=move |_| session.proof_history(false)>"↶ Undo"</button>
            <button class="tool-button" title="Redo the latest undone map edit (Ctrl+Shift+Z / Ctrl+Y)"
                aria-label="Redo map edit"
                disabled=move || session.readonly() || !current().and_then(|l| l.segment_map).is_some_and(|m| m.can_redo)
                on:click=move |_| session.proof_history(true)>"↷ Redo"</button>
        </RibbonGroupView>
        <RibbonGroupView label="Display">
            <label class="ribbon-check" title="Draw the boundaries between the fragments of each segment, lighter than segment boundaries (F)">
                <input type="checkbox" prop:checked=move || state.with(|s| s.show_fragments)
                    on:change=move |ev| {
                        let checked = event_target_checked(&ev);
                        state.update(|s| s.show_fragments = checked);
                        session.tile_generation.update(|v| *v = v.wrapping_add(1));
                    }/>" Show fragments"
            </label>
            <label class="ribbon-check" title="Show only the selected segment">
                <input type="checkbox"
                    prop:checked=move || current().is_some_and(|l| l.isolate)
                    on:change=move |ev| {
                        let checked = event_target_checked(&ev);
                        if let Some(layer) = current() {
                            let name = layer.summary.name;
                            session.label_layers.update(|layers| {
                                if let Some(v) = layers.iter_mut().find(|v| v.summary.name == name) {
                                    v.isolate = checked;
                                }
                            });
                            session.feature_generation.update(|v| *v = v.wrapping_add(1));
                        }
                    }/>" Isolate"
            </label>
        </RibbonGroupView>
        <RibbonGroupView label="Status">
            <div class="proof-status" aria-live="polite">
                <span>{move || {
                    let layer = current();
                    let revision = layer.as_ref().and_then(|l| l.segment_map.as_ref()).map(|m| m.revision);
                    let (selected, fragments) = state.with(|s| (s.selected, s.selected_fragments));
                    format!(
                        "{} · rev {} · segment {} · {} fragment(s)",
                        layer.map(|l| l.summary.name).unwrap_or_default(),
                        revision.map_or("–".into(), |r| r.to_string()),
                        selected.map_or("–".into(), |s| s.to_string()),
                        fragments.map_or("–".into(), |f| f.to_string()),
                    )
                }}</span>
                <span class="proof-message">{move || state.with(|s| s.message.clone().unwrap_or_default())}</span>
            </div>
        </RibbonGroupView>
    }
}

/// [`ribbon::RibbonGroup`]'s markup, usable from this module.
#[component]
fn RibbonGroupView(label: &'static str, children: Children) -> impl IntoView {
    view! {
        <div class="ribbon-group">
            <div class="ribbon-group-body">{children()}</div>
            <div class="ribbon-group-label">{label}</div>
        </div>
    }
}
