//! The viewer ribbon: tabs of labelled tool groups above the panes (View, Annotate, SAM,
//! Tracking), replacing the floating toolbar that covered the top of the panes.

use std::collections::HashSet;

use super::*;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RibbonTab {
    #[default]
    View,
    Annotate,
    Sam,
    Tracking,
}

impl RibbonTab {
    fn label(self) -> &'static str {
        match self {
            Self::View => "View",
            Self::Annotate => "Annotate",
            Self::Sam => "SAM",
            Self::Tracking => "Tracking",
        }
    }
}

/// One labelled group of a ribbon tab, label underneath as in Office.
#[component]
fn RibbonGroup(label: &'static str, children: Children) -> impl IntoView {
    view! {
        <div class="ribbon-group">
            <div class="ribbon-group-body">{children()}</div>
            <div class="ribbon-group-label">{label}</div>
        </div>
    }
}

#[component]
pub fn Ribbon() -> impl IntoView {
    let session = expect_context::<Session>();
    let tab = RwSignal::new(RibbonTab::View);
    let collapsed = RwSignal::new(false);
    let is_2d = move || session.voxel_shape.get().is_some_and(|shape| shape[2] == 1);
    let has_tracking = move || !session.tracking.get().is_empty();
    // A tab that disappears (no tracking result any more) falls back to View.
    Effect::new(move |_| {
        if tab.get() == RibbonTab::Tracking && !has_tracking() {
            tab.set(RibbonTab::View);
        }
    });
    let tab_button = move |which: RibbonTab| {
        view! {
            <button class="ribbon-tab" role="tab" aria-selected=move || (tab.get() == which).to_string()
                class:active=move || tab.get() == which && !collapsed.get()
                on:click=move |_| {
                    tab.set(which);
                    collapsed.set(false);
                }>{which.label()}</button>
        }
    };
    view! {
        <div class="ribbon" class:collapsed=move || collapsed.get()>
            <div class="ribbon-tabs" role="tablist">
                {tab_button(RibbonTab::View)}
                {tab_button(RibbonTab::Annotate)}
                {tab_button(RibbonTab::Sam)}
                <Show when=has_tracking>{tab_button(RibbonTab::Tracking)}</Show>
                <span class="ribbon-mode">
                    <Show when=move || session.sam_mode.get()>
                        <span class="ribbon-badge" title="SAM prompting is on">"SAM on"</span>
                    </Show>
                </span>
                <button class="ribbon-collapse" title=move || if collapsed.get() { "Show the ribbon" } else { "Hide the ribbon (a tab click shows it again)" }
                    on:click=move |_| collapsed.update(|c| *c = !*c)>{move || if collapsed.get() { "▾" } else { "▴" }}</button>
            </div>
            <Show when=move || !collapsed.get()>
                <div class="ribbon-body">
                    {move || match tab.get() {
                        RibbonTab::View => view! { <ViewTab is_2d=Signal::derive(is_2d)/> }.into_any(),
                        RibbonTab::Annotate => view! { <AnnotateTab/> }.into_any(),
                        RibbonTab::Sam => view! { <SamTab/> }.into_any(),
                        RibbonTab::Tracking => view! { <TrackingTab/> }.into_any(),
                    }}
                </div>
            </Show>
        </div>
    }
}

