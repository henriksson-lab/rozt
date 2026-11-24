//! Thin box views over native annotation commands and shared source-axis drag geometry.
use super::source_axis_gizmo::SourceAxisGizmo;
use crate::app::application::session::Session;
use crate::app::services::annotation_store::AnnotationCommand;
use leptos::{prelude::*, task::spawn_local};
use newvolim_protocol::{AnnotationSemantic, Box3dData, OrthogonalPlane};
use newvolim_scene::authoring::{axis_gizmo::AxisDrag, box3d::EDGES};
use wasm_bindgen::JsCast;

fn selected_box(session: Session) -> Option<(u64, Box3dData)> {
    let id = session.resources.annotations().selected.get();
    session
        .resources
        .annotations()
        .layers
        .get()
        .into_iter()
        .find(|l| l.visible && Some(l.id) == session.resources.annotations().layer.get())?
        .annotations
        .into_iter()
        .find_map(|a| {
            if Some(a.id) == id
                && !a.locked
                && a.plane.t == session.resources.workspace().timepoint.get() as i32
            {
                match a.semantic {
                    Some(AnnotationSemantic::Box3d(b)) => Some((a.id, b)),
                    _ => None,
                }
            } else {
                None
            }
        })
}
fn select_box(session:Session,instance:String,layer:u64,id:u64)->bool {
    if !session.activate_annotation_editor(false){return false;}
    if session.resources.annotations().instance.get_untracked()!=instance && !session.switch_annotation_image(instance){return false;}
    session.annotations.select_layer(Some(layer));
    session.resources.annotations().dispatch(AnnotationCommand::SelectObject(Some(id)));true
}
fn capture(ev: &web_sys::PointerEvent, class: &str) {
    ev.prevent_default();
    ev.stop_propagation();
    if let Some(element) = ev
        .target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        .and_then(|e| e.closest(class).ok().flatten())
    {
        let _ = element.set_pointer_capture(ev.pointer_id());
    }
}
#[derive(Clone)]
struct SliceDrag {
    id: u64,
    bounds: Box3dData,
    corner: usize,
    free: usize,
    start: [f64; 3],
    client: [f64; 2],
    reference_delta: [[f64; 3]; 2],
    next: Box3dData,
    context: Vec<u8>,
}

