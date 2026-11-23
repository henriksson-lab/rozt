//! Reusable source-space XYZ point editing view; annotation types own selection and commits.
use crate::app::application::session::Session;
use leptos::prelude::*;
use newvolim_scene::authoring::axis_gizmo::AxisDrag;
/// Reusable view for source-axis editing of any spatial annotation point. Its parent owns
/// pointer capture, draft lifetime, commit, selection, undo and dataset admission.
#[component]
pub(in crate::app) fn SourceAxisGizmo(
    point: [f64; 3],
    projected: [Option<[f64; 3]>; 4],
    source_steps: [f64; 3],
    on_begin: Callback<(web_sys::PointerEvent, AxisDrag)>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let Some(p) = projected[0] else {
        return ().into_any();
    };
    (0..3).filter_map(|axis| {
        let q=projected[axis+1]?;let v=[q[0]-p[0],q[1]-p[1]];let length=v[0].hypot(v[1]);
        if length<1. || !length.is_finite(){return None;}
        let tip=[p[0]+v[0]/length*60.,p[1]+v[1]/length*60.];
        let color=["#ff6262","#64e787","#6da9ff"][axis];
        let perpendicular=[-v[1]/length*5.,v[0]/length*5.];
        let back=[tip[0]-v[0]/length*10.,tip[1]-v[1]/length*10.];
        Some(view!{<g data-source-axis=axis style:pointer-events="stroke" on:pointerdown=move|ev:web_sys::PointerEvent| {
            if ev.button()!=0 {return;}
            ev.prevent_default();ev.stop_propagation();
            if session.readonly(){return;}
            if let Some(controller)=AxisDrag::perspective_scaled(point,axis,[ev.client_x() as f64,ev.client_y() as f64],p,q,source_steps[axis]) {on_begin.run((ev,controller));}
        }><title>{format!("Drag source {}",["X","Y","Z"][axis])}</title>
            <path d=format!("M {} {} L {} {}",p[0],p[1],tip[0],tip[1]) stroke="transparent" stroke-width="16"/>
            <path d=format!("M {} {} L {} {}",p[0],p[1],tip[0],tip[1]) stroke=color stroke-width="3"/>
            <polygon points=format!("{},{} {},{} {},{}",tip[0],tip[1],back[0]+perpendicular[0],back[1]+perpendicular[1],back[0]-perpendicular[0],back[1]-perpendicular[1]) fill=color stroke=color/>
            <text x=tip[0]+7. y=tip[1]+4. fill=color font-size="12">{["X","Y","Z"][axis]}</text>
        </g>})
    }).collect_view().into_any()
}