#[component]
fn ViewTab(is_2d: Signal<bool>) -> impl IntoView {
    let session = expect_context::<Session>();
    let mode_button = move |mode: ViewMode, label: &'static str| {
        view! {
            <button class="tool-button" class:active=move || session.view_mode.get() == mode on:click=move |_| session.set_view_mode(mode)>{label}</button>
        }
    };
    let renderer_button = move |renderer: Renderer, label: &'static str, title: &'static str| {
        view! {
            <button class="tool-button" title=title class:active=move || session.renderer.get() == renderer on:click=move |_| session.set_renderer(renderer)>{label}</button>
        }
    };
    view! {
        <RibbonGroup label="Layout">
            <select aria-label="Pane layout" title="Pane layout" on:change=move|ev|match event_target_value(&ev).as_str(){
                "volume"=>session.set_pane_preset(PanePreset::VolumeReview),
                "volume-gate"=>session.set_pane_preset(PanePreset::VolumeGate),
                "2d-gate"=>session.set_pane_preset(PanePreset::TwoDGate),
                "2d-profile"=>session.set_pane_preset(PanePreset::TwoDProfile),
                "2d-lineage"=>session.set_pane_preset(PanePreset::TwoDLineage),
                "2d-series"=>session.set_pane_preset(PanePreset::TwoDSeries),
                _=>session.set_pane_preset(PanePreset::TwoDReview),
            }>
                <Show when=move||!is_2d.get()><option value="volume" prop:selected=move||session.pane_preset.get()==PanePreset::VolumeReview>"Volume review"</option></Show>
                <Show when=move||!is_2d.get()&&session.gate_editor.get().is_some()><option value="volume-gate" prop:selected=move||session.pane_preset.get()==PanePreset::VolumeGate>"Volume + gate"</option></Show>
                <option value="2d" prop:selected=move||session.pane_preset.get()==PanePreset::TwoDReview>"2D review"</option>
                <Show when=move||session.gate_editor.get().is_some()><option value="2d-gate" prop:selected=move||session.pane_preset.get()==PanePreset::TwoDGate>"2D + gate"</option></Show>
                <Show when=move||session.line_profile.get().is_some()><option value="2d-profile" prop:selected=move||session.pane_preset.get()==PanePreset::TwoDProfile>"2D + profile"</option></Show>
                <Show when=move||!session.tracking.get().is_empty()><option value="2d-lineage" prop:selected=move||session.pane_preset.get()==PanePreset::TwoDLineage>"2D + lineage"</option><option value="2d-series" prop:selected=move||session.pane_preset.get()==PanePreset::TwoDSeries>"2D + time series"</option></Show>
            </select>
        </RibbonGroup>
        <RibbonGroup label="View">
            {mode_button(ViewMode::Xy, "XY")}
            <Show when=move || !is_2d.get()>
                {mode_button(ViewMode::Grid, "Grid")}
                {mode_button(ViewMode::Xz, "XZ")}
                {mode_button(ViewMode::Yz, "YZ")}
                {mode_button(ViewMode::Volume, "3D")}
            </Show>
        </RibbonGroup>
        <Show when=move || !is_2d.get()>
            <RibbonGroup label="3D renderer">
                {renderer_button(Renderer::Server, "Server", "Volume frames rendered by the server")}
                {renderer_button(Renderer::Browser, "WebGPU", "Volume rendered in this browser: it plans residency itself and fetches only the chunks it misses")}
            </RibbonGroup>
            <RibbonGroup label="Camera">
                <button class="tool-button" title="Reset the camera" on:click=move |_| { session.camera.set(Camera::default()); session.request_volume(); }>"Reset view"</button>
            </RibbonGroup>
        </Show>
    }
}