#[component]
pub(in crate::app) fn BoxSliceHandles(plane: OrthogonalPlane, pixel_radius: f64) -> impl IntoView {
    let session = expect_context::<Session>();
    let drag = StoredValue::new(None::<SliceDrag>);
    let preview = RwSignal::new(None::<Box3dData>);
    let escape=window_event_listener(leptos::ev::keydown,move|ev| {
        if ev.key()=="Escape" {if drag.with_value(|d|d.is_some()){ev.prevent_default();}drag.set_value(None);preview.set(None);}
    });
    on_cleanup(move||escape.remove());
    let moved = move |ev: web_sys::PointerEvent| {
        let Some(mut d) = drag.get_value() else {
            return;
        };
        ev.stop_propagation();
        ev.prevent_default();
        if d.context != session.box_edit_context() {
            drag.set_value(None);
            preview.set(None);
            return;
        }
        let delta = [
            ev.client_x() as f64 - d.client[0],
            ev.client_y() as f64 - d.client[1],
        ];
        let mut p = d.start;
        for a in 0..3 {
            if a != d.free {
                p[a] += delta[0] * d.reference_delta[0][a] + delta[1] * d.reference_delta[1][a];
            }
        }
        if let Some(next) = d.bounds.move_corner(d.corner, p) {
            d.next = next.clone();
            preview.set(Some(next));
            drag.set_value(Some(d));
        }
    };
    let up = move |ev: web_sys::PointerEvent| {
        if let Some(d) = drag.get_value() {
            ev.stop_propagation();
            if d.context == session.box_edit_context() {
                session.commit_box_annotation(d.id, d.bounds, d.next);
            }
        }
        drag.set_value(None);
        preview.set(None);
    };
    view! {<g class="box-slice-handles" on:pointermove=moved on:pointerup=up on:pointercancel=move|ev:web_sys::PointerEvent|{ev.stop_propagation();drag.set_value(None);preview.set(None);}>
        {move || {
            let cut=session.resources.workspace().crosshair.get()[plane.axes().2] as f64;
            let time=session.resources.workspace().timepoint.get() as i32;
            let instance=StoredValue::new(session.resources.annotations().instance.get());
            session.resources.annotations().layers.get().into_iter().filter(|l|l.visible).flat_map(|layer| {
                layer.annotations.into_iter().filter_map(move |a| {
                    let Some(AnnotationSemantic::Box3d(b))=a.semantic else{return None;};
                    if a.plane.t!=time{return None;}
                    let g=session.box_slice_geometry(&b,plane,cut)?;
                    let id=a.id;let layer_id=layer.id;
                    Some(view!{<path d=crate::app::core::annotation_geometry::annotation_svg_path(&g,1.) fill="none" stroke="transparent" stroke-width=12.*pixel_radius style:pointer-events="stroke"
                        on:pointerdown=move|ev:web_sys::PointerEvent|{ev.prevent_default();ev.stop_propagation();select_box(session,instance.get_value(),layer_id,id);}/>})
                })
            }).collect_view()
        }}
        {move || {
            if session.readonly(){return Vec::new().into_view();}
            let Some((id,original))=selected_box(session) else{return Vec::new().into_view();};
            let bounds=preview.get().unwrap_or_else(||original.clone());
            let cut=session.resources.workspace().crosshair.get()[plane.axes().2] as f64;
            let Some(corners)=session.box_reference_corners(&bounds) else{return Vec::new().into_view();};
            let (h,v,d)=plane.frame().axis_indices();
            let mut handles=Vec::new();
            for (a,b) in EDGES {
                let (pa,pb)=(corners[a],corners[b]);let denom=pb[d]-pa[d];
                if denom.abs()<1e-9 {continue;}
                let t=(cut-pa[d])/denom;if !(-1e-9..=1.+1e-9).contains(&t){continue;}
                let p:[f64;3]=std::array::from_fn(|i|pa[i]+t*(pb[i]-pa[i]));
                let free=(a^b).trailing_zeros() as usize;
                handles.push((a,free,[p[h]+0.5,p[v]+0.5]));
            }
            handles.into_iter().map(|(corner,free,p)| {
                let original=original.clone();
                view! {<circle class="annotation-handle box-slice-handle" style:pointer-events="all" cx=p[0] cy=p[1] r=5.*pixel_radius
                    on:pointerdown=move |ev:web_sys::PointerEvent| {
                        if ev.button()!=0 {return;}
                        capture(&ev,".box-slice-handles");
                        let Some(owner)=session.annotation_image() else{return;};
                        let Some(reference)=session.resources.workspace().layers.get_untracked().into_iter().find(|l|l.layer_id==0) else{return;};
                        // SVG's screen mapping includes anisotropy, pan, zoom and arbitrary CSS
                        // layout. Derive the local screen differential from its viewBox extent.
                        let Some(svg)=ev.target().and_then(|t|t.dyn_into::<web_sys::Element>().ok()).and_then(|e|e.closest("svg").ok().flatten()) else{return;};
                        let rect=svg.get_bounding_client_rect();
                        let shape=session.resources.workspace().voxel_shape.get_untracked().unwrap_or([1;3]);
                        if rect.width()<=0. ||rect.height()<=0. {return;}
                        let mut dx=[0.;3];dx[h]=shape[h] as f64/rect.width();
                        let mut dy=[0.;3];dy[v]=shape[v] as f64/rect.height();
                        let zero=owner.transform.world_to_voxel(reference.transform.voxel_to_world([0.;3]));
                        let delta=[dx,dy].map(|p| {let p=owner.transform.world_to_voxel(reference.transform.voxel_to_world(p));std::array::from_fn(|a|p[a]-zero[a])});
                        drag.set_value(Some(SliceDrag{id,bounds:original.clone(),corner,free,start:original.corners()[corner],client:[ev.client_x() as f64,ev.client_y() as f64],reference_delta:delta,next:original.clone(),context:session.box_edit_context()}));
                    }/>}
            }).collect::<Vec<_>>().into_view()
        }}
        {move ||preview.get().and_then(|b|session.box_slice_geometry(&b,plane,session.resources.workspace().crosshair.get()[plane.axes().2] as f64)).map(|g|view!{<path d=crate::app::core::annotation_geometry::annotation_svg_path(&g,1.) fill="none" stroke="#ffd24d" stroke-width=2.*pixel_radius style:pointer-events="none"/>})}
    </g>}
}

