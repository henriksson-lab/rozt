//! Source-space tracing annotation workspace; previews never enter annotation layers.
use crate::api::AnnotationLayerKind;
use crate::app::feature_store::FeatureDomainCommand;
use crate::app::http_client::post_route;
use crate::app::{
    annotation_svg_path, instance_annotations, spawn_local, Annotation, Plane, Session,
};
use leptos::prelude::*;
use newvolim_protocol::{AnnotationSemantic, TraceGraphData};
#[derive(Clone, Default)]
pub(in crate::app) struct TraceWorkspace {
    pub dataset: String,
    pub revision: String,
    pub instance: String,
    pub sources: Vec<[f64; 3]>,
    pub targets: Vec<Vec<[f64; 3]>>,
    pub required: Vec<[f64; 3]>,
    pub preview: Option<TraceGraphData>,
    pub busy: bool,
    pub generation: u64,
    pub edit: Option<(u64, u64, String, TraceGraphData)>,
}
impl Session {
    fn trace_invalidate(self) {
        self.feature_store()
            .dispatch_domain(FeatureDomainCommand::InvalidateVessel);
    }

    fn trace_crosshair(self) -> [f64; 3] {
        let p = self.workspace_store().crosshair.get_untracked();
        self.annotation_pointer_xyz(Plane::Xy, [p[0] as f64 + 0.5, p[1] as f64 + 0.5])
    }
    fn trace_bind(self) -> bool {
        if self.workspace_store().timepoint_count.get_untracked() > 1 {
            self.fail("Vessel tracing currently supports static single-timepoint sources only");
            return false;
        }
        let Some(image) = self.annotation_image() else {
            return false;
        };
        let instance = self.annotation_store().instance.get_untracked();
        let old = self.feature_store().vessel_trace().get_untracked();
        if old.dataset != image.dataset_id
            || old.revision != image.source_revision
            || old.instance != instance
        {
            self.feature_store()
                .dispatch_domain(FeatureDomainCommand::BindVesselWorkspace(TraceWorkspace {
                    dataset: image.dataset_id,
                    revision: image.source_revision,
                    instance,
                    generation: old.generation + 1,
                    ..Default::default()
                }));
        }
        true
    }
    fn trace_run(
        self,
        margin: u32,
        threshold: f64,
        dark: bool,
        low: f64,
        high: f64,
        channel: u32,
        floor: f64,
        wall: bool,
        wall_search: u32,
        tolerance: f64,
        branch_search: f64,
    ) {
        if !self.trace_bind() {
            return;
        }
        let state = self.feature_store().vessel_trace().get_untracked();
        if state.busy {
            return;
        }
        let generation = state.generation + 1;
        self.feature_store()
            .dispatch_domain(FeatureDomainCommand::BeginVesselPreview(generation));
        let target = crate::api::route_target::<
            newvolim_api_contracts::endpoints::LegacyVesselTracingPreview,
        >(
            &self.origin.get_untracked(),
            &newvolim_api_contracts::endpoints::DatasetPath {
                dataset: state.dataset.clone(),
            },
            &newvolim_protocol::NoParameters {},
        );
        let existing = state
            .edit
            .as_ref()
            .filter(|(_, _, edge, _)| edge.is_empty())
            .map(|(_, _, _, g)| g);
        let body = newvolim_api_contracts::endpoints::VesselTracingPreviewRequest {
            required_points: state.required.clone(),
            required_point_tolerance_voxels: tolerance,
            branch_search_voxels: branch_search,
            existing_graph: existing.cloned(),
            source_revision: state.revision.clone(),
            source_group: state.sources.clone(),
            target_groups: state.targets.clone(),
            margin_voxels: [margin, margin, margin],
            channel,
            timepoint: self.workspace_store().timepoint.get_untracked(),
            dark_lumen: dark,
            allowed_intensity_floor: floor,
            require_wall_support: wall,
            wall_search_voxels: wall_search,
            intensity_range: [low, high],
            background_threshold: threshold,
        };
        spawn_local(async move {
            let response = match target {
                Ok(target) => post_route(&target, &body).await,
                Err(error) => Err(error.into()),
            };
            let current = self.feature_store().vessel_trace().get_untracked();
            if current.generation != generation
                || current.dataset != state.dataset
                || current.revision != state.revision
            {
                return;
            }
            match response {
                Ok(graph) => {
                    self.feature_store().dispatch_domain(
                        FeatureDomainCommand::CompleteVesselPreview {
                            generation,
                            preview: Some(graph),
                        },
                    );
                    self.status.set(
                        "Trace preview ready. Inspect all planes, then explicitly Apply.".into(),
                    );
                }
                Err(e) => {
                    self.feature_store().dispatch_domain(
                        FeatureDomainCommand::CompleteVesselPreview {
                            generation,
                            preview: None,
                        },
                    );
                    self.fail(e.to_string())
                }
            }
        });
    }
    fn trace_apply(self, replace: bool) {
        let state = self.feature_store().vessel_trace().get_untracked();
        let Some(preview) = state.preview.clone() else {
            return;
        };
        if self.annotation_store().instance.get_untracked() != state.instance
            || self.annotation_dataset_id().as_deref() != Some(&state.dataset)
            || self
                .annotation_image()
                .is_none_or(|i| i.source_revision != state.revision)
        {
            self.fail("Trace source changed; regenerate preview");
            return;
        }
        let Some(layer) = self
            .annotation_store()
            .layers
            .get_untracked()
            .into_iter()
            .find(|l| {
                Some(l.id) == self.annotation_store().layer.get_untracked()
                    && l.kind == AnnotationLayerKind::Annotation
            })
        else {
            self.fail("Choose an ordinary annotation layer in Annotate before Apply");
            return;
        };
        if replace {
            let Some((original_layer, id, edge, original)) = state.edit else {
                return;
            };
            if layer.id != original_layer
                || self.annotation_store().selected.get_untracked() != Some(id)
            {
                self.fail("Selected graph/layer changed; reload edge endpoints");
                return;
            }
            let Some(mut item) = layer
                .annotations
                .into_iter()
                .find(|a| a.id == id && !a.locked)
            else {
                self.fail("Original graph absent or locked");
                return;
            };
            let Some(AnnotationSemantic::Graph(current)) = &item.semantic else {
                return;
            };
            if current != &original {
                self.fail("Graph changed after tracing; reload its endpoints");
                return;
            }
            if !edge.is_empty() && preview.edges.len() != 1 {
                self.fail("Edge replacement requires one target group");
                return;
            }
            let updated = if edge.is_empty() {
                preview
            } else {
                match newvolim_scene::vessel_trace_edit::replace_edge_path(
                    &current,
                    &edge,
                    preview.edges[0].points.clone(),
                ) {
                    Ok(g) => g,
                    Err(e) => {
                        self.fail(e.to_string());
                        return;
                    }
                }
            };
            item.semantic = Some(AnnotationSemantic::Graph(updated));
            self.update_annotation(item);
        } else {
            let item = Annotation {
                semantic: Some(AnnotationSemantic::Graph(preview)),
                name: Some("Vessel trace".into()),
                label: "Vessel".into(),
                dense_region: false,
                color: Some([255, 190, 40]),
                ..Default::default()
            };
            self.add_annotation(item);
        }
        self.feature_store()
            .dispatch_domain(FeatureDomainCommand::ClearVesselPreview);
    }
    fn trace_load_edge(self, edge_id: String) {
        if !self.trace_bind() {
            return;
        }
        let Some(item) = self
            .annotation_store()
            .layers
            .get_untracked()
            .into_iter()
            .find(|l| Some(l.id) == self.annotation_store().layer.get_untracked())
            .and_then(|l| {
                l.annotations.into_iter().find(|a| {
                    Some(a.id) == self.annotation_store().selected.get_untracked() && !a.locked
                })
            })
        else {
            self.fail("Select an unlocked ordinary graph annotation first");
            return;
        };
        let Some(AnnotationSemantic::Graph(g)) = item.semantic else {
            self.fail("Selected annotation is not a graph");
            return;
        };
        let state = self.feature_store().vessel_trace().get_untracked();
        if g.coordinate_system.dataset_id != state.dataset
            || g.coordinate_system.source_revision != state.revision
            || g.coordinate_system.space
                != newvolim_protocol::LandmarkCoordinateSpace::LevelZeroVoxelCenter
            || g.coordinate_system.axes
                != vec![
                    newvolim_protocol::Axis3::X,
                    newvolim_protocol::Axis3::Y,
                    newvolim_protocol::Axis3::Z,
                ]
        {
            self.fail("Graph coordinate frame or source revision does not match selected source");
            return;
        }
        if edge_id.is_empty() {
            self.feature_store()
                .dispatch_domain(FeatureDomainCommand::LoadVesselEdit {
                    sources: Vec::new(),
                    targets: Vec::new(),
                    edit: (
                        self.annotation_store().layer.get_untracked().unwrap(),
                        item.id,
                        String::new(),
                        g,
                    ),
                });
            return;
        }
        let Some(edge) = g.edges.iter().find(|e| e.id == edge_id) else {
            self.fail("Edge ID not present in selected graph");
            return;
        };
        let Some(a) = g
            .nodes
            .iter()
            .find(|n| n.id == edge.source)
            .map(|n| n.position)
        else {
            return;
        };
        let Some(b) = g
            .nodes
            .iter()
            .find(|n| n.id == edge.target)
            .map(|n| n.position)
        else {
            return;
        };
        self.feature_store()
            .dispatch_domain(FeatureDomainCommand::LoadVesselEdit {
                sources: vec![a],
                targets: vec![vec![b]],
                edit: (
                    self.annotation_store().layer.get_untracked().unwrap(),
                    item.id,
                    edge_id,
                    g,
                ),
            });
    }
}
#[component]
pub(in crate::app) fn VesselTraceTab() -> impl IntoView {
    let s = expect_context::<Session>();
    let margin = RwSignal::new(16u32);
    let threshold = RwSignal::new(900.);
    let low = RwSignal::new(100.);
    let high = RwSignal::new(4000.);
    let dark = RwSignal::new(true);
    let channel = RwSignal::new(0u32);
    let edge = RwSignal::new(String::new());
    let floor = RwSignal::new(30.);
    let wall = RwSignal::new(true);
    let wall_search = RwSignal::new(32u32);
    let tolerance = RwSignal::new(1.);
    let branch_search = RwSignal::new(16.);
    let parameters = RwSignal::new(false);
    let editing = RwSignal::new(false);
    Effect::new(move |_| {
        let _ = s.annotation_store().instance.get();
        let _ = s.workspace_store().layers.get();
        let v = s.feature_store().vessel_trace().get_untracked();
        if !v.dataset.is_empty()
            && (s.annotation_store().instance.get_untracked() != v.instance
                || s.annotation_image()
                    .is_none_or(|i| i.dataset_id != v.dataset || i.source_revision != v.revision))
        {
            s.trace_invalidate();
        }
    });
    view! {<div class="vessel-trace-controls">
      <div class="vessel-trace-main">
        <crate::app::ribbon::RibbonGroup label="Source">
          <select aria-label="Tracing source image" title="Image used for endpoint capture and tracing"
            on:change=move|e|{if s.activate_annotation_editor(false){s.switch_annotation_image(event_target_value(&e));}}>
            {move||s.workspace_store().layers.get().into_iter().map(|l|{let id=l.instance_id.clone();view!{<option value=l.instance_id prop:selected=move||s.editor_target(false).instance==id>{l.dataset_id}</option>}}).collect_view()}
          </select>
        </crate::app::ribbon::RibbonGroup>
        <crate::app::ribbon::RibbonGroup label="Layer">
          <select aria-label="Tracing annotation layer" title="Ordinary annotation layer receiving the applied graph" on:change=move|e|s.select_annotation_layer(event_target_value(&e).parse::<u64>().ok())>
            <option value="">"Select layer…"</option>
            {move||s.annotation_store().layers.get().into_iter().filter(|l|l.kind==AnnotationLayerKind::Annotation).map(|l|{let id=l.id;view!{<option value=id.to_string() prop:selected=move||s.annotation_store().layer.get()==Some(id)>{l.name}</option>}}).collect_view()}
          </select>
          <button class="tool-button" title="Create an ordinary graph annotation layer" disabled=move||s.readonly() on:click=move |_|s.create_annotation_layer(format!("vessel_tracing_{}",js_sys::Date::now() as u64))>"New…"</button>
        </crate::app::ribbon::RibbonGroup>
        <crate::app::ribbon::RibbonGroup label="Endpoints">
          <button class="tool-button" title="Capture the crosshair as a source endpoint. Repeated captures add source alternatives." on:click=move |_|{if s.trace_bind(){s.feature_store().dispatch_domain(FeatureDomainCommand::AddVesselSource(s.trace_crosshair()));}}>"Source"</button>
          <button class="tool-button" title="Capture the crosshair as a target. Additional targets request branches; alternatives are under Show parameters." on:click=move |_|{if s.trace_bind(){s.feature_store().dispatch_domain(FeatureDomainCommand::AddVesselTarget(s.trace_crosshair()));}}>"Target"</button>
          <button class="tool-button" title="Require a branch to pass through the crosshair; the solver chooses which branch. Up to four points." on:click=move |_|{if s.trace_bind(){let p=s.trace_crosshair();if s.feature_store().vessel_trace().get_untracked().required.len()>=4{s.fail("At most four Through points per preview");return;}s.feature_store().dispatch_domain(FeatureDomainCommand::AddVesselRequired(p));}}>"Through"</button>
          <button class="tool-button" title="Clear captured endpoints and preview" on:click=move |_| { s.feature_store().dispatch_domain(FeatureDomainCommand::ClearVessel); }>"Clear"</button>
        </crate::app::ribbon::RibbonGroup>
        <crate::app::ribbon::RibbonGroup label="Trace">
          <button class="tool-button" title="Run the image-guided trace and show an unapplied preview" disabled=move||s.feature_store().vessel_trace().get().busy on:click=move |_|s.trace_run(margin.get(),threshold.get(),dark.get(),low.get(),high.get(),channel.get(),floor.get(),wall.get(),wall_search.get(),tolerance.get(),branch_search.get())>"Preview"</button>
          <button class="tool-button" title="Add the preview as a new graph annotation; existing graph edges are preserved" disabled=move||s.feature_store().vessel_trace().get().preview.is_none()||s.feature_store().vessel_trace().get().edit.as_ref().is_some_and(|e|e.2.is_empty())||s.readonly() on:click=move |_|s.trace_apply(false)>"Apply new"</button>
          <span class="ribbon-note vessel-trace-status" role="status" title="Endpoint groups contain alternatives; one reachable endpoint is chosen from each target group. Endpoints and radii remain anatomically unverified.">
            {move||{let v=s.feature_store().vessel_trace().get();if v.busy{"Tracing…".into()}else if v.preview.is_some(){"Preview ready".into()}else if v.edit.as_ref().is_some_and(|e|e.2.is_empty()){format!("Graph · {} through",v.required.len())}else{format!("{} source · {} target · {} through",v.sources.len(),v.targets.len(),v.required.len())}}}
          </span>
        </crate::app::ribbon::RibbonGroup>
        <crate::app::ribbon::RibbonGroup label="Options">
          <button class="tool-button" aria-expanded=move||parameters.get().to_string() on:click=move |_|parameters.update(|v| *v = !*v)>{move||if parameters.get(){"Hide parameters"}else{"Show parameters"}}</button>
          <button class="tool-button" aria-expanded=move||editing.get().to_string() title="Refit the selected graph or replace one selected edge" on:click=move |_|editing.update(|v| *v = !*v)>{move||if editing.get(){"Hide editing"}else{"Edit existing"}}</button>
        </crate::app::ribbon::RibbonGroup>
      </div>
      <Show when=move||parameters.get()>
        <div class="vessel-trace-panel vessel-trace-parameters">
          <label class="ribbon-check" title="Dark lumen follows low intensity; bright mode follows high intensity"><input type="checkbox" prop:checked=move||dark.get() on:change=move|e|{dark.set(event_target_checked(&e));s.trace_invalidate();}/>"Dark lumen"</label>
          <label class="ribbon-number" title="Hard allowed-intensity gate: dark mode ≤ gate, bright mode ≥ gate">"Gate"<input type="number" prop:value=move||threshold.get().to_string() on:input=move|e|{if let Ok(v)=event_target_value(&e).parse(){threshold.set(v);s.trace_invalidate();}}/></label>
          <label class="ribbon-number" title="Exclude raw intensities below this floor">"Floor"<input type="number" prop:value=move||floor.get().to_string() on:input=move|e|{if let Ok(v)=event_target_value(&e).parse(){floor.set(v);s.trace_invalidate();}}/></label>
          <label class="ribbon-number" title="Intensity normalization window lower bound">"Window low"<input type="number" prop:value=move||low.get().to_string() on:input=move|e|{if let Ok(v)=event_target_value(&e).parse(){low.set(v);s.trace_invalidate();}}/></label>
          <label class="ribbon-number" title="Intensity normalization window upper bound">"high"<input type="number" prop:value=move||high.get().to_string() on:input=move|e|{if let Ok(v)=event_target_value(&e).parse(){high.set(v);s.trace_invalidate();}}/></label>
          <label class="ribbon-number" title="Extra source voxels around the endpoint bounding box">"Margin"<input type="number" min="1" max="128" prop:value=move||margin.get().to_string() on:input=move|e|{if let Ok(v)=event_target_value(&e).parse(){margin.set(v);s.trace_invalidate();}}/></label>
          <label class="ribbon-number" title="Stored channel index; single-channel images use zero">"Channel"<input type="number" min="0" prop:value=move||channel.get().to_string() on:input=move|e|{if let Ok(v)=event_target_value(&e).parse(){channel.set(v);s.trace_invalidate();}}/></label>
          <label class="ribbon-check" title="Require local walls on both sides along at least two axes. Open or half-cut vessels may be rejected."><input type="checkbox" prop:checked=move||wall.get() on:change=move|e|{wall.set(event_target_checked(&e));s.trace_invalidate();}/>"Wall support"</label>
          <label class="ribbon-number" title="Wall search radius in minimum-pitch voxels">"Search"<input type="number" min="1" max="64" prop:value=move||wall_search.get().to_string() on:input=move|e|{if let Ok(v)=event_target_value(&e).parse(){wall_search.set(v);s.trace_invalidate();}}/></label>
          <Show when=move||!wall.get()><span class="ribbon-note">"Wall support off: inspect for shortcuts"</span></Show>
          <label class="ribbon-number" title="Allowed distance from each Through point, in minimum-pitch voxels; zero requires the exact coordinate">"Tolerance"<input type="number" min="0" max="32" step="0.25" prop:value=move||tolerance.get().to_string() on:input=move|e|{if let Ok(v)=event_target_value(&e).parse(){tolerance.set(v);s.trace_invalidate();}}/></label>
          <label class="ribbon-number" title="Existing branches within this physical radius of a Through point are candidates, in minimum-pitch voxels">"Branch search"<input type="number" min="0" max="128" prop:value=move||branch_search.get().to_string() on:input=move|e|{if let Ok(v)=event_target_value(&e).parse(){branch_search.set(v);s.trace_invalidate();}}/></label>
          <details class="vessel-trace-endpoint-details"><summary>"Endpoint details"</summary>
            <button class="tool-button" title="Capture another possible endpoint in the last target group" on:click=move |_|{if s.trace_bind(){s.feature_store().dispatch_domain(FeatureDomainCommand::AddVesselTargetAlternative(s.trace_crosshair()));}}>"Add target alternative"</button>
            <button class="tool-button" title="Remove the last required point without changing endpoints or graph selection" disabled=move||s.feature_store().vessel_trace().get().required.is_empty() on:click=move |_| { s.feature_store().dispatch_domain(FeatureDomainCommand::UndoVesselRequired); }>"Undo Through"</button>
            <pre>{move||{let v=s.feature_store().vessel_trace().get();format!("Sources {:?}\nTargets {:?}\nThrough {:?}",v.sources,v.targets,v.required)}}</pre>
          </details>
        </div>
      </Show>
      <Show when=move||editing.get()>
        <div class="vessel-trace-panel vessel-trace-editing">
          <button class="tool-button" title="Refit the selected graph through captured points; automatically choose branches and preserve all endpoints and junctions" on:click=move |_|s.trace_load_edge(String::new())>"Use graph"</button>
          <label class="ribbon-number">"Selected edge"<select aria-label="Selected graph edge" on:change=move|e|edge.set(event_target_value(&e))><option value="">"Choose edge…"</option>{move||s.annotation_store().layers.get().into_iter().find(|l|Some(l.id)==s.annotation_store().layer.get()).and_then(|l|l.annotations.into_iter().find(|a|Some(a.id)==s.annotation_store().selected.get())).and_then(|a|match a.semantic{Some(AnnotationSemantic::Graph(g))=>Some(g.edges),_=>None}).unwrap_or_default().into_iter().map(|e|{let id=e.id.clone();view!{<option value=e.id prop:selected=move||edge.get()==id>{format!("{} → {}",e.source,e.target)}</option>}}).collect_view()}</select></label>
          <button class="tool-button" title="Use the selected edge's exact shared endpoints for a new preview" on:click=move |_|s.trace_load_edge(edge.get())>"Load endpoints"</button>
          <button class="tool-button" title="Replace only this edge with the preview; preserve all other edges" disabled=move||{let v=s.feature_store().vessel_trace().get();v.preview.is_none()||v.edit.is_none()||s.readonly()} on:click=move |_|s.trace_apply(true)>{move||if s.feature_store().vessel_trace().get().edit.as_ref().is_some_and(|e|e.2.is_empty()){"Apply refit"}else{"Replace edge"}}</button>
        </div>
      </Show>
    </div>}
}
#[component]
pub(in crate::app) fn TracePreview(plane: Plane, scale: f64) -> impl IntoView {
    let s = expect_context::<Session>();
    move || {
        let v = s.feature_store().vessel_trace().get();
        if s.annotation_dataset_id().as_deref() != Some(&v.dataset) {
            return view! {<g/>}.into_any();
        }
        let render = |g: TraceGraphData| {
            let item = Annotation {
                semantic: Some(AnnotationSemantic::Graph(g)),
                ..Default::default()
            };
            s.annotation_display_copy(item)
                .and_then(|item| {
                    instance_annotations::landmark_plane_geometry(
                        &item,
                        plane,
                        s.workspace_store().crosshair.get()[plane.axes().2] as f64,
                        s.workspace_store().timepoint.get() as i32,
                        s.annotation_store().slab.get().max(0.5),
                    )
                })
                .map(|g| annotation_svg_path(&g, 4. / scale))
                .unwrap_or_default()
        };
        let marker:TraceGraphData=serde_json::from_value(serde_json::json!({
            "graphId":"through-preview","coordinateSystem":{"id":"source-preview","datasetId":v.dataset,"sourceRevision":v.revision,"axes":["x","y","z"],"units":[null,null,null],"space":"levelZeroVoxelCenter"},
            "nodes":v.required.iter().enumerate().map(|(i,p)|serde_json::json!({"id":format!("p{i}"),"position":p})).collect::<Vec<_>>(),
            "edges":[],"showNodes":true
        })).unwrap();
        let markers = if v.required.is_empty() {
            String::new()
        } else {
            render(marker)
        };
        let path = v
            .preview
            .map(|mut g| {
                if let Some(ids) = g
                    .attributes
                    .get("changedEdgeIds")
                    .and_then(|v| serde_json::from_str::<Vec<String>>(v).ok())
                {
                    g.edges.retain(|e| ids.contains(&e.id));
                    g.nodes
                        .retain(|n| g.edges.iter().any(|e| e.source == n.id || e.target == n.id));
                }
                if g.nodes.is_empty() {
                    String::new()
                } else {
                    render(g)
                }
            })
            .unwrap_or_default();
        view!{<g style:pointer-events="none"><title>"Unapplied vessel trace preview and required Through points"</title><path d=path fill="none" stroke="#ffbe28" stroke-linecap="round" stroke-linejoin="round" stroke-width=(3./scale).to_string() stroke-dasharray=format!("{} {}",6./scale,3./scale)/><path d=markers fill="none" stroke="#ff5ad6" stroke-linecap="round" stroke-width=(3./scale).to_string()/></g>}.into_any()
    }
}