#[component]
fn AnnotateTab() -> impl IntoView {
    let session = expect_context::<Session>();
    // Choosing an annotation tool leaves SAM prompting.
    // Tools that create annotations need write access; navigation and profiles do not.
    let tool_button = move |tool: AnnotationTool| {
        let writes = !matches!(
            tool,
            AnnotationTool::Pan | AnnotationTool::Select | AnnotationTool::Profile
        );
        view! {
            <button class="tool-button" title=tool.label() aria-label=tool.label()
                disabled=move || writes && session.readonly()
                class:active=move || !session.sam_mode.get() && session.annotation_tool.get() == tool
                on:click=move |_| {
                    session.sam_mode.set(false);
                    session.annotation_tool.set(tool);
                    session.annotation_draft.set(Vec::new());
                }>{annotation_tool_icon(tool)}</button>
        }
    };
    view! {
        <RibbonGroup label="Navigate">
            {[AnnotationTool::Pan, AnnotationTool::Select].into_iter().map(tool_button).collect_view()}
        </RibbonGroup>
        <RibbonGroup label="Regions">
            {[AnnotationTool::Point, AnnotationTool::Rectangle, AnnotationTool::Ellipse, AnnotationTool::Polygon, AnnotationTool::FreehandRegion]
                .into_iter().map(tool_button).collect_view()}
        </RibbonGroup>
        <RibbonGroup label="Lines">
            {[AnnotationTool::Polyline, AnnotationTool::FreehandLine].into_iter().map(tool_button).collect_view()}
        </RibbonGroup>
        <RibbonGroup label="Measure">
            {tool_button(AnnotationTool::Profile)}
        </RibbonGroup>
        <RibbonGroup label="Edit">
            <button class="tool-button" title="Undo the last annotation edit" aria-label="Undo" disabled=move || session.readonly()
                on:click=move |_| session.undo_annotations()>"↶"</button>
        </RibbonGroup>
    }
}

