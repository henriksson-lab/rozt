//! Proofreading of a label layer's fragment -> segment map: the Proofread ribbon tab, its
//! label feature service and view,
//! tools (select, merge, split, detach), undo/redo, "show fragments", and the label context
//! menu's proofreading commands. Every edit is sent with the map revision this client last
//! saw; a typed revision conflict refreshes the status and says so.

use crate::app::application::session::Session;
use crate::app::features::labels::ui_state::LabelUiState;
use crate::app::services::annotation_store::AnnotationCommand;
use crate::app::services::feature_store::LabelCommand;
use crate::app::services::feature_store::LayerId;
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;
use newvolim_protocol::{
    LabelInspection, LabelPaintConflictPolicy, LabelPaintRequest, LabelPaintTarget, LabelSummary,
    SegmentDetachRequest, SegmentMergeRequest, SegmentSplitRequest, SegmentUndoRequest,
};

pub(in crate::app) fn typed_display_entity(
    summary: &LabelSummary,
    local_id: u64,
    timepoint: u32,
) -> Option<crate::label_map_compat::EntityKey> {
    let graph = summary.identity_graph.as_ref()?;
    let description = graph.domains.get(&graph.default_display_domain)?;
    Some(crate::label_map_compat::EntityKey {
        domain: graph.default_display_domain.clone(),
        id: match description.scope {
            crate::label_map_compat::IdScope::Dataset => {
                crate::label_map_compat::ScopedId::dataset(local_id)
            }
            crate::label_map_compat::IdScope::Timepoint => {
                crate::label_map_compat::ScopedId::at_time(timepoint, local_id)
            }
        },
    })
}

