//! Physical mapped surface controls view.
use crate::api::{color_hex, parse_color_hex};
use crate::app::application::session::Session;
use crate::app::core::workspace_request::WorkspaceRequestIdentity;
use crate::app::services::http_client::{delete_route, get_route, patch_route};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_scene::{Annotation, AnnotationGeometry};
#[derive(Clone)]
struct Target {
    origin: String,
    dataset: String,
    identity: WorkspaceRequestIdentity,
}
impl Target {
    fn current(session: Session) -> Option<Self> {
        let identity = session.workspace_requests.identity()?;
        let origin = identity.origin.clone();
        let dataset = identity.route_name.clone();
        Some(Self {
            origin,
            dataset,
            identity,
        })
    }
    fn active(&self, session: Session) -> bool {
        session.workspace_requests.accepts(&self.identity)
    }
}
fn update(
    session: Session,
    rows: RwSignal<Vec<Annotation>>,
    target: &Target,
    value: newvolim_api_contracts::endpoints::PhysicalObjectDocument,
) {
    if !target.active(session) {
        return;
    }
    rows.set(value.annotations);
    session.dispatch_ui(crate::app::application::session::SessionUiCommand::ErrorChanged(None));
    session.request_volume();
}
fn fail(session: Session, target: &Target, message: String) {
    if target.active(session) {
        session.fail(message.to_string())
    }
}
fn refresh(session: Session, rows: RwSignal<Vec<Annotation>>) {
    rows.set(vec![]);
    let Some(target) = Target::current(session) else {
        return;
    };
    spawn_local(async move {
        let result = async {
            let route = crate::api::core::route_target::<
                newvolim_api_contracts::endpoints::PhysicalObjectsList,
            >(
                &target.origin,
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: target.dataset.clone(),
                },
                &newvolim_protocol::NoParameters {},
            )?;
            get_route(&route).await
        }
        .await;
        match result {
            Ok(value) => {
                if target.active(session) {
                    update(session, rows, &target, value);
                }
            }
            Err(_) => {
                if target.active(session) {
                    rows.set(vec![]);
                }
            }
        }
    });
}
fn edit(
    session: Session,
    rows: RwSignal<Vec<Annotation>>,
    id: u64,
    body: newvolim_api_contracts::endpoints::PhysicalObjectDisplayEdit,
) {
    let Some(target) = Target::current(session) else {
        return;
    };
    spawn_local(async move {
        let result = async {
            let route = crate::api::core::route_target::<
                newvolim_api_contracts::endpoints::PhysicalObjectsDisplay,
            >(
                &target.origin,
                &newvolim_api_contracts::endpoints::DatasetObjectIdPath {
                    dataset: target.dataset.clone(),
                    id,
                },
                &newvolim_protocol::NoParameters {},
            )?;
            patch_route(&route, &body).await
        }
        .await;
        match result {
            Ok(value) => update(session, rows, &target, value),
            Err(e) => {
                fail(session, &target, e.to_string());
                if target.active(session) {
                    refresh(session, rows);
                }
            }
        }
    });
}
fn remove(session: Session, rows: RwSignal<Vec<Annotation>>, id: u64) {
    let Some(target) = Target::current(session) else {
        return;
    };
    spawn_local(async move {
        let result = async {
            let route = crate::api::core::route_target::<
                newvolim_api_contracts::endpoints::PhysicalObjectsDelete,
            >(
                &target.origin,
                &newvolim_api_contracts::endpoints::DatasetObjectIdPath {
                    dataset: target.dataset.clone(),
                    id,
                },
                &newvolim_protocol::NoParameters {},
            )?;
            delete_route(&route).await
        }
        .await;
        match result {
            Ok(value) => update(session, rows, &target, value),
            Err(error) => fail(session, &target, error.to_string()),
        }
    });
}
#[component]
pub(in crate::app) fn SurfaceControls() -> impl IntoView {
    let session = expect_context::<Session>();
    let rows = RwSignal::new(Vec::<Annotation>::new());
    let expanded = RwSignal::new(false);
    let selected = RwSignal::new(None::<u64>);
    Effect::new(move || {
        let _ = session.dataset.get();
        let _ = session.origin.get();
        selected.set(None);
        refresh(session, rows);
    });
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
                <h3>"Surfaces"</h3>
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
                    let id = item.id.0;
                    let name = item.label.clone();
                    let visible = item.visible;
                    let wire = matches!(&item.geometry, AnnotationGeometry::TriangleMesh{wireframe:true,..});
                    let original_color = item.color_srgb;
                    let override_color = item.color_override_srgb;
                    let color = override_color.unwrap_or(original_color);
                    let opacity = RwSignal::new((item.opacity * 100.0).round() as u32);
                    view! {
                        <div class="row"><label>"Name "<input type="text" aria-label="Surface name" prop:value=name disabled=move || session.readonly()
                            on:change=move |ev| edit(session, rows, id, newvolim_api_contracts::endpoints::PhysicalObjectDisplayEdit { label:Some(event_target_value(&ev)), ..Default::default() })/></label></div>
                        <div class="annotation-edit">
                            <label><input type="checkbox" aria-label="Show surface" prop:checked=visible disabled=move || session.readonly()
                                on:change=move |ev| edit(session, rows, id, newvolim_api_contracts::endpoints::PhysicalObjectDisplayEdit { visible:Some(event_target_checked(&ev)), ..Default::default() })/>" Show"</label>
                            <label>"Opacity "<input type="range" min="0" max="100" step="1" aria-label="Surface opacity" prop:value=move || opacity.get().to_string() disabled=move || session.readonly()
                                on:input=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<u32>() { opacity.set(value); } }
                                on:change=move |_| { edit(session, rows, id, newvolim_api_contracts::endpoints::PhysicalObjectDisplayEdit { opacity:Some(opacity.get_untracked() as f32 / 100.0), ..Default::default() }); } />
                                <span>{move || format!("{}%", opacity.get())}</span></label>
                            <label><input type="checkbox" aria-label="Override surface color" prop:checked=override_color.is_some() disabled=move || session.readonly()
                                on:change=move |ev| edit(session, rows, id, if event_target_checked(&ev) { newvolim_api_contracts::endpoints::PhysicalObjectDisplayEdit { color_override_srgb:Some(color), ..Default::default() } } else { newvolim_api_contracts::endpoints::PhysicalObjectDisplayEdit { reset_color:Some(true), ..Default::default() } })/>" Override color"</label>
                            <label>"Color "<input type="color" aria-label="Surface color" prop:value=color_hex(color) disabled=move || session.readonly() || override_color.is_none()
                                on:change=move |ev| if let Some(color) = parse_color_hex(&event_target_value(&ev)) { edit(session, rows, id, newvolim_api_contracts::endpoints::PhysicalObjectDisplayEdit { color_override_srgb:Some(color), ..Default::default() }); }/></label>
                            <label><input type="checkbox" aria-label="Surface wireframe" prop:checked=wire disabled=move || session.readonly()
                                on:change=move |ev| edit(session, rows, id, newvolim_api_contracts::endpoints::PhysicalObjectDisplayEdit { wireframe:Some(event_target_checked(&ev)), ..Default::default() })/>" Wireframe"</label>
                        </div>
                        <button class="plain-button" disabled=move || session.readonly() on:click=move |_| {
                            remove(session, rows, id);
                        }>"Delete"</button>
                    }
                })}
            </Show>
        </div>
    }
}