#[component]
fn SamTab() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <RibbonGroup label="Mode">
            <button class="tool-button sam-mode-button" class:active=move || session.sam_mode.get()
                disabled=move || session.readonly()
                title=move || if session.readonly() { "SAM changes labels: not available to a read-only account" } else { "Segment with SAM prompts" } on:click=move |_| {
                    session.sam_mode.update(|active| *active = !*active);
                    session.annotation_draft.set(Vec::new());
                    session.annotation_tool.set(if session.sam_mode.get_untracked() { AnnotationTool::SamPositive } else { AnnotationTool::Pan });
                }>{move || if session.sam_mode.get() { "SAM on" } else { "SAM off" }}</button>
        </RibbonGroup>
        <Show when=move || session.sam_mode.get() fallback=move || view! {
            <div class="ribbon-hint">{move || if session.readonly() { "Read-only account: SAM is not available." } else { "Turn SAM on to place prompts on the XY slice." }}</div>
        }>
            <RibbonGroup label="Prompts">
                {[AnnotationTool::SamPositive, AnnotationTool::SamNegative, AnnotationTool::SamBox, AnnotationTool::SamPolygon,
                    AnnotationTool::SamBrushAdd, AnnotationTool::SamBrushSubtract, AnnotationTool::SamBrushErase]
                    .into_iter().map(|tool| view! {
                        <button class="tool-button" title=tool.label() aria-label=tool.label()
                            class:active=move || session.annotation_tool.get() == tool
                            on:click=move |_| { session.annotation_tool.set(tool); session.annotation_draft.set(Vec::new()); }>{annotation_tool_icon(tool)}</button>
                    }).collect_view()}
                <label class="sam-brush-size" title="Brush radius in level-zero pixels">"r"
                    <input type="number" min="1" max="256" prop:value=move || session.sam_brush_radius.get().to_string()
                        on:change=move |ev| { if let Ok(value)=event_target_value(&ev).parse::<f64>() { session.sam_brush_radius.set(value.clamp(1.0,256.0)); } }/>
                </label>
            </RibbonGroup>
            <RibbonGroup label="Prompt history">
                <button class="tool-button" title="Undo SAM prompt" on:click=move |_| session.undo_sam_prompt()>"↶"</button>
                <button class="tool-button" title="Redo SAM prompt" on:click=move |_| session.redo_sam_prompt()>"↷"</button>
                <button class="tool-button" title="Clear SAM prompts" on:click=move |_| session.clear_sam_prompts()>"Clear"</button>
            </RibbonGroup>
            <RibbonGroup label="Preview and accept">
                <button class="tool-button primary" disabled=move || session.sam_inference.get()
                    title="Run SAM for the current prompts" on:click=move |_| session.request_sam_preview()>"Preview"</button>
                <Show when=move || session.sam_inference.get()><span class="busy">"●"</span></Show>
                {move || session.sam_preview.get().map(|preview| view! {
                    <span class="sam-candidates">
                        {preview.candidates.into_iter().map(|candidate| {
                            let id = candidate.candidate;
                            let score = candidate.score;
                            view! {
                                <button class="tool-button" class:active=move || session.sam_candidate.get() == id
                                    title=format!("Candidate {} score {:.3}",id+1,score)
                                    on:click=move |_| session.sam_candidate.set(id)>{format!("{score:.2}")}</button>
                            }
                        }).collect_view()}
                    </span>
                })}
                <Show when=move || session.sam_preview.get().is_some() && session.sam_propagation.get().is_none()>
                    <select aria-label="SAM commit operation" title="How the selected candidate changes the label result"
                        on:change=move |ev| {
                            let mode = match event_target_value(&ev).as_str() {
                                "add" => SamAcceptMode::Add,
                                "replace" => SamAcceptMode::Replace,
                                "subtract" => SamAcceptMode::Subtract,
                                _ => SamAcceptMode::NewResult,
                            };
                            session.sam_accept_mode.set(mode);
                            if mode != SamAcceptMode::NewResult {
                                let current = session.sam_result_name.get_untracked();
                                let labels = session.label_layers.get_untracked();
                                if !labels.iter().any(|label| label.summary.name == current) {
                                    if let Some(label) = labels.first() {
                                        session.sam_result_name.set(label.summary.name.clone());
                                    }
                                }
                            }
                        }>
                        <option value="new" prop:selected=move || session.sam_accept_mode.get() == SamAcceptMode::NewResult>"Accept as new"</option>
                        <option value="replace" prop:selected=move || session.sam_accept_mode.get() == SamAcceptMode::Replace>"Replace selected"</option>
                        <option value="add" prop:selected=move || session.sam_accept_mode.get() == SamAcceptMode::Add>"Add to selected"</option>
                        <option value="subtract" prop:selected=move || session.sam_accept_mode.get() == SamAcceptMode::Subtract>"Subtract from selected"</option>
                    </select>
                    <Show when=move || session.sam_accept_mode.get() == SamAcceptMode::NewResult
                        fallback=move || view! {
                            <select class="sam-result-name" aria-label="Existing label result"
                                on:change=move |ev| session.sam_result_name.set(event_target_value(&ev))>
                                {move || session.label_layers.get().into_iter().map(|label| {
                                    let name = label.summary.name;
                                    view! { <option value=name.clone() prop:selected=move || session.sam_result_name.get() == name>{name.clone()}</option> }
                                }).collect_view()}
                            </select>
                            <label class="sam-label-id" title="Nonzero label ID to edit">"ID"
                                <input type="number" min="1" step="1" prop:value=move || session.sam_label_id.get().to_string()
                                    on:change=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<u64>() { session.sam_label_id.set(value.max(1)); } }/>
                            </label>
                        }>
                        <input class="sam-result-name" aria-label="SAM result name" title="New label result name"
                            prop:value=move || session.sam_result_name.get()
                            on:input=move |ev| session.sam_result_name.set(event_target_value(&ev))/>
                    </Show>
                    <button class="tool-button primary" disabled=move || session.sam_inference.get() || session.sam_result_name.get().trim().is_empty()
                        title="Commit the selected candidate with the displayed operation"
                        on:click=move |_| session.accept_sam_preview()>{move || match session.sam_accept_mode.get() {
                            SamAcceptMode::NewResult => "Accept as new",
                            SamAcceptMode::Add => "Add to selected",
                            SamAcceptMode::Replace => "Replace selected",
                            SamAcceptMode::Subtract => "Subtract from selected",
                        }}</button>
                </Show>
            </RibbonGroup>
            <RibbonGroup label="Propagate through z">
                <label class="sam-z-range" title="Inclusive z range for temporal SAM propagation">"z"
                    <input type="number" min="0" aria-label="SAM propagation first z"
                        prop:value=move || session.sam_z_start.get().to_string()
                        on:change=move |ev| { if let Ok(value)=event_target_value(&ev).parse::<u32>() { session.sam_z_start.set(value); } }/>
                    <span>"–"</span>
                    <input type="number" min="0" aria-label="SAM propagation last z"
                        prop:value=move || session.sam_z_end.get().to_string()
                        on:change=move |ev| { if let Ok(value)=event_target_value(&ev).parse::<u32>() { session.sam_z_end.set(value); } }/>
                </label>
                <select aria-label="SAM propagation direction" title="Direction from the prompted slice"
                    on:change=move |ev| session.sam_direction.set(match event_target_value(&ev).as_str() {
                        "forward" => SamPropagationDirection::Forward,
                        "reverse" => SamPropagationDirection::Reverse,
                        _ => SamPropagationDirection::Both,
                    })>
                    <option value="both" prop:selected=move || session.sam_direction.get() == SamPropagationDirection::Both>"Both"</option>
                    <option value="forward" prop:selected=move || session.sam_direction.get() == SamPropagationDirection::Forward>"Forward"</option>
                    <option value="reverse" prop:selected=move || session.sam_direction.get() == SamPropagationDirection::Reverse>"Reverse"</option>
                </select>
                <button class="tool-button primary" disabled=move || { session.sam_inference.get() || session.sam_z_start.get() > session.sam_z_end.get() }
                    title="Propagate the prompted object through z" on:click=move |_| session.start_sam_propagation()>"Propagate z"</button>
                <Show when=move || session.sam_propagation.get().is_some_and(|status| status.state == SamPropagationState::Ready)>
                    <input class="sam-result-name" aria-label="Propagated SAM result name"
                        title="New 3D label result name" prop:value=move || session.sam_result_name.get()
                        on:input=move |ev| session.sam_result_name.set(event_target_value(&ev))/>
                    <label class="sam-label-id" title="Nonzero label ID for the propagated object">"ID"
                        <input type="number" min="1" step="1" prop:value=move || session.sam_label_id.get().to_string()
                            on:change=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<u64>() { session.sam_label_id.set(value.max(1)); } }/>
                    </label>
                    <button class="tool-button" disabled=move || session.sam_inference.get()
                        title="Correct the propagated object from prompts on this slice"
                        on:click=move |_| session.correct_sam_propagation()>"Correct z"</button>
                    <button class="tool-button primary"
                        disabled=move || session.sam_inference.get() || session.sam_result_name.get().trim().is_empty()
                        title="Publish all propagated slices as one 3D label object and measurement row"
                        on:click=move |_| session.commit_sam_propagation()>"Accept 3D"</button>
                </Show>
                <Show when=move || session.sam_propagation.get().is_some_and(|status| !status.state.terminal())>
                    <button class="tool-button" title="Cancel z propagation"
                        on:click=move |_| session.cancel_sam_propagation()>"Cancel"</button>
                </Show>
                {move || session.sam_propagation.get().map(|status| view! {
                    <span class="sam-propagation-progress" title=format!("{:?}", status.state)>
                        {format!("{}/{} z", status.completed, status.total)}
                    </span>
                })}
            </RibbonGroup>
        </Show>
    }
}