#[derive(Clone)]
struct ProjectedBox {
    instance: String,
    id: u64,
    layer: u64,
    bounds: Box3dData,
    points: Vec<Option<[f64; 3]>>,
    steps: [f64; 3],
}
#[derive(Clone)]
struct VolumeDrag {
    id: u64,
    corner: usize,
    original: Box3dData,
    axis: AxisDrag,
    next: Box3dData,
    context: Vec<u8>,
}

#[component]
pub(in crate::app) fn BoxVolumeHandles() -> impl IntoView {
    let session = expect_context::<Session>();
    let node = NodeRef::<leptos::html::Div>::new();
    let projected = RwSignal::new(Vec::<ProjectedBox>::new());
    let selected_corner = RwSignal::new(None::<(u64, usize)>);
    let drag = StoredValue::new(None::<VolumeDrag>);
    let preview = RwSignal::new(None::<(u64, Box3dData)>);
    let escape=window_event_listener(leptos::ev::keydown,move|ev| {
        if ev.key()=="Escape" {if drag.with_value(|d|d.is_some()){ev.prevent_default();}drag.set_value(None);preview.set(None);selected_corner.set(None);}
    });
    on_cleanup(move||escape.remove());
    Effect::new(move || {
        let _ = session.identity.dataset().get();
        let _ = session.resources.annotations().instance.get();
        selected_corner.set(None);
    });
    let requests = crate::app::core::request_authority::RequestAuthority::<u64>::new();
    let generation = StoredValue::new(0u64);
    Effect::new(move || {
        let camera = session.resources.presentation().camera().get();
        let _=session.resources.workspace().focus.get();
        let _=session.resources.presentation().volume_focus().get();
        let _=session.resources.presentation().volume_center_locked().get();
        let _ = session.resources.workspace().layers.get();
        let layers = session.resources.annotations().layers.get();
        let _ = session.resources.workspace().crosshair.get();
        let _ = session.shell.layout_revision().get();
        let _ = session.identity.dataset().get();
        let Some(node) = node.get() else {
            return;
        };
        let Some(identity) = session.workspace_requests.identity() else {
            return;
        };
        let Some(image) = session.annotation_image() else {
            return;
        };
        if !image.visible {requests.retire();projected.set(Vec::new());return;}
        let time = session.resources.workspace().timepoint.get() as i32;
        let mut rows = Vec::new();
        let mut points = Vec::new();
        for layer in layers.into_iter().filter(|l| l.visible) {
            for a in layer.annotations {
                if a.locked || a.plane.t != time {
                    continue;
                }
                let Some(AnnotationSemantic::Box3d(b)) = a.semantic else {
                    continue;
                };
                if b.dataset_id != layer.dataset_id || b.source_revision != image.source_revision {
                    continue;
                }
                if points.len() + 32 > 4096 {
                    break;
                }
                let steps = std::array::from_fn(|a| (b.max[a] - b.min[a]) * 0.25);
                for p in b.corners() {
                    points.push(image.transform.voxel_to_world(p));
                    for axis in 0..3 {
                        let mut q = p;
                        q[axis] += steps[axis];
                        points.push(image.transform.voxel_to_world(q));
                    }
                }
                rows.push(ProjectedBox {
                    instance:image.instance_id.clone(),
                    id: a.id,
                    layer: layer.id,
                    bounds: b,
                    points: Vec::new(),
                    steps,
                });
            }
        }
        generation.update_value(|g| *g += 1);
        let ticket = match requests.issue(generation.get_value()) {
            Ok(ticket) => ticket,
            Err(_) => return,
        };
        // Most views have no 3D boxes: skip the forced layout and the handle re-render then
        // (this effect runs on every camera and 2D focus change).
        if rows.is_empty() {
            if projected.with_untracked(|projected| !projected.is_empty()) {
                projected.set(Vec::new());
            }
            return;
        }
        projected.set(Vec::new());
        let rect = node.get_bounding_client_rect();
        let width = rect.width().round().max(1.) as u32;
        let height = rect.height().round().max(1.) as u32;
        let shape = session
            .resources
            .workspace()
            .voxel_shape
            .get_untracked()
            .unwrap_or([1; 3]);
        let query = newvolim_protocol::AnnotationSceneQuery {
            width,
            height,
            orbit_x: 0,
            orbit_y: 0,
            zoom: camera.zoom,
            orientation: Some(newvolim_protocol::QueryValueV1(camera.orientation)),
            focus_xyz: Some(newvolim_protocol::QueryValueV1(
                crate::plane_mapping::normalized_focus_xyz(
                    session.render_lifecycle.effective_focus(),
                    shape,
                ),
            )),
            recipe: Some(newvolim_protocol::QueryValueV1(
                newvolim_protocol::TileDisplayRecipe::from_layers(
                    &session.resources.workspace().layers.get_untracked(),
                    &std::collections::HashMap::new(),
                ),
            )),
            annotation_visibility: None,
        };
        spawn_local(async move {
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AnnotationHandlesProject,
            >(
                &identity.origin,
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: identity.route_name.clone(),
                },
                &query,
            );
            let result = match target {
                Ok(target) => crate::app::services::http_client::post_route_abortable(
                    &target,
                    &points,
                    ticket.signal(),
                )
                .await
                .map_err(|e| e.to_string()),
                Err(e) => Err(e),
            };
            if !requests.accepts(&ticket) || !session.workspace_requests.accepts(&identity) {
                return;
            }
            match result {
                Ok(points) if points.len() == rows.len() * 32 => {
                    for (row, points) in rows.iter_mut().zip(points.chunks(32)) {
                        row.points = points.to_vec();
                    }
                    projected.set(rows);
                }
                Ok(_) => session.fail("Box handle projection returned an invalid point count"),
                Err(e) => session.fail(format!("Box handles: {e}")),
            }
        });
    });
    on_cleanup(move || {
        requests.retire();
    });
    let moved = move |ev: web_sys::PointerEvent| {
        let Some(mut d) = drag.get_value() else {
            return;
        };
        ev.prevent_default();
        ev.stop_propagation();
        if d.context != session.box_edit_context() {
            drag.set_value(None);
            preview.set(None);
            return;
        }
        if let Some(p) = d
            .axis
            .position([ev.client_x() as f64, ev.client_y() as f64])
        {
            if let Some(next) = d.original.move_corner(d.corner, p) {
                d.next = next.clone();
                preview.set(Some((d.id, next)));
                drag.set_value(Some(d));
            }
        }
    };
    let up = move |ev: web_sys::PointerEvent| {
        if let Some(d) = drag.get_value() {
            ev.stop_propagation();
            if d.context == session.box_edit_context() {
                session.commit_box_annotation(d.id, d.original, d.next);
            }
        }
        drag.set_value(None);
        preview.set(None);
    };
    view! {<div node_ref=node class="box-volume-handles" style="position:absolute;inset:0;pointer-events:none;z-index:5" on:pointermove=moved on:pointerup=up on:pointercancel=move|ev:web_sys::PointerEvent|{ev.stop_propagation();drag.set_value(None);preview.set(None);}>
        <svg width="100%" height="100%" style="overflow:visible;pointer-events:none">
            {move || projected.get().into_iter().map(|row| {
                let id=row.id;let layer=row.layer;let instance=StoredValue::new(row.instance.clone());let bounds=StoredValue::new(row.bounds.clone());let points=StoredValue::new(row.points.clone());
                let path=EDGES.iter().filter_map(|(a,b)|{let a=row.points[*a*4]?;let b=row.points[*b*4]?;Some(format!("M {} {} L {} {}",a[0],a[1],b[0],b[1]))}).collect::<Vec<_>>().join(" ");
                view! {<g><path d=path stroke="#ffd24d" stroke-width="1.5" fill="none" opacity="0.8"/>
                    {(0..8).filter_map(|corner| {
                        let p=row.points[corner*4]?;
                        Some(view!{<circle cx=p[0] cy=p[1] r="5" fill="#232a34" stroke="#ffd24d" stroke-width="2" style:pointer-events="all"
                            aria-label=format!("Select box {id} corner {}",corner+1) on:pointerdown=move|ev:web_sys::PointerEvent|{
                                if ev.button()!=0 {return;}
                                ev.prevent_default();ev.stop_propagation();
                                if select_box(session,instance.get_value(),layer,id){selected_corner.set(Some((id,corner)));}
                            }/>})
                    }).collect_view()}
                    {move ||selected_corner.get().filter(|(selected,_)|*selected==id && session.resources.annotations().selected.get()==Some(id)).map(|(_,corner)| {
                        let source=bounds.get_value().corners()[corner];let points=points.get_value();let Some(_p)=points[corner*4] else{return ().into_any();};
                        let projections=std::array::from_fn(|i|points[corner*4+i]);
                        let steps=row.steps;
                        view!{<SourceAxisGizmo point=source projected=projections source_steps=steps on_begin=Callback::new(move |(ev,controller):(web_sys::PointerEvent,AxisDrag)| {
                            capture(&ev,".box-volume-handles");
                            let b=bounds.get_value();drag.set_value(Some(VolumeDrag{id,corner,original:b.clone(),axis:controller,next:b,context:session.box_edit_context()}));
                        })/>}.into_any()

                    })}
                </g>}
            }).collect_view()}
            {move||preview.get().and_then(|(id,b)| {
                let rows=projected.get_untracked();let row=rows.iter().find(|r|r.id==id)?;
                // Perspective interpolation of each moved corner from source-axis samples.
                let original=row.bounds.corners();let next=b.corners();
                let mut p=[[0.;2];8];
                for c in 0..8 {let base=row.points[c*4]?;let mut depth=base[2];let mut numerator=[base[0]*depth,base[1]*depth];
                    for a in 0..3 {let q=row.points[c*4+a+1]?;let delta=(next[c][a]-original[c][a])/row.steps[a];depth+=delta*(q[2]-base[2]);for k in 0..2{numerator[k]+=delta*(q[k]*q[2]-base[k]*base[2]);}}
                    if depth<=0.{return None;}p[c]=numerator.map(|v|v/depth);
                }
                let path=EDGES.iter().map(|(a,b)|format!("M {} {} L {} {}",p[*a][0],p[*a][1],p[*b][0],p[*b][1])).collect::<Vec<_>>().join(" ");
                Some(view!{<path d=path fill="none" stroke="#fff" stroke-width="2"/>})
            })}
        </svg>
    </div>}
}

#[component]
pub(in crate::app) fn BoxBoundsEditor() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {<Show when=move||selected_box(session).is_some()>
        <details><summary>"Box bounds · source XYZ"</summary>
            {["X","Y","Z"].into_iter().enumerate().map(|(axis,name)|view!{
                <div class="row"><span>{name}</span>
                    {[false,true].into_iter().map(move|high|view!{
                        <input type="number" step="any" aria-label=format!("Box {name} {}",if high{"maximum"}else{"minimum"})
                            disabled=move||session.readonly() prop:value=move||selected_box(session).map(|(_,b)|if high{b.max[axis]}else{b.min[axis]}).unwrap_or(0.)
                            on:change=move|ev|{
                                let Some((id,b))=selected_box(session) else{return;};
                                let Ok(value)=event_target_value(&ev).parse::<f64>() else{session.fail("Box bounds must be finite numbers");return;};
                                let mut next=b.clone();if high{next.max[axis]=value;}else{next.min[axis]=value;}
                                match next.validate(){Ok(())=>session.commit_box_annotation(id,b,next),Err(e)=>session.fail(e)}
                            }/>
                    }).collect_view()}
                </div>
            }).collect_view()}
        </details>
    </Show>}
}
