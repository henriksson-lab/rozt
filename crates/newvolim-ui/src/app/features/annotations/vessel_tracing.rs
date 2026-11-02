//! Source-space tracing annotation workspace; previews never enter annotation layers.
use super::instance_annotations;
use crate::api::AnnotationLayerKind;
use crate::api::OrthogonalPlane as Plane;
use crate::app::application::session::Session;
use crate::app::core::annotation_geometry::annotation_svg_path;
use crate::app::services::feature_store::FeatureDomainCommand;
use crate::app::services::http_client::post_route;
use crate::vessel_workspace::TraceWorkspace;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{AnnotationSemantic, TraceGraphData};
use newvolim_scene::qupath::Annotation;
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
        let _ = s.resources.annotations().instance.get();
        let _ = s.resources.workspace().layers.get();
        let v = s.resources.features().vessel_trace().get_untracked();
        if !v.dataset.is_empty()
            && (s.resources.annotations().instance.get_untracked() != v.instance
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
            {move||s.resources.workspace().layers.get().into_iter().map(|l|{let id=l.instance_id.clone();view!{<option value=l.instance_id prop:selected=move||s.editor_target(false).instance==id>{l.dataset_id}</option>}}).collect_view()}
          </select>
        </crate::app::ribbon::RibbonGroup>
        <crate::app::ribbon::RibbonGroup label="Layer">
          <select aria-label="Tracing annotation layer" title="Ordinary annotation layer receiving the applied graph" on:change=move|e|s.annotations.select_layer(event_target_value(&e).parse::<u64>().ok())>
            <option value="">"Select layer…"</option>
            {move||s.resources.annotations().layers.get().into_iter().filter(|l|l.kind==AnnotationLayerKind::Annotation).map(|l|{let id=l.id;view!{<option value=id.to_string() prop:selected=move||s.resources.annotations().layer.get()==Some(id)>{l.name}</option>}}).collect_view()}
          </select>
          <button class="tool-button" title="Create an ordinary graph annotation layer" disabled=move||s.readonly() on:click=move |_|s.create_annotation_layer(format!("vessel_tracing_{}",js_sys::Date::now() as u64))>"New…"</button>
        </crate::app::ribbon::RibbonGroup>
        <crate::app::ribbon::RibbonGroup label="Endpoints">
          <button class="tool-button" title="Capture the crosshair as a source endpoint. Repeated captures add source alternatives." on:click=move |_|{if s.trace_bind(){s.resources.features().dispatch_domain(FeatureDomainCommand::AddVesselSource(s.trace_crosshair()));}}>"Source"</button>
          <button class="tool-button" title="Capture the crosshair as a target. Additional targets request branches; alternatives are under Show parameters." on:click=move |_|{if s.trace_bind(){s.resources.features().dispatch_domain(FeatureDomainCommand::AddVesselTarget(s.trace_crosshair()));}}>"Target"</button>
          <button class="tool-button" title="Require a branch to pass through the crosshair; the solver chooses which branch. Up to four points." on:click=move |_|{if s.trace_bind(){let p=s.trace_crosshair();if s.resources.features().vessel_trace().get_untracked().required.len()>=4{s.fail("At most four Through points per preview");return;}s.resources.features().dispatch_domain(FeatureDomainCommand::AddVesselRequired(p));}}>"Through"</button>
          <button class="tool-button" title="Clear captured endpoints and preview" on:click=move |_| { s.resources.features().dispatch_domain(FeatureDomainCommand::ClearVessel); }>"Clear"</button>
        </crate::app::ribbon::RibbonGroup>
        <crate::app::ribbon::RibbonGroup label="Trace">
          <button class="tool-button" title="Run the image-guided trace and show an unapplied preview" disabled=move||s.resources.features().vessel_trace().get().busy on:click=move |_|s.trace_run(margin.get(),threshold.get(),dark.get(),low.get(),high.get(),channel.get(),floor.get(),wall.get(),wall_search.get(),tolerance.get(),branch_search.get())>"Preview"</button>
          <button class="tool-button" title="Add the preview as a new graph annotation; existing graph edges are preserved" disabled=move||s.resources.features().vessel_trace().get().preview.is_none()||s.resources.features().vessel_trace().get().edit.as_ref().is_some_and(|e|e.2.is_empty())||s.readonly() on:click=move |_|s.trace_apply(false)>"Apply new"</button>
          <span class="ribbon-note vessel-trace-status" role="status" title="Endpoint groups contain alternatives; one reachable endpoint is chosen from each target group. Endpoints and radii remain anatomically unverified.">
            {move||{let v=s.resources.features().vessel_trace().get();if v.busy{"Tracing…".into()}else if v.preview.is_some(){"Preview ready".into()}else if v.edit.as_ref().is_some_and(|e|e.2.is_empty()){format!("Graph · {} through",v.required.len())}else{format!("{} source · {} target · {} through",v.sources.len(),v.targets.len(),v.required.len())}}}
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
            <button class="tool-button" title="Capture another possible endpoint in the last target group" on:click=move |_|{if s.trace_bind(){s.resources.features().dispatch_domain(FeatureDomainCommand::AddVesselTargetAlternative(s.trace_crosshair()));}}>"Add target alternative"</button>
            <button class="tool-button" title="Remove the last required point without changing endpoints or graph selection" disabled=move||s.resources.features().vessel_trace().get().required.is_empty() on:click=move |_| { s.resources.features().dispatch_domain(FeatureDomainCommand::UndoVesselRequired); }>"Undo Through"</button>
            <pre>{move||{let v=s.resources.features().vessel_trace().get();format!("Sources {:?}\nTargets {:?}\nThrough {:?}",v.sources,v.targets,v.required)}}</pre>
          </details>
        </div>
      </Show>
      <Show when=move||editing.get()>
        <div class="vessel-trace-panel vessel-trace-editing">
          <button class="tool-button" title="Refit the selected graph through captured points; automatically choose branches and preserve all endpoints and junctions" on:click=move |_|s.trace_load_edge(String::new())>"Use graph"</button>
          <label class="ribbon-number">"Selected edge"<select aria-label="Selected graph edge" on:change=move|e|edge.set(event_target_value(&e))><option value="">"Choose edge…"</option>{move||s.resources.annotations().layers.get().into_iter().find(|l|Some(l.id)==s.resources.annotations().layer.get()).and_then(|l|l.annotations.into_iter().find(|a|Some(a.id)==s.resources.annotations().selected.get())).and_then(|a|match a.semantic{Some(AnnotationSemantic::Graph(g))=>Some(g.edges),_=>None}).unwrap_or_default().into_iter().map(|e|{let id=e.id.clone();view!{<option value=e.id prop:selected=move||edge.get()==id>{format!("{} → {}",e.source,e.target)}</option>}}).collect_view()}</select></label>
          <button class="tool-button" title="Use the selected edge's exact shared endpoints for a new preview" on:click=move |_|s.trace_load_edge(edge.get())>"Load endpoints"</button>
          <button class="tool-button" title="Replace only this edge with the preview; preserve all other edges" disabled=move||{let v=s.resources.features().vessel_trace().get();v.preview.is_none()||v.edit.is_none()||s.readonly()} on:click=move |_|s.trace_apply(true)>{move||if s.resources.features().vessel_trace().get().edit.as_ref().is_some_and(|e|e.2.is_empty()){"Apply refit"}else{"Replace edge"}}</button>
        </div>
      </Show>
    </div>}
}
#[component]
pub(in crate::app) fn TracePreview(plane: Plane, scale: f64) -> impl IntoView {
    let s = expect_context::<Session>();
    move || {
        let v = s.resources.features().vessel_trace().get();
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
                        s.resources.workspace().crosshair.get()[plane.axes().2] as f64,
                        s.resources.workspace().timepoint.get() as i32,
                        s.resources.annotations().slab.get().max(0.5),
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