#[component]
fn TrackingTab() -> impl IntoView {
    let session = expect_context::<Session>();
    let is_2d = move || session.voxel_shape.get().is_some_and(|shape| shape[2] == 1);
    let has_drift = move || session.tracking.get().iter().any(|s| s.has_drift);
    let has_track = move || session.selected_track.get().is_some();
    view! {
        <RibbonGroup label="Trails">
            <label class="ribbon-check" title="Trails over the XY slice">
                <input type="checkbox" prop:checked=move || session.trail_settings.get().enabled
                    on:change=move |ev| { let v = event_target_checked(&ev); session.trail_settings.update(|s| s.enabled = v); session.reload_trails(); }/>"2D"</label>
            <Show when=move || !is_2d()>
                <label class="ribbon-check" title="Trails in the 3D view, with the detection markers (the detections layer must be visible)">
                    <input type="checkbox" prop:checked=move || session.trail_settings.get().in_3d
                        on:change=move |ev| { let v = event_target_checked(&ev); session.trail_settings.update(|s| s.in_3d = v); session.reload_trails(); session.request_volume(); }/>"3D"</label>
            </Show>
            <label class="ribbon-number" title="Timepoints of trail behind the current one">"back"
                <input type="number" min="0" max="500" prop:value=move || session.trail_settings.get().back.to_string()
                    on:change=move |ev| if let Ok(v) = event_target_value(&ev).parse() { session.trail_settings.update(|s| s.back = v); session.reload_trails(); }/></label>
            <label class="ribbon-number" title="Timepoints of trail ahead of the current one">"ahead"
                <input type="number" min="0" max="500" prop:value=move || session.trail_settings.get().forward.to_string()
                    on:change=move |ev| if let Ok(v) = event_target_value(&ev).parse() { session.trail_settings.update(|s| s.forward = v); session.reload_trails(); }/></label>
            <label class="ribbon-check" title=move || if has_drift() { "Move every trail point into the current frame's stage position using the tracker's drift estimate" } else { "No drift estimate in this result" }>
                <input type="checkbox" disabled=move || !has_drift() prop:checked=move || session.trail_settings.get().drift
                    on:change=move |ev| { let v = event_target_checked(&ev); session.trail_settings.update(|s| s.drift = v); session.reload_trails(); }/>"no drift"</label>
            <label class="ribbon-check" title="Draw only the selected track (and its scope) over the whole movie">
                <input type="checkbox" prop:checked=move || session.trail_settings.get().selected_only
                    on:change=move |ev| { let v = event_target_checked(&ev); session.trail_settings.update(|s| s.selected_only = v); session.reload_trails(); }/>"selected only"</label>
            <span class="ribbon-note">{move || {
                let n = session.trails.get().iter().map(|s| s.track).collect::<HashSet<_>>().len();
                if session.trail_settings.get().enabled { format!("{n} tracks") } else { String::new() }
            }}</span>
        </RibbonGroup>
        <RibbonGroup label="Track">
            <span class="ribbon-note">{move || session.selected_track.get().map(|s| format!("track {}", s.track_id)).unwrap_or_else(|| "click a cell".into())}</span>
            <button class="tool-button" disabled=move || !has_track() title="Previous frame of the track ([)" on:click=move |_| session.step_track(-1)>"◀"</button>
            <button class="tool-button" disabled=move || !has_track() title="Next frame of the track (])" on:click=move |_| session.step_track(1)>"▶"</button>
            <button class="tool-button" disabled=move || !has_track() title="Parent track ({)" on:click=move |_| session.jump_lineage(false)>"⤒"</button>
            <button class="tool-button" disabled=move || !has_track() title="Child track (})" on:click=move |_| session.jump_lineage(true)>"⤓"</button>
            <button class="tool-button" disabled=move || !has_track() title="Clear the selected track" on:click=move |_| session.clear_track()>"×"</button>
        </RibbonGroup>
        <RibbonGroup label="Panels">
            <button class="tool-button" class:active=move || session.pane_preset.get() == PanePreset::TwoDLineage
                title="XY slice with the lineage tree" on:click=move |_| session.set_pane_preset(PanePreset::TwoDLineage)>"Lineage"</button>
            <button class="tool-button" class:active=move || session.pane_preset.get() == PanePreset::TwoDSeries
                title="XY slice with measurements over time" on:click=move |_| session.set_pane_preset(PanePreset::TwoDSeries)>"Time series"</button>
            <button class="tool-button" class:active=move || session.pane_preset.get() == PanePreset::TwoDReview
                title="XY slice only" on:click=move |_| session.set_pane_preset(PanePreset::TwoDReview)>"XY only"</button>
        </RibbonGroup>
    }
}