/// The active proofreading tool. Clicks go to it while the annotation tool is Select.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProofTool {
    Select,
    /// Sample a segment on pointer-down and paint that frozen identity for the whole drag.
    Paint,
    /// Paint the frontmost visible image isosurface in the 3D pane.
    SurfacePaint,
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
            Self::Paint => "Paint",
            Self::SurfacePaint => "Paint 3D",
            Self::Merge => "Merge",
            Self::Split => "Split",
            Self::Detach => "Detach",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Select => "Select a segment (V)",
            Self::Paint => {
                "Pick an object and paint its identity; start on background to erase (B)"
            }
            Self::SurfacePaint => "Paint the visible isosurface; Shift-drag pans, the Orbit button in the 3D pane orbits",
            Self::Merge => "Merge: click segment A, then segment B (M)",
            Self::Split => {
                "Split: click seeds of part A and part B inside one segment, then Apply or Enter; Esc cancels"
            }
            Self::Detach => "Detach: click a fragment to move it into a new segment",
        }
    }

    pub(in crate::app) fn key(self) -> &'static str {
        match self {
            Self::Select => "v",
            Self::Paint => "b",
            Self::SurfacePaint => "",
            Self::Merge => "m",
            Self::Split => "s",
            Self::Detach => "d",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SurfacePaintMode {
    #[default]
    NewObject,
    Selected,
    Sample,
    Erase,
}
impl SurfacePaintMode {
    pub fn key(self) -> &'static str {
        match self {
            Self::NewObject => "new",
            Self::Selected => "selected",
            Self::Sample => "sample",
            Self::Erase => "erase",
        }
    }
    pub fn from_key(value: &str) -> Self {
        match value {
            "selected" => Self::Selected,
            "sample" => Self::Sample,
            "erase" => Self::Erase,
            _ => Self::NewObject,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SeedSide {
    #[default]
    A,
    B,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProofreadState {
    /// The label layer being inspected or edited; `None` picks a visible layer, then the first.
    pub target_layer: Option<LayerId>,
    pub tool: Option<ProofTool>,
    pub merge_first: Option<u64>,
    /// The segment the split seeds lie in (set by the first seed).
    pub split_segment: Option<u64>,
    /// Seeds as level-0 voxels `[x, y, z]`.
    pub seeds_a: Vec<[u32; 3]>,
    pub seeds_b: Vec<[u32; 3]>,
    pub side: SeedSide,
    /// Async fragment metadata is qualified by the FeatureStore selection it describes. It is
    /// never an independent selection authority.
    pub fragment_count: Option<(LayerId, u64, usize)>,
    /// The last result or error, shown in the ribbon.
    pub message: Option<String>,
    pub busy: bool,
    /// Brush diameter in CSS pixels. The pane converts it to level-zero voxels per stroke.
    pub paint_diameter: f64,
    /// Continue painting the selected object even when a stroke starts on background.
    pub paint_lock_target: bool,
    pub paint_conflict: LabelPaintConflictPolicy,
    pub surface_paint_mode: SurfacePaintMode,
}

impl Default for ProofreadState {
    fn default() -> Self {
        Self {
            target_layer: None,
            tool: None,
            merge_first: None,
            split_segment: None,
            seeds_a: Vec::new(),
            seeds_b: Vec::new(),
            side: SeedSide::A,
            fragment_count: None,
            message: None,
            busy: false,
            paint_diameter: 24.0,
            paint_lock_target: false,
            paint_conflict: LabelPaintConflictPolicy::Overwrite,
            surface_paint_mode: SurfacePaintMode::NewObject,
        }
    }
}

/// Proofreading commands carried by the label context menu.
#[derive(Clone, Debug, PartialEq)]
pub struct ProofContext {
    pub layer: String,
    pub segment: u64,
    pub xyz: [u32; 3],
}

/// The Proofread ribbon tab.
#[component]
pub fn ProofreadTab() -> impl IntoView {
    let session = expect_context::<Session>();
    let state = session.resources.measurements().proofread();
    let layers = move || session.resources.features().label_layers().get();
    let current = move || {
        let wanted = state.with(|s| s.target_layer.clone());
        session.proofread.pick_layer(
            &session.resources.features().label_layers().get(),
            wanted.as_ref().map(LayerId::as_str),
        )
    };
    // A normal image click can select a visible label before the Mask layer chooser has
    // followed it. Display actions should follow that real selection instead of silently acting
    // on an unselected layer.
    let selected_layer = move || {
        current()
            .filter(|layer| layer.selected.is_some())
            .or_else(|| layers().into_iter().find(|layer| layer.selected.is_some()))
    };
    let can_split = move || {
        current().is_some_and(|layer| {
            (layer.summary.has_segment_map || layer.segment_map.as_ref().is_some_and(|m| m.present))
                && (layer.summary.has_region_graph
                    || layer.segment_map.as_ref().is_some_and(|m| m.region_graph))
        })
    };
    let can_edit_map = move || {
        current().is_some_and(|layer| {
            layer.summary.has_segment_map
                || layer.segment_map.as_ref().is_some_and(|map| map.present)
        })
    };
    // FeatureStore is the sole label-selection authority. The proofreading workflow merely picks
    // which selected layer its edit commands target.
    let active_selection = move || {
        if let Some(layer) = selected_layer() {
            let id = layer.selected.as_ref().map(|selected| selected.id)?;
            return Some((layer, id));
        }
        let layer = current()?;
        let id = layer.selected.as_ref().map(|selection| selection.id)?;
        Some((layer, id))
    };
    let tool_button = move |tool: ProofTool| {
        view! {
            <button class="tool-button" title=tool.title() aria-label=tool.label()
                disabled=move || session.readonly() && tool != ProofTool::Select
                    || (!matches!(tool, ProofTool::Select | ProofTool::Paint | ProofTool::SurfacePaint) && !can_edit_map())
                    || (tool == ProofTool::Split && !can_split())
                class:active=move || state.with(|s| s.tool == Some(tool))
                    && session.resources.annotations().tool.get() == AnnotationTool::Select
                on:click=move |_| {
                    let active = state.with_untracked(|s| s.tool == Some(tool));
                    session.proofread.set_tool(if active { None } else { Some(tool) });
                }>{tool.label()}</button>
        }
    };
    view! {
        <crate::app::features::labels::surface_paint_view::NewPaintLayerControl session=session/>
        <Show when=move || { layers().len() > 1 }>
            <RibbonGroupView label="Layer">
                <select aria-label="Label layer" on:change=move |ev| {
                    let name = event_target_value(&ev);
                    session.resources.measurements().apply(crate::app::services::measurement_store::MeasurementCommand::Proofread(
                        crate::app::services::measurement_store::ProofreadTransition::LayerSelected { layer: LayerId::new(name.clone()) },
                    ));
                    session.dispatch_label(LabelCommand::SetVisible { layer: LayerId::new(name), value: true });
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
            {[ProofTool::Select, ProofTool::Paint, ProofTool::SurfacePaint, ProofTool::Merge, ProofTool::Split, ProofTool::Detach]
                .into_iter().map(tool_button).collect_view()}
        </RibbonGroupView>
        <Show when=move || state.with(|s| s.tool == Some(ProofTool::Paint))>
            <RibbonGroupView label="Brush">
                <label class="sam-brush-size" title="Brush diameter in screen pixels">
                    "Size"
                    <input type="range" min="2" max="256" step="1"
                        prop:value=move || state.with(|s| s.paint_diameter.to_string())
                        on:input=move |ev| { if let Ok(value)=event_target_value(&ev).parse::<f64>() {
                            session.resources.measurements().apply(crate::app::services::measurement_store::MeasurementCommand::Proofread(crate::app::services::measurement_store::ProofreadTransition::BrushDiameterSet(value)));
                        } }/>
                    <input class="sam-brush-number" type="number" min="2" max="512" step="1"
                        prop:value=move || format!("{:.0}", state.with(|s| s.paint_diameter))
                        on:change=move |ev| { if let Ok(value)=event_target_value(&ev).parse::<f64>() {
                            session.resources.measurements().apply(crate::app::services::measurement_store::MeasurementCommand::Proofread(crate::app::services::measurement_store::ProofreadTransition::BrushDiameterSet(value)));
                        } }/>
                </label>
                <label title="Keep painting the selected label when a stroke starts elsewhere">
                    <input type="checkbox" prop:checked=move || state.with(|s| s.paint_lock_target)
                        on:change=move |ev| session.resources.measurements().apply(crate::app::services::measurement_store::MeasurementCommand::Proofread(crate::app::services::measurement_store::ProofreadTransition::PaintLockSet(event_target_checked(&ev))))/>
                    "Lock target"
                </label>
                <select aria-label="Paint overlap policy" title="What happens when the brush crosses another label"
                    on:change=move |ev| session.resources.measurements().apply(crate::app::services::measurement_store::MeasurementCommand::Proofread(crate::app::services::measurement_store::ProofreadTransition::PaintConflictSet(if event_target_value(&ev) == "preserve" {
                        LabelPaintConflictPolicy::PreserveExisting
                    } else { LabelPaintConflictPolicy::Overwrite })))>
                    <option value="overwrite" prop:selected=move || state.with(|s| s.paint_conflict == LabelPaintConflictPolicy::Overwrite)>"Overwrite"</option>
                    <option value="preserve" prop:selected=move || state.with(|s| s.paint_conflict == LabelPaintConflictPolicy::PreserveExisting)>"Protect objects"</option>
                </select>
            </RibbonGroupView>
        </Show>
        <Show when=move || state.with(|s| s.tool == Some(ProofTool::SurfacePaint))>
            <crate::app::features::labels::surface_paint_view::SurfaceBrushControls session=session/>
        </Show>
        <Show when=move || state.with(|s| s.tool == Some(ProofTool::Split))>
            <RibbonGroupView label="Split">
                <button class="tool-button proof-seed-a" title="Clicks add part A seeds (A)"
                    class:active=move || state.with(|s| s.side == SeedSide::A)
                    on:click=move |_| session.resources.measurements().apply(crate::app::services::measurement_store::MeasurementCommand::Proofread(crate::app::services::measurement_store::ProofreadTransition::SideSelected(SeedSide::A)))>
                    {move || format!("A ({})", state.with(|s| s.seeds_a.len()))}</button>
                <button class="tool-button proof-seed-b" title="Clicks add part B seeds (B)"
                    class:active=move || state.with(|s| s.side == SeedSide::B)
                    on:click=move |_| session.resources.measurements().apply(crate::app::services::measurement_store::MeasurementCommand::Proofread(crate::app::services::measurement_store::ProofreadTransition::SideSelected(SeedSide::B)))>
                    {move || format!("B ({})", state.with(|s| s.seeds_b.len()))}</button>
                <button class="tool-button" title="Split the segment between the A and B seeds (Enter)"
                    disabled=move || state.with(|s| s.busy || s.seeds_a.is_empty() || s.seeds_b.is_empty())
                    on:click=move |_| session.apply_split()>"Apply"</button>
                <button class="tool-button" title="Clear the seeds (Esc)"
                    on:click=move |_| session.cancel_split()>"Cancel"</button>
            </RibbonGroupView>
        </Show>
        <RibbonGroupView label="History">
            <button class="tool-button" title="Undo the latest map edit (Ctrl+Z while a label editing tool is active)"
                aria-label="Undo map edit"
                disabled=move || session.readonly() || !current().and_then(|l| l.segment_map).is_some_and(|m| m.can_undo)
                on:click=move |_| session.proof_history(false)>"↶ Undo"</button>
            <button class="tool-button" title="Redo the latest undone map edit (Ctrl+Shift+Z / Ctrl+Y)"
                aria-label="Redo map edit"
                disabled=move || session.readonly() || !current().and_then(|l| l.segment_map).is_some_and(|m| m.can_redo)
                on:click=move |_| session.proof_history(true)>"↷ Redo"</button>
        </RibbonGroupView>
        <RibbonGroupView label="Selected label">
            <div class="proof-selection" aria-live="polite">
                {move || {
                    match active_selection() {
                        Some((layer, id)) => format!("{} · ID {id}", layer.summary.name),
                        None => "no selection".into(),
                    }
                }}
            </div>
        </RibbonGroupView>
        <RibbonGroupView label="Status">
            <div class="proof-status" aria-live="polite">
                <span>{move || {
                    let selection = active_selection();
                    let status_layer = selection
                        .as_ref()
                        .map(|(layer, _)| layer.clone())
                        .or_else(current);
                    let revision = status_layer
                        .as_ref()
                        .and_then(|layer| layer.segment_map.as_ref())
                        .map(|map| map.revision);
                    let selected = selection.as_ref().map(|(_, id)| *id);
                    let fragments = selected.and_then(|id| state.with(|state| {
                        state.fragment_count.as_ref().and_then(|(layer,counted_id,count)|
                            (status_layer.as_ref().is_some_and(|current| current.id()==layer) && *counted_id==id).then_some(*count))
                    }));
                    if revision.is_none() {
                        return selected.map_or_else(
                            || "no selection".into(),
                            |id| format!("ID {id} · direct label"),
                        );
                    }
                    let revision = revision.map_or("–".into(), |r| r.to_string());
                    match (selected, fragments) {
                        (None, _) => format!("rev {revision} · no selection"),
                        (Some(_), None) => format!("rev {revision} · loading fragment count…"),
                        (Some(_), Some(1)) => format!("rev {revision} · 1 fragment"),
                        (Some(_), Some(count)) => format!("rev {revision} · {count} fragments"),
                    }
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
