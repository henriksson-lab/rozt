//! Physical mapped surface controls view.
use crate::app::application::session::{surface_controller::SurfaceCommand, Session};
use crate::overlay_colors::{color_hex, parse_color_hex};
use leptos::prelude::*;
use newvolim_scene::AnnotationGeometry;
#[component]
pub(in crate::app) fn SurfaceControls() -> impl IntoView {
    let session = expect_context::<Session>();
    let controller = session.surface_controller();
    let rows = controller.rows();
    let expanded = RwSignal::new(true);
    let selected = controller.selection();
    Effect::new(move || {
        let _ = session.identity.dataset().get();
        let _ = session.identity.origin().get();
        selected.set(None);
        controller.dispatch(SurfaceCommand::Load);
    });
    Effect::new(move || {
        let items = rows.get();
        if !items
            .iter()
            .any(|item| Some(item.id.0) == selected.get_untracked())
        {
            selected.set(items.first().map(|item| item.id.0));
        }
    });
    // The shared controller is session-owned; an outgoing tab must not retire the new tab's load.
    let active = move || {
        rows.get()
            .into_iter()
            .find(|item| Some(item.id.0) == selected.get())
    };
    view! {
        <div class="layer-block add-layer">
            <div class="card-header section-card-header">
                <button class="card-disclosure" aria-label="Show or hide surfaces" aria-expanded=move || expanded.get().to_string()
                    on:click=move |_| expanded.update(|value| *value = !*value)>{move || if expanded.get() {"▼"} else {"▶"}}</button>
                <h3>"Meshes"</h3>
                <span class="layer-meta">{move || rows.get().len()}</span>
            </div>
            <Show when=move || expanded.get()>
                <div class="annotation-list">
                    {move || rows.get().into_iter().map(|item| {
                        let id = item.id.0;
                        let label = item.label.clone();
                        view! { <button class="annotation-row" class:active=move || selected.get() == Some(id)
                            on:click=move |_| selected.set(Some(id))>{label}</button> }
                    }).collect_view()}
                </div>
                {move || active().map(|item| {
                    view! { <SurfaceDisplayEditor item=item/> }

                })}
            </Show>
        </div>
    }
}

/// The sidebar and picked-object popup use the identical display editor and controller.
#[component]
pub(in crate::app) fn SurfaceDisplayEditor(item: newvolim_scene::Annotation) -> impl IntoView {
    let session = expect_context::<Session>();
    let controller = session.surface_controller();
    let advanced = controller.advanced();
    let id = item.id.0;
    let name = item.label.clone();
    let visible = item.visible;
    let wire = matches!(
        &item.geometry,
        AnnotationGeometry::TriangleMesh {
            wireframe: true,
            ..
        }
    ) || item.geometry.mesh_assets().first().is_some_and(|asset|asset.wireframe);
    let mesh_options=item.geometry.mesh_assets().first().map(|asset|(asset.smooth_shading,asset.two_sided));
    let original_color = item.color_srgb;
    let override_color = item.color_override_srgb;
    let color = override_color.unwrap_or(original_color);
    let opacity = RwSignal::new((item.opacity() * 100.0).round() as u32);
    view! {
        <div class="annotation-edit">
            <label><input type="checkbox" aria-label="Show surface" prop:checked=visible disabled=move || session.readonly()
                on:change=move |ev| controller.dispatch(SurfaceCommand::Edit { id, body: newvolim_api_contracts::endpoints::PhysicalObjectDisplayEdit { visible:Some(event_target_checked(&ev)), ..Default::default() } })/>" Show mesh"</label>
            <label>"Mesh opacity "<input type="range" min="0" max="100" step="1" aria-label="Surface opacity" prop:value=move || opacity.get().to_string() disabled=move || session.readonly()
                on:input=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<u32>() { opacity.set(value); } }
                on:change=move |_| controller.dispatch(SurfaceCommand::Edit { id, body: newvolim_api_contracts::endpoints::PhysicalObjectDisplayEdit { opacity:Some(opacity.get_untracked() as f32 / 100.0), ..Default::default() } }) />
                <span>{move || format!("{}%", opacity.get())}</span></label>
            <label><input type="checkbox" aria-label="Surface wireframe" prop:checked=wire disabled=move || session.readonly()
                on:change=move |ev| controller.dispatch(SurfaceCommand::Edit { id, body: newvolim_api_contracts::endpoints::PhysicalObjectDisplayEdit { wireframe:Some(event_target_checked(&ev)), ..Default::default() } })/>" Wireframe"</label>
        </div>
        <details class="surface-appearance" prop:open=move || advanced.get()
            on:toggle=move |ev| advanced.set(event_target::<web_sys::HtmlElement>(&ev).has_attribute("open"))><summary>"More mesh settings"</summary>
        <div class="row"><label>"Name "<input type="text" aria-label="Surface name" prop:value=name disabled=move || session.readonly()
            on:change=move |ev| controller.dispatch(SurfaceCommand::Edit { id, body: newvolim_api_contracts::endpoints::PhysicalObjectDisplayEdit { label:Some(event_target_value(&ev)), ..Default::default() } })/></label></div>
        <div class="annotation-edit">
            <label><input type="checkbox" aria-label="Override surface color" prop:checked=override_color.is_some() disabled=move || session.readonly()
                on:change=move |ev| controller.dispatch(SurfaceCommand::Edit { id, body: if event_target_checked(&ev) { newvolim_api_contracts::endpoints::PhysicalObjectDisplayEdit { color_override_srgb:Some(color), ..Default::default() } } else { newvolim_api_contracts::endpoints::PhysicalObjectDisplayEdit { reset_color:Some(true), ..Default::default() } } })/>" Override color"</label>
            <label>"Color "<input type="color" aria-label="Surface color" prop:value=color_hex(color) disabled=move || session.readonly() || override_color.is_none()
                on:change=move |ev| if let Some(color) = parse_color_hex(&event_target_value(&ev)) { controller.dispatch(SurfaceCommand::Edit { id, body: newvolim_api_contracts::endpoints::PhysicalObjectDisplayEdit { color_override_srgb:Some(color), ..Default::default() } }); }/></label>
            {mesh_options.map(|(smooth, two_sided)| view! {
                <label><input type="checkbox" aria-label="Smooth surface shading" prop:checked=smooth disabled=move || session.readonly()
                    on:change=move |ev| controller.dispatch(SurfaceCommand::Edit { id, body: newvolim_api_contracts::endpoints::PhysicalObjectDisplayEdit { smooth_shading:Some(event_target_checked(&ev)), ..Default::default() } })/>" Smooth"</label>
                <label><input type="checkbox" aria-label="Render both surface sides" prop:checked=two_sided disabled=move || session.readonly()
                    on:change=move |ev| controller.dispatch(SurfaceCommand::Edit { id, body: newvolim_api_contracts::endpoints::PhysicalObjectDisplayEdit { two_sided:Some(event_target_checked(&ev)), ..Default::default() } })/>" Two-sided"</label>
            })}
        </div>
        <button class="plain-button" disabled=move || session.readonly() on:click=move |_| {
            controller.dispatch(SurfaceCommand::Delete { id });
        }>"Delete mesh"</button>
        </details>
    }
}
