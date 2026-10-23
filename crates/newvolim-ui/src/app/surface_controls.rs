//! Physical mapped surfaces are separate from editable QuPath ROI layers.
use super::*;
#[derive(Clone)]
struct Target {
    origin: String,
    dataset: String,
    url: String,
}
impl Target {
    fn current(session: Session) -> Option<Self> {
        let origin = session.origin.get_untracked();
        let dataset = session.dataset.get_untracked()?;
        let url = physical_objects_url(&origin, &dataset);
        Some(Self {
            origin,
            dataset,
            url,
        })
    }
    fn active(&self, session: Session) -> bool {
        session.origin.get_untracked() == self.origin
            && session.dataset.get_untracked().as_deref() == Some(self.dataset.as_str())
    }
}
fn update(
    session: Session,
    rows: RwSignal<Vec<serde_json::Value>>,
    target: &Target,
    value: serde_json::Value,
) {
    if !target.active(session) {
        return;
    }
    rows.set(value["annotations"].as_array().cloned().unwrap_or_default());
    session.error.set(None);
    session.request_volume();
}
fn fail(session: Session, target: &Target, message: String) {
    if target.active(session) {
        session.fail(message)
    }
}
fn refresh(session: Session, rows: RwSignal<Vec<serde_json::Value>>) {
    rows.set(vec![]);
    let Some(target) = Target::current(session) else {
        return;
    };
    spawn_local(async move {
        match get_json::<serde_json::Value>(&target.url).await {
            Ok(value) => {
                if target.active(session) {
                    rows.set(value["annotations"].as_array().cloned().unwrap_or_default());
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
    rows: RwSignal<Vec<serde_json::Value>>,
    id: u64,
    body: serde_json::Value,
) {
    let Some(target) = Target::current(session) else {
        return;
    };
    spawn_local(async move {
        let result = mutation_request(gloo_net::http::Request::patch(&format!(
            "{}/{id}",
            target.url
        )))
        .json(&body);
        let result = match result {
            Ok(request) => request.send().await.map_err(|e| e.to_string()),
            Err(error) => Err(error.to_string()),
        };
        match result {
            Ok(response) if response.ok() => match response.json::<serde_json::Value>().await {
                Ok(value) => update(session, rows, &target, value),
                Err(e) => {
                    fail(session, &target, e.to_string());
                    if target.active(session) {
                        refresh(session, rows);
                    }
                }
            },
            Ok(response) => {
                fail(session, &target, response.text().await.unwrap_or_default());
                if target.active(session) {
                    refresh(session, rows);
                }
            }
            Err(e) => {
                fail(session, &target, e);
                if target.active(session) {
                    refresh(session, rows);
                }
            }
        }
    });
}
fn remove(session: Session, rows: RwSignal<Vec<serde_json::Value>>, id: u64) {
    let Some(target) = Target::current(session) else {
        return;
    };
    spawn_local(async move {
        match delete_json::<serde_json::Value>(&format!("{}/{id}", target.url)).await {
            Ok(value) => update(session, rows, &target, value),
            Err(error) => fail(session, &target, error),
        }
    });
}
#[component]
pub(super) fn SurfaceControls() -> impl IntoView {
    let session = expect_context::<Session>();
    let rows = RwSignal::new(Vec::<serde_json::Value>::new());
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
            .find(|item| item["id"].as_u64() == selected.get())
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
                        let id = item["id"].as_u64().unwrap_or(0);
                        let label = item["label"].as_str().unwrap_or("Surface").to_owned();
                        view! { <button class="annotation-row" class:active=move || selected.get() == Some(id)
                            on:click=move |_| selected.set(Some(id))>{label}</button> }
                    }).collect_view()}
                </div>
                {move || active().map(|item| {
                    let id = item["id"].as_u64().unwrap_or(0);
                    let name = item["label"].as_str().unwrap_or("Surface").to_owned();
                    let visible = item["visible"].as_bool().unwrap_or(true);
                    let wire = item["geometry"]["TriangleMesh"]["wireframe"].as_bool().unwrap_or(false);
                    let original_color = serde_json::from_value::<[u8; 3]>(item["color_srgb"].clone()).unwrap_or([255;3]);
                    let override_color = serde_json::from_value::<[u8; 3]>(item["color_override_srgb"].clone()).ok();
                    let color = override_color.unwrap_or(original_color);
                    let opacity = RwSignal::new((item["opacity"].as_f64().unwrap_or(1.0) * 100.0).round() as u32);
                    view! {
                        <div class="row"><label>"Name "<input type="text" aria-label="Surface name" prop:value=name disabled=move || session.readonly()
                            on:change=move |ev| edit(session, rows, id, serde_json::json!({"label":event_target_value(&ev)}))/></label></div>
                        <div class="annotation-edit">
                            <label><input type="checkbox" aria-label="Show surface" prop:checked=visible disabled=move || session.readonly()
                                on:change=move |ev| edit(session, rows, id, serde_json::json!({"visible":event_target_checked(&ev)}))/>" Show"</label>
                            <label>"Opacity "<input type="range" min="0" max="100" step="1" aria-label="Surface opacity" prop:value=move || opacity.get().to_string() disabled=move || session.readonly()
                                on:input=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<u32>() { opacity.set(value); } }
                                on:change=move |_| { edit(session, rows, id, serde_json::json!({"opacity":opacity.get_untracked() as f64 / 100.0})); } />
                                <span>{move || format!("{}%", opacity.get())}</span></label>
                            <label><input type="checkbox" aria-label="Override surface color" prop:checked=override_color.is_some() disabled=move || session.readonly()
                                on:change=move |ev| edit(session, rows, id, if event_target_checked(&ev) { serde_json::json!({"color_override_srgb":color}) } else { serde_json::json!({"reset_color":true}) })/>" Override color"</label>
                            <label>"Color "<input type="color" aria-label="Surface color" prop:value=color_hex(color) disabled=move || session.readonly() || override_color.is_none()
                                on:change=move |ev| if let Some(color) = parse_color_hex(&event_target_value(&ev)) { edit(session, rows, id, serde_json::json!({"color_override_srgb":color})); }/></label>
                            <label><input type="checkbox" aria-label="Surface wireframe" prop:checked=wire disabled=move || session.readonly()
                                on:change=move |ev| edit(session, rows, id, serde_json::json!({"wireframe":event_target_checked(&ev)}))/>" Wireframe"</label>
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
