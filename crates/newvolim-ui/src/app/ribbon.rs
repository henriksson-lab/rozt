//! The viewer ribbon: tabs of labelled tool groups above the panes (View, Annotate, SAM,
//! Tracking), replacing the floating toolbar that covered the top of the panes.

use std::collections::HashSet;

use super::*;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RibbonTab {
    #[default]
    View,
    Annotate,
    Landmarks,
    Sam,
    Tracking,
    Proofread,
}

impl RibbonTab {
    fn label(self) -> &'static str {
        match self {
            Self::View => "View",
            Self::Annotate => "Annotate",
            Self::Landmarks => "Landmarks",
            Self::Sam => "SAM",
            Self::Tracking => "Tracking",
            Self::Proofread => "Labels",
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
    let has_labels = move || !session.label_layers.get().is_empty();
    // A tab that disappears (no tracking result any more) falls back to View.
    Effect::new(move |_| {
        if tab.get() == RibbonTab::Tracking && !has_tracking() {
            tab.set(RibbonTab::View);
        }
        if tab.get() == RibbonTab::Proofread && !has_labels() {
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
                    if which == RibbonTab::Proofread {
                        session.set_proof_tool(Some(super::proofread::ProofTool::Select));
                        if let Some(layer) = session.proof_layer() {
                            let name = layer.summary.name;
                            session.proofread.update(|state| {
                                state.layer = Some(name.clone());
                                state.selected = layer.selected.as_ref().map(|selected| selected.id);
                            });
                            session.label_layers.update(|layers| {
                                if let Some(layer) = layers.iter_mut().find(|layer| layer.summary.name == name) {
                                    layer.visible = true;
                                }
                            });
                            session.feature_generation.update(|generation| *generation = generation.wrapping_add(1));
                        }
                    }
                }>{which.label()}</button>
        }
    };
    view! {
        <div class="ribbon" class:collapsed=move || collapsed.get()>
            <div class="ribbon-tabs" role="tablist">
                <span class="ribbon-global-tools">
                    <button class="ribbon-pan" title="Pan the image (hold Space to pan temporarily)"
                        aria-label="Pan image"
                        class:active=move || session.annotation_tool.get() == AnnotationTool::Pan || session.temporary_pan.get()
                        on:click=move |_| {
                            session.annotation_tool.set(AnnotationTool::Pan);
                            session.annotation_draft.set(Vec::new());
                        }>{annotation_tool_icon(AnnotationTool::Pan)}</button>
                </span>
                {tab_button(RibbonTab::View)}
                {tab_button(RibbonTab::Annotate)}
                {tab_button(RibbonTab::Landmarks)}
                {tab_button(RibbonTab::Sam)}
                <Show when=has_tracking>{tab_button(RibbonTab::Tracking)}</Show>
                <Show when=has_labels>{tab_button(RibbonTab::Proofread)}</Show>
                <span class="ribbon-mode"></span>
                <button class="ribbon-collapse" title=move || if collapsed.get() { "Show the ribbon" } else { "Hide the ribbon (a tab click shows it again)" }
                    on:click=move |_| collapsed.update(|c| *c = !*c)>{move || if collapsed.get() { "▾" } else { "▴" }}</button>
            </div>
            <Show when=move || !collapsed.get()>
                <div class="ribbon-body">
                    {move || match tab.get() {
                        RibbonTab::View => view! { <ViewTab is_2d=Signal::derive(is_2d)/> }.into_any(),
                        RibbonTab::Annotate => view! { <AnnotateTab/> }.into_any(),
                        RibbonTab::Landmarks => view! { <LandmarksTab/> }.into_any(),
                        RibbonTab::Sam => view! { <SamTab/> }.into_any(),
                        RibbonTab::Tracking => view! { <TrackingTab/> }.into_any(),
                        RibbonTab::Proofread => view! { <super::proofread::ProofreadTab/> }.into_any(),
                    }}
                </div>
            </Show>
        </div>
    }
}

#[component]
fn LandmarksTab() -> impl IntoView {
    let session = expect_context::<Session>();
    let has_layer = move || {
        session.annotation_layers.get().into_iter().any(|layer| {
            Some(layer.id) == session.annotation_layer.get()
                && layer.kind == AnnotationLayerKind::Landmark
        })
    };
    view! {
        <RibbonGroup label="Layer">
            <select aria-label="Active landmark layer" on:change=move |ev| {
                session.select_annotation_layer(event_target_value(&ev).parse().ok());
                session.annotation_tool.set(AnnotationTool::LandmarkSelect);
            }>
                <option value="" prop:selected=move || !has_layer()>"Select layer…"</option>
                {move || session.annotation_layers.get().into_iter()
                    .filter(|layer| layer.kind == AnnotationLayerKind::Landmark)
                    .map(|layer| view! {
                        <option value=layer.id.to_string()
                            prop:selected=move || session.annotation_layer.get() == Some(layer.id)>{layer.name}</option>
                    }).collect_view()}
            </select>
            <button class="tool-button" disabled=move || session.readonly()
                title="Create a named landmark layer" on:click=move |_| {
                    if let Ok(Some(name)) = window().prompt_with_message_and_default(
                        "Name for the new landmark layer", "landmarks"
                    ) {
                        let name = name.trim();
                        if !name.is_empty() { session.create_landmark_layer(name.to_owned()); }
                    }
                }>"New…"</button>
        </RibbonGroup>
        <RibbonGroup label="Tools">
            {[AnnotationTool::LandmarkPlace, AnnotationTool::LandmarkSelect, AnnotationTool::LandmarkRelocate]
                .into_iter().map(|tool| view! {
                    <button class="tool-button" title=tool.label() aria-label=tool.label()
                        disabled=move || !has_layer()
                            || (tool != AnnotationTool::LandmarkSelect && session.readonly())
                            || (tool == AnnotationTool::LandmarkRelocate && session.selected_annotation.get().is_none())
                        class:active=move || session.annotation_tool.get() == tool
                        on:click=move |_| {
                            session.annotation_tool.set(tool);
                            session.annotation_draft.set(Vec::new());
                        }>{annotation_tool_icon(tool)}</button>
                }).collect_view()}
            <button class="tool-button" title="Delete selected landmark"
                disabled=move || session.readonly() || session.selected_annotation.get().is_none()
                on:click=move |_| if let Some(id) = session.selected_annotation.get_untracked() {
                    session.delete_annotation(id);
                }>"⌫"</button>
        </RibbonGroup>
        <RibbonGroup label="New landmark">
            <label class="ribbon-number">"Name"
                <input type="text" aria-label="Name for the next landmark"
                    prop:value=move || session.landmark_next_name.get()
                    on:input=move |ev| session.landmark_next_name.set(event_target_value(&ev))/>
            </label>
            <label class="ribbon-number">"Type"
                <input type="text" aria-label="Type for new landmarks"
                    prop:value=move || session.landmark_type.get()
                    on:input=move |ev| session.landmark_type.set(event_target_value(&ev))/>
            </label>
        </RibbonGroup>
        <RibbonGroup label="3D surface">
            <select aria-label="Landmark isosurface target" title="The exact channel isosurface used for a click in the 3D view"
                on:change=move |ev| {
                    let value = event_target_value(&ev);
                    session.landmark_surface_target.set(value.split_once(':').and_then(|(layer, channel)| {
                        Some((layer.parse().ok()?, channel.parse().ok()?))
                    }));
                }>
                <option value="">"Choose isosurface…"</option>
                {move || {
                    let layers = session.layers.get();
                    session.volume_channel_isosurfaces.get().into_iter().filter_map(|((layer_id, channel), value)| {
                        let layer = layers.iter().find(|layer| layer.layer_id == layer_id)?;
                        let channel_view = layer.channels.get(channel)?;
                        let label = channel_view.label.clone().filter(|name| !name.trim().is_empty())
                            .unwrap_or_else(|| format!("Channel {}", channel + 1));
                        let option_value = format!("{layer_id}:{channel}");
                        Some(view! { <option value=option_value
                            prop:selected=move || session.landmark_surface_target.get() == Some((layer_id, channel))>
                            {format!("{} · {} · {:.3}", layer.name, label, value)}
                        </option> })
                    }).collect_view()
                }}
            </select>
            <Show when=move || session.landmark_pick_inflight.get()>
                <span class="ribbon-note busy">"Picking…"</span>
            </Show>
        </RibbonGroup>
        <RibbonGroup label="Selection">
            <span class="ribbon-note">{move || session.selected_annotation.get()
                .map(|id| format!("Landmark {id}"))
                .unwrap_or_else(|| "No landmark selected".into())}</span>
        </RibbonGroup>
    }
}

#[component]
fn ViewTab(is_2d: Signal<bool>) -> impl IntoView {
    let session = expect_context::<Session>();
    let renderer_button = move |renderer: Renderer, label: &'static str, title: &'static str| {
        view! {
            <button class="tool-button" title=title class:active=move || session.renderer.get() == renderer on:click=move |_| session.set_renderer(renderer)>{label}</button>
        }
    };
    view! {
        <RibbonGroup label="Layout">
            <select aria-label="Pane layout" title="Pane layout" on:change=move|ev|match event_target_value(&ev).as_str(){
                "grid"=>session.set_pane_preset(PanePreset::VolumeReview),
                "volume-gate"=>session.set_pane_preset(PanePreset::VolumeGate),
                "volume-movie"=>session.set_pane_preset(PanePreset::VolumeMovie),
                "2d-gate"=>session.set_pane_preset(PanePreset::TwoDGate),
                "2d-profile"=>session.set_pane_preset(PanePreset::TwoDProfile),
                "2d-lineage"=>session.set_pane_preset(PanePreset::TwoDLineage),
                "2d-series"=>session.set_pane_preset(PanePreset::TwoDSeries),
                "2d-movie"=>session.set_pane_preset(PanePreset::TwoDMovie),
                "xz"=>session.set_view_mode(ViewMode::Xz),
                "yz"=>session.set_view_mode(ViewMode::Yz),
                "3d"=>session.set_view_mode(ViewMode::Volume),
                _=>session.set_pane_preset(PanePreset::TwoDReview),
            }>
                <Show when=move||!is_2d.get()><option value="grid" prop:selected=move||session.pane_preset.get()==PanePreset::VolumeReview&&session.view_mode.get()==ViewMode::Grid>"2×2 review"</option></Show>
                <Show when=move||!is_2d.get()><option value="volume-gate" prop:selected=move||session.pane_preset.get()==PanePreset::VolumeGate>"Volume + gate"</option></Show>
                <Show when=move||!is_2d.get()><option value="volume-movie" prop:selected=move||session.pane_preset.get()==PanePreset::VolumeMovie>"3D + movie"</option></Show>
                <option value="xy" prop:selected=move||session.pane_preset.get()==PanePreset::TwoDReview&&session.view_mode.get()==ViewMode::Xy>"XY"</option>
                <Show when=move||!is_2d.get()>
                    <option value="xz" prop:selected=move||session.view_mode.get()==ViewMode::Xz>"XZ"</option>
                    <option value="yz" prop:selected=move||session.view_mode.get()==ViewMode::Yz>"YZ"</option>
                    <option value="3d" prop:selected=move||session.view_mode.get()==ViewMode::Volume>"3D"</option>
                </Show>
                <option value="2d-gate" prop:selected=move||session.pane_preset.get()==PanePreset::TwoDGate>"XY + gate"</option>
                <option value="2d-movie" prop:selected=move||session.pane_preset.get()==PanePreset::TwoDMovie>"XY + movie"</option>
                <Show when=move||session.line_profile.get().is_some()><option value="2d-profile" prop:selected=move||session.pane_preset.get()==PanePreset::TwoDProfile>"XY + profile"</option></Show>
                <Show when=move||!session.tracking.get().is_empty()><option value="2d-lineage" prop:selected=move||session.pane_preset.get()==PanePreset::TwoDLineage>"XY + lineage"</option><option value="2d-series" prop:selected=move||session.pane_preset.get()==PanePreset::TwoDSeries>"XY + time series"</option></Show>
            </select>
        </RibbonGroup>
        <RibbonGroup label="Measure">
            <button class="tool-button" title="Draw a line intensity profile" aria-label="Line profile"
                class:active=move || session.annotation_tool.get() == AnnotationTool::Profile
                on:click=move |_| {
                    session.annotation_tool.set(AnnotationTool::Profile);
                    session.annotation_draft.set(Vec::new());
                }>{annotation_tool_icon(AnnotationTool::Profile)}</button>
        </RibbonGroup>
        <RibbonGroup label="Navigation">
            <label class="ribbon-check" title="Keep the shared crosshair fixed while wheel zooming linked orthogonal panes">
                <input type="checkbox" prop:checked=move || session.centered_2d_zoom.get()
                    on:change=move |ev| session.centered_2d_zoom.set(event_target_checked(&ev))/>
                "Centre zoom"
            </label>
        </RibbonGroup>
        <Show when=move || !is_2d.get()>
            <RibbonGroup label="3D renderer">
                {renderer_button(Renderer::Server, "Server", "Volume frames rendered by the server")}
                {renderer_button(Renderer::Browser, "WebGPU", "Volume rendered in this browser: it plans residency itself and fetches only the chunks it misses")}
            </RibbonGroup>
            <RibbonGroup label="Camera">
                <button class="tool-button" title="Reset only the 3D camera" on:click=move |_| { session.camera.set(Camera::default()); session.request_volume(); }>"Reset 3D camera"</button>
            </RibbonGroup>
        </Show>
    }
}

#[component]
fn AnnotateTab() -> impl IntoView {
    let session = expect_context::<Session>();
    // Tools that create annotations need write access; inspection does not.
    let tool_button = move |tool: AnnotationTool| {
        let writes = !matches!(
            tool,
            AnnotationTool::Pan | AnnotationTool::Select | AnnotationTool::Profile
        );
        view! {
            <button class="tool-button" title=tool.label() aria-label=tool.label()
                disabled=move || writes && session.readonly()
                class:active=move || session.annotation_tool.get() == tool
                on:click=move |_| {
                    session.annotation_tool.set(tool);
                    session.annotation_draft.set(Vec::new());
                }>{annotation_tool_icon(tool)}</button>
        }
    };
    view! {
        <RibbonGroup label="Regions">
            {[AnnotationTool::Point, AnnotationTool::Rectangle, AnnotationTool::Ellipse, AnnotationTool::Polygon, AnnotationTool::FreehandRegion]
                .into_iter().map(tool_button).collect_view()}
        </RibbonGroup>
        <RibbonGroup label="Lines">
            {[AnnotationTool::Polyline, AnnotationTool::FreehandLine].into_iter().map(tool_button).collect_view()}
        </RibbonGroup>
        <RibbonGroup label="Edit">
            {tool_button(AnnotationTool::Select)}
            <button class="tool-button" title="Undo the last annotation edit" aria-label="Undo" disabled=move || session.readonly()
                on:click=move |_| session.undo_annotations()>"↶"</button>
        </RibbonGroup>
    }
}

#[component]
fn SamTab() -> impl IntoView {
    let session = expect_context::<Session>();
    let can_preview = move || {
        sam_prompts_can_preview(&session.sam_prompts.get())
            || session
                .sam_mask_session
                .get()
                .is_some_and(|mask| mask.tile_count > 0)
    };
    view! {
        <RibbonGroup label="Work area">
            <button class="tool-button" class:active=move || session.annotation_tool.get() == AnnotationTool::SamArea
                disabled=move || session.readonly()
                title="Draw a new bounded SAM work area in XY" aria-label="New SAM work area"
                on:click=move |_| { session.annotation_tool.set(AnnotationTool::SamArea); session.annotation_draft.set(Vec::new()); }>{annotation_tool_icon(AnnotationTool::SamArea)}</button>
        </RibbonGroup>
            <RibbonGroup label="Annotation type">
                <select class="sam-type-select" aria-label="Current SAM annotation type" title="Type assigned when the displayed label is saved"
                    on:change=move |ev| {
                        if let Ok(class_id) = event_target_value(&ev).parse::<u32>() {
                            session.set_sam_annotation_type(class_id);
                        }
                    }>
                    {move || session.sam_label_schema.get().classes.into_iter()
                        .filter(|class| !class.disabled)
                        .map(|class| {
                            let class_id = class.class_id;
                            view! { <option value=class_id prop:selected=move || session.sam_active_class_id.get() == class_id>{class.name}</option> }
                        }).collect_view()}
                </select>
            </RibbonGroup>
            <RibbonGroup label="Prompts">
                <Show when=move || session.sam_work_area.get().is_none()
                    && !session.sam_work_areas.get().is_empty()>
                    <span class="ribbon-note">"Select a SAM work area in the sidebar"</span>
                </Show>
                {[AnnotationTool::SamPositive, AnnotationTool::SamNegative, AnnotationTool::SamBox, AnnotationTool::SamPolygon,
                    AnnotationTool::SamBrushAdd, AnnotationTool::SamBrushSubtract, AnnotationTool::SamBrushErase]
                    .into_iter().map(|tool| view! {
                        <button class="tool-button" title=tool.label() aria-label=tool.label()
                            disabled=move || session.sam_work_area.get().is_none() || !session.sam_tool_supported(tool)
                            class:active=move || session.annotation_tool.get() == tool
                            on:click=move |_| { session.annotation_tool.set(tool); session.annotation_draft.set(Vec::new()); }>{annotation_tool_icon(tool)}</button>
                    }).collect_view()}
                <label class="sam-brush-size" title="Brush diameter in screen pixels; [ and ] or Shift+wheel resize it">"Size"
                    <input type="range" min="2" max="256" step="1" aria-label="SAM brush diameter"
                        prop:value=move || session.sam_brush_diameter.get().to_string()
                        on:input=move |ev| { if let Ok(value)=event_target_value(&ev).parse::<f64>() { session.sam_brush_diameter.set(value.clamp(2.0,512.0)); } }/>
                    <input class="sam-brush-number" type="number" min="2" max="512" step="1" aria-label="SAM brush diameter in screen pixels"
                        prop:value=move || format!("{:.0}", session.sam_brush_diameter.get())
                        on:change=move |ev| { if let Ok(value)=event_target_value(&ev).parse::<f64>() { session.sam_brush_diameter.set(value.clamp(2.0,512.0)); } }/>
                    <span>"px"</span>
                </label>
            </RibbonGroup>
            <RibbonGroup label="Prompt history">
                <button class="tool-button" title="Undo SAM prompt" on:click=move |_| session.undo_sam_prompt()>"↶"</button>
                <button class="tool-button" title="Redo SAM prompt" on:click=move |_| session.redo_sam_prompt()>"↷"</button>
                <button class="tool-button" title="Clear SAM prompts" on:click=move |_| session.clear_sam_prompts()>"Clear"</button>
            </RibbonGroup>
            <RibbonGroup label="Edit label">
                {[AnnotationTool::SamCorrectionPick, AnnotationTool::SamCorrectionAdd, AnnotationTool::SamCorrectionRemove]
                    .into_iter().map(|tool| view! {
                        <button class="tool-button" title=tool.label() aria-label=tool.label()
                            disabled=move || session.sam_preview.get().is_none()
                            class:active=move || session.annotation_tool.get() == tool
                            on:click=move |_| { session.annotation_tool.set(tool); session.annotation_draft.set(Vec::new()); }>{annotation_tool_icon(tool)}</button>
                    }).collect_view()}
                <button class="tool-button" disabled=move || session.sam_corrections.get().is_empty()
                    title="Undo the last direct label correction"
                    on:click=move |_| {
                        if let Some(stroke) = session.sam_corrections.write().pop() {
                            session.sam_correction_redo.write().push(stroke);
                        }
                    }>"↶"</button>
                <button class="tool-button" disabled=move || session.sam_correction_redo.get().is_empty()
                    title="Redo the last direct label correction"
                    on:click=move |_| {
                        if let Some(stroke) = session.sam_correction_redo.write().pop() {
                            session.sam_corrections.write().push(stroke);
                        }
                    }>"↷"</button>
                <button class="tool-button" disabled=move || session.sam_corrections.get().is_empty()
                    title="Remove every direct correction and reveal the model proposal"
                    on:click=move |_| { session.sam_corrections.set(Vec::new()); session.sam_correction_redo.set(Vec::new()); }>"Clear"</button>
            </RibbonGroup>
            <RibbonGroup label="Preview · Save label">
                <button class="tool-button primary" disabled=move || session.sam_inference.get()
                    || session.sam_work_area.get().is_none() || !can_preview()
                    title="Run SAM for the current prompts" on:click=move |_| session.request_sam_preview()>"Preview"</button>
                <Show when=move || session.sam_inference.get()><span class="busy">"●"</span></Show>
                <Show when=move || !can_preview()>
                    <span class="ribbon-note">"Place a positive point, box, or label first"</span>
                </Show>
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
                        <option value="new" prop:selected=move || session.sam_accept_mode.get() == SamAcceptMode::NewResult>"New label layer"</option>
                        <option value="replace" prop:selected=move || session.sam_accept_mode.get() == SamAcceptMode::Replace>"Replace label ID"</option>
                        <option value="add" prop:selected=move || session.sam_accept_mode.get() == SamAcceptMode::Add>"Add to label ID"</option>
                        <option value="subtract" prop:selected=move || session.sam_accept_mode.get() == SamAcceptMode::Subtract>"Erase from label ID"</option>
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
                        title="Write the displayed label to the chosen label layer"
                        on:click=move |_| session.accept_sam_preview()>{move || match session.sam_accept_mode.get() {
                            SamAcceptMode::NewResult => "Save new label",
                            SamAcceptMode::Add => "Add label",
                            SamAcceptMode::Replace => "Replace label",
                            SamAcceptMode::Subtract => "Erase label",
                        }}</button>
                </Show>
            </RibbonGroup>
            <RibbonGroup label="Propagate through z">
                <label class="sam-z-range" title="Inclusive z range for SAM propagation">"z"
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
                <button class="tool-button primary" disabled=move || { session.sam_inference.get() || session.sam_z_start.get() > session.sam_z_end.get()
                        || session.sam_work_area.get().is_some_and(|area| area.plane != OrthogonalPlane::Xy) }
                    title="Propagate an XY label through the z stack" on:click=move |_| session.start_sam_propagation()>"Propagate z"</button>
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
                        on:click=move |_| session.commit_sam_propagation()>"Save 3D label"</button>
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
    }
}

#[component]
fn TrackingTab() -> impl IntoView {
    let session = expect_context::<Session>();
    let is_2d = move || session.voxel_shape.get().is_some_and(|shape| shape[2] == 1);
    let has_drift = move || session.tracking.get().iter().any(|s| s.has_drift);
    let has_track = move || session.selected_track.get().is_some();
    // The span only applies when trails are not limited to the selected track, and back/ahead
    // only to recent trails.
    let shows_span = move || !session.trail_settings.get().selected_only;
    let shows_window = move || {
        let settings = session.trail_settings.get();
        !settings.selected_only && settings.span == TrailSpan::Recent
    };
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
            <Show when=shows_span>
                <label class="ribbon-number" title="How much of each track to draw: a window around the current timepoint (back/ahead), the whole track of every cell in view now, or every track that passes through the view at any time, in full">"span"
                    <select on:change=move |ev| {
                        let key = event_target_value(&ev);
                        if let Some(span) = TrailSpan::ALL.into_iter().find(|span| span.key() == key) {
                            session.trail_settings.update(|s| s.span = span);
                            session.reload_trails();
                        }
                    }>
                        {TrailSpan::ALL.into_iter().map(|span| view! {
                            <option value=span.key() prop:selected=move || session.trail_settings.get().span == span>{span.label()}</option>
                        }).collect_view()}
                    </select></label>
            </Show>
            <Show when=shows_window>
                <label class="ribbon-number" title="Timepoints of trail behind the current one">"back"
                    <input type="number" min="0" max="500" prop:value=move || session.trail_settings.get().back.to_string()
                        on:change=move |ev| if let Ok(v) = event_target_value(&ev).parse() { session.trail_settings.update(|s| s.back = v); session.reload_trails(); }/></label>
                <label class="ribbon-number" title="Timepoints of trail ahead of the current one">"ahead"
                    <input type="number" min="0" max="500" prop:value=move || session.trail_settings.get().forward.to_string()
                        on:change=move |ev| if let Ok(v) = event_target_value(&ev).parse() { session.trail_settings.update(|s| s.forward = v); session.reload_trails(); }/></label>
            </Show>
            <label class="ribbon-check" title=move || if has_drift() { "Move every trail point into the current frame's stage position using the tracker's drift estimate" } else { "No drift estimate in this result" }>
                <input type="checkbox" disabled=move || !has_drift() prop:checked=move || session.trail_settings.get().drift
                    on:change=move |ev| { let v = event_target_checked(&ev); session.trail_settings.update(|s| s.drift = v); session.reload_trails(); }/>"no drift"</label>
            <label class="ribbon-check" title="Draw only the selected track (and its scope) over the whole movie">
                <input type="checkbox" prop:checked=move || session.trail_settings.get().selected_only
                    on:change=move |ev| { let v = event_target_checked(&ev); session.trail_settings.update(|s| s.selected_only = v); session.reload_trails(); }/>"selected only"</label>
            <span class="ribbon-note">{move || {
                let n = session.trails.with(|trails| trails.get(OrthogonalPlane::Xy).segments.iter().map(|s| s.track).collect::<HashSet<_>>().len());
                if session.trail_settings.get().enabled { format!("{n} tracks") } else { String::new() }
            }}</span>
        </RibbonGroup>
        <RibbonGroup label="Track">
            <span class="ribbon-note">{move || session.selected_track.get().map(|s| format!("track {}", s.track_id)).unwrap_or_else(|| "click a cell".into())}</span>
            <button class="tool-button" class:active=move || session.annotation_tool.get() == AnnotationTool::Select
                title="Inspect a cell or annotation in the XY view" on:click=move |_| {
                    session.annotation_tool.set(AnnotationTool::Select);
                    session.annotation_draft.set(Vec::new());
                }>"Inspect"</button>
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
