//! The Fitting ribbon tab: attach a fitting, apply and save arrangements, lay layers out, show and style link sets,
//! inspect the selected link and the open questions of the search behind the fitting.

use crate::app::features::fitting::{Attached, FittingState};
use crate::fitting_model as model;
use crate::app::application::session::Session;
use crate::app::view::ribbon::RibbonGroup;
use leptos::prelude::*;
use model::LinkRef;
use newvolim_protocol::LinkEncoding;

const LIST_ROWS: usize = 200;

fn encoding_label(e: LinkEncoding) -> &'static str {
    match e {
        LinkEncoding::Category => "Category",
        LinkEncoding::Score => "Score",
        LinkEncoding::Length => "Length",
        LinkEncoding::Set => "Link set",
        LinkEncoding::None => "Same for all",
    }
}

fn encoding_value(e: LinkEncoding) -> &'static str {
    match e {
        LinkEncoding::Category => "category",
        LinkEncoding::Score => "score",
        LinkEncoding::Length => "length",
        LinkEncoding::Set => "set",
        LinkEncoding::None => "none",
    }
}

fn encoding_from(value: &str) -> Option<LinkEncoding> {
    [LinkEncoding::Category, LinkEncoding::Score, LinkEncoding::Length, LinkEncoding::Set, LinkEncoding::None]
        .into_iter()
        .find(|e| encoding_value(*e) == value)
}

/// Whether the scene unit is micrometres (lengths are then shown in µm or mm).
fn micrometres(session: Session) -> Option<bool> {
    let unit = session.resources.workspace().spatial_units.get_untracked()[0].clone()?;
    Some(matches!(unit.as_str(), "micrometer" | "micrometre" | "um" | "µm"))
}

/// A length in the scene unit, rounded: µm below a millimetre, mm above.
fn format_length(session: Session, value: f64) -> String {
    match micrometres(session) {
        Some(true) if value.abs() >= 1000.0 => format!("{:.2} mm", value / 1000.0),
        Some(true) => format!("{value:.0} µm"),
        _ => format!("{value:.3}"),
    }
}

/// A position as rounded coordinates in mm or µm.
fn format_position(session: Session, p: [f64; 3]) -> String {
    match micrometres(session) {
        Some(true) if p.iter().any(|v| v.abs() >= 1000.0) => {
            format!("{:.2}, {:.2}, {:.2} mm", p[0] / 1000.0, p[1] / 1000.0, p[2] / 1000.0)
        }
        Some(true) => format!("{:.0}, {:.0}, {:.0} µm", p[0], p[1], p[2]),
        _ => format!("{:.2}, {:.2}, {:.2}", p[0], p[1], p[2]),
    }
}

/// A number with a sensible amount of digits.
fn format_number(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e9 {
        format!("{v:.0}")
    } else if v.abs() >= 100.0 {
        format!("{v:.1}")
    } else if v.abs() >= 1.0 {
        format!("{v:.2}")
    } else {
        format!("{v:.3}")
    }
}

/// `camelCase` / `snake_case` key as words with a capital first letter.
fn readable_key(key: &str) -> String {
    let mut out = String::new();
    for (i, c) in key.chars().enumerate() {
        if c == '_' || c == '-' {
            out.push(' ');
        } else if c.is_ascii_uppercase() && i > 0 {
            out.push(' ');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    let mut chars = out.trim().chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// Readable key–value rows of free metadata: short scalar values only; long text, hashes, lists and
/// nested objects are left out (they stay available through "Copy details").
fn metadata_rows(metadata: &serde_json::Value) -> (Vec<(String, String)>, bool) {
    use serde_json::Value;
    let Some(object) = metadata.as_object() else { return (Vec::new(), !metadata.is_null()) };
    let mut rows = Vec::new();
    let mut omitted = false;
    for (key, value) in object {
        let shown = match value {
            Value::Bool(b) => Some(if *b { "yes".to_owned() } else { "no".to_owned() }),
            Value::Number(n) => n.as_f64().map(format_number),
            Value::String(text) => {
                let hashlike = text.len() >= 16 && text.chars().all(|c| c.is_ascii_hexdigit() || c == '_' || c == '-');
                (text.chars().count() <= 32 && !hashlike && !text.starts_with("ds_")).then(|| text.clone())
            }
            _ => None,
        };
        match shown {
            Some(text) if rows.len() < 6 => rows.push((readable_key(key), text)),
            _ => omitted = true,
        }
    }
    (rows, omitted)
}

#[component]
pub(in crate::app) fn FittingTab() -> impl IntoView {
    let session = expect_context::<Session>();
    let Some(state) = FittingState::get() else {
        return view! { <span class="capability-unavailable">"Fitting is unavailable"</span> }.into_any();
    };
    state.refresh_available();
    // Details start hidden; the ribbon stays one row high until the user asks for them.
    let panel = RwSignal::new(false);
    let current = Memo::new(move |_| state.attached().with(|a| a.first().cloned()));
    let current_id = move || current.with(|c| c.as_ref().map(|c| c.view.id.clone()));
    let datasets = Memo::new(move |_| {
        session.resources.workspace().layers.with(|layers| layers.iter().map(|l| l.dataset_id.clone()).collect::<Vec<_>>())
    });
    let candidates = move || {
        let datasets = datasets.get();
        let attached: Vec<String> = state.attached().with(|a| a.iter().map(|a| a.view.id.clone()).collect());
        state
            .available()
            .get()
            .into_iter()
            .filter(|f| !attached.contains(&f.id) && f.datasets.iter().any(|d| datasets.contains(d)))
            .collect::<Vec<_>>()
    };
    let save_label = RwSignal::new(String::new());
    view! {
        <div class="fitting-controls">
          <div class="fitting-main">
            <RibbonGroup label="Fitting">
                {move || match current.get() {
                    None => view! {
                        <span class="ribbon-note">{move || if candidates().is_empty() { "No fitting for these images" } else { "Attach:" }}</span>
                        {move || candidates().into_iter().take(6).map(|f| {
                            let id = f.id.clone();
                            let title = if f.title.is_empty() { f.id.clone() } else { f.title.clone() };
                            view! { <button class="plain-button" title="Show this fitting's arrangements and links"
                                on:click=move |_| state.attach(&id, None)>{title}</button> }
                        }).collect_view()}
                        <button class="plain-button" title="Look for fittings again" on:click=move |_| state.refresh_available()>"↻"</button>
                    }.into_any(),
                    Some(Attached { view, doc, error }) => {
                        let id = view.id.clone();
                        let reload = id.clone();
                        let title = doc.as_ref().map(|d| if d.title.is_empty() { d.id.clone() } else { d.title.clone() }).unwrap_or_else(|| id.clone());
                        let revision = doc.as_ref().map(|d| d.revision).unwrap_or_default();
                        let toggle = id.clone();
                        let shown = view.show_overlays;
                        view! {
                            <span class="ribbon-note fitting-title" title=format!("Revision {revision}")>{title}</span>
                            <label class="ribbon-check" title="Draw this fitting's links, points and labels in the 2D and 3D views (Ctrl+Z undoes)">
                                <input type="checkbox" aria-label="Show overlays" prop:checked=shown
                                    on:change=move |ev| state.set_overlays_shown(&toggle, event_target_checked(&ev))/>"Show overlays"</label>
                            {error.map(|e| view! { <span class="error ribbon-note" title=e.clone()>"not loaded"</span> })}
                            <button class="plain-button" title="Load the newest revision" on:click=move |_| state.load(&reload)>"↻"</button>
                            <button class="plain-button" title="Remove the fitting from this view" on:click=move |_| state.detach(&id)>"✕"</button>
                        }.into_any()
                    }
                }}
            </RibbonGroup>
            <RibbonGroup label="Details">
                <button class="plain-button" aria-expanded=move || panel.get().to_string() on:click=move |_| panel.update(|p| *p = !*p)>
                    {move || if panel.get() { "Hide details" } else { "Show details" }}</button>
                {move || state.message().get().map(|m| view! { <span class="ribbon-note" title=m.clone()>{m.clone()}</span> })}
            </RibbonGroup>
            <RibbonGroup label="Arrangements">
                {move || current.get().and_then(|c| c.doc.clone().map(|doc| (c.view.active_arrangement.clone(), doc))).map(|(active, doc)| {
                    let fitting = doc.id.clone();
                    model::main_arrangements(&doc).into_iter().cloned().collect::<Vec<_>>().into_iter().map(|a| {
                        let (fitting, id) = (fitting.clone(), a.id.clone());
                        let is_active = active.as_deref() == Some(a.id.as_str());
                        let full = if a.label.is_empty() { a.id.clone() } else { a.label.clone() };
                        // Main kinds read as one short word; the producer's label is the tooltip.
                        let label = match a.kind.as_str() {
                            "overview" => "Overview".to_owned(),
                            "best" => "Best".to_owned(),
                            "partial" => "As far as known".to_owned(),
                            _ => full.clone(),
                        };
                        let title = format!("Place the images as in \"{full}\" (Ctrl+Z undoes)");
                        view! { <button class="plain-button fitting-main-arrangement" class:active=is_active title=title disabled=move || session.readonly()
                            on:click=move |_| state.apply_arrangement(&fitting, &id)>{label}</button> }
                    }).collect_view()
                })}
                <ArrangementPicker state=state/>
                <select class="compact-select fitting-layout" aria-label="Lay out the images" title="Lay all images out for an overview (one undo step)"
                    disabled=move || session.readonly()
                    on:change=move |ev| {
                        let value = event_target_value(&ev);
                        let select = event_target::<web_sys::HtmlSelectElement>(&ev);
                        select.set_value("");
                        match value.as_str() {
                            "rows" => state.lay_out(true),
                            "grid" => state.lay_out(false),
                            _ => {}
                        }
                    }>
                    <option value="" selected>"Lay out…"</option>
                    <option value="rows">"In rows by group"</option>
                    <option value="grid">"On a grid by name"</option>
                </select>
            </RibbonGroup>
            <Show when=move || current.with(|c| c.as_ref().is_some_and(|c| c.doc.is_some()))>
            <RibbonGroup label="Save">
                <input class="fitting-save-name" type="text" placeholder="Name" aria-label="Name of the saved arrangement"
                    prop:value=move || save_label.get() on:input=move |ev| save_label.set(event_target_value(&ev))/>
                <button class="plain-button" title="Save where the images are now as an arrangement of this fitting (readable by the agent)"
                    disabled=move || session.readonly() on:click=move |_| {
                        if let Some(id) = current_id() {
                            state.save_current(&id, save_label.get_untracked());
                            save_label.set(String::new());
                        }
                    }>"Save"</button>
            </RibbonGroup>
            <RibbonGroup label="Links">
                <div class="fitting-links"><LinkStyleControls state=state/></div>
            </RibbonGroup>
            </Show>
          </div>
          <Show when=move || panel.get() && current.with(|c| c.as_ref().is_some_and(|c| c.doc.is_some()))>
            <div class="fitting-panel">
                <LinkSetsPanel state=state/>
                <SelectedLinkPanel state=state/>
                <LinkListPanel state=state/>
                <QuestionsPanel state=state/>
            </div>
          </Show>
        </div>
    }
    .into_any()
}

#[component]
fn LinkStyleControls(state: FittingState) -> impl IntoView {
    let style = move || state.attached().with(|a| a.first().map(|a| a.view.style.clone()));
    let id = move || state.attached().with(|a| a.first().map(|a| a.view.id.clone()));
    let edit = move |f: Box<dyn FnOnce(&mut newvolim_protocol::LinkStyle)>| {
        if let Some(id) = id() {
            state.update_view(&id, |v| f(&mut v.style));
        }
    };
    let select = move |colour: bool, options: &'static [LinkEncoding]| {
        view! {
            <select class="compact-select" aria-label=if colour { "Colour links by" } else { "Link width by" }
                title=if colour { "What the link colour shows" } else { "What the link width shows" }
                on:change=move |ev| {
                    if let Some(e) = encoding_from(&event_target_value(&ev)) {
                        edit(Box::new(move |s| if colour { s.color_by = e } else { s.width_by = e }));
                    }
                }>
                {options.iter().map(|&e| view! {
                    <option value=encoding_value(e)
                        prop:selected=move || style().is_some_and(|s| if colour { s.color_by == e } else { s.width_by == e })>
                        {encoding_label(e)}</option>
                }).collect_view()}
            </select>
        }
    };
    view! {
        <label class="ribbon-number">"Colour"{select(true, &[LinkEncoding::Category, LinkEncoding::Score, LinkEncoding::Length, LinkEncoding::Set])}</label>
        <label class="ribbon-number">"Width"{select(false, &[LinkEncoding::None, LinkEncoding::Score, LinkEncoding::Length])}</label>
        <label class="ribbon-number" title="Hide links whose score is below this (links without a score stay); empty shows all">"Min score"
            <input type="number" step="0.05" prop:value=move || style().and_then(|s| s.min_score).map(|v| v.to_string()).unwrap_or_default()
                on:change=move |ev| {
                    let value = event_target_value(&ev).trim().parse::<f64>().ok().filter(|v| v.is_finite());
                    edit(Box::new(move |s| s.min_score = value));
                }/></label>
        <label class="ribbon-number" title="Line width in pixels">"Line"
            <input type="number" min="0.5" max="12" step="0.5" prop:value=move || style().map(|s| s.width.to_string()).unwrap_or_default()
                on:change=move |ev| {
                    if let Some(value) = event_target_value(&ev).trim().parse::<f32>().ok().filter(|v| v.is_finite()) {
                        edit(Box::new(move |s| s.width = value.clamp(0.5, 12.0)));
                    }
                }/></label>
        <label class="ribbon-check" title="Draw links in the 3D view"><input type="checkbox" prop:checked=move || style().is_some_and(|s| s.show_3d)
            on:change=move |ev| { let on = event_target_checked(&ev); edit(Box::new(move |s| s.show_3d = on)); }/>"3D"</label>
    }
}

/// Link sets with their categories: show or hide each.
#[component]
fn LinkSetsPanel(state: FittingState) -> impl IntoView {
    view! {
        <div class="fitting-section">
            <div class="fitting-heading">"Link sets"</div>
            {move || state.attached().get().into_iter().next().and_then(|a| a.doc.clone().map(|doc| (a.view, doc))).map(|(view, doc)| {
                let fitting = doc.id.clone();
                doc.link_sets.iter().map(|set| {
                    let shown = model::set_visible(&view, set);
                    let mut categories: Vec<String> = set.links.iter().map(|l| l.category.clone()).collect();
                    categories.sort();
                    categories.dedup();
                    let (f1, s1) = (fitting.clone(), set.id.clone());
                    let all_ids: Vec<String> = doc.link_sets.iter().map(|s| s.id.clone()).collect();
                    view! {
                        <div class="fitting-set">
                            <label class="ribbon-check">
                                <input type="checkbox" prop:checked=shown on:change=move |ev| {
                                    let on = event_target_checked(&ev);
                                    let (set, ids) = (s1.clone(), all_ids.clone());
                                    state.update_view(&f1, move |v| {
                                        if v.link_sets.is_empty() {
                                            v.link_sets = ids.iter().map(|id| newvolim_protocol::LinkSetViewState {
                                                id: id.clone(), visible: true, hidden_categories: Vec::new(), shown_categories: Vec::new() }).collect();
                                        }
                                        match v.link_sets.iter_mut().find(|s| s.id == set) {
                                            Some(s) => s.visible = on,
                                            None => v.link_sets.push(newvolim_protocol::LinkSetViewState {
                                                id: set.clone(), visible: on, hidden_categories: Vec::new(), shown_categories: Vec::new() }),
                                        }
                                    });
                                }/>
                                {if set.label.is_empty() { set.id.clone() } else { set.label.clone() }}
                                <small>{format!(" {}", set.links.len())}</small>
                            </label>
                            {categories.into_iter().map(|category| {
                                let on = model::category_visible(&view, set, &category);
                                let rgb = model::category_rgb(set, &category);
                                let count = set.links.iter().filter(|l| l.category == category).count();
                                let (f2, s2, c2) = (fitting.clone(), set.id.clone(), category.clone());
                                view! {
                                    <label class="ribbon-check fitting-category">
                                        <input type="checkbox" prop:checked=on on:change=move |ev| {
                                            let on = event_target_checked(&ev);
                                            let (set, category) = (s2.clone(), c2.clone());
                                            state.update_view(&f2, move |v| {
                                                let slot = match v.link_sets.iter().position(|s| s.id == set) {
                                                    Some(i) => &mut v.link_sets[i],
                                                    None => {
                                                        v.link_sets.push(newvolim_protocol::LinkSetViewState {
                                                            id: set.clone(), visible: true, hidden_categories: Vec::new(), shown_categories: Vec::new() });
                                                        v.link_sets.last_mut().expect("pushed")
                                                    }
                                                };
                                                slot.hidden_categories.retain(|c| *c != category);
                                                slot.shown_categories.retain(|c| *c != category);
                                                if on { slot.shown_categories.push(category) } else { slot.hidden_categories.push(category) }
                                            });
                                        }/>
                                        <span class="fitting-swatch" style=format!("background:rgb({},{},{})", rgb[0], rgb[1], rgb[2])></span>
                                        {if category.is_empty() { "(none)".to_owned() } else { category.clone() }}
                                        <small>{format!(" {count}")}</small>
                                    </label>
                                }
                            }).collect_view()}
                        </div>
                    }
                }).collect_view()
            })}
        </div>
    }
}

/// The selected link: id (copyable), score, category, live length, endpoints and metadata.
#[component]
fn SelectedLinkPanel(state: FittingState) -> impl IntoView {
    let session = expect_context::<Session>();
    let details = move || {
        let selected = state.selected().get()?;
        let _ = state.worlds.get();
        let layers = session.resources.workspace().layers.get();
        let (doc, s, l) = state.resolve(&selected)?;
        let set = &doc.link_sets[s];
        let link = set.links[l].clone();
        let f = state.attached().with_untracked(|a| a.iter().position(|a| a.view.id == doc.id))?;
        let world = state.worlds.with_untracked(|w| w.get(f)?.get(s)?.get(l).copied().flatten());
        let resolved = model::resolve_members(&doc, &layers);
        // Piece name (the member's label, else its layer's name, else its short id) and the endpoint's
        // position in that piece's own frame, rounded.
        let end = |end: &newvolim_fitting::Endpoint| {
            let index = doc.members.iter().position(|m| m.id == end.member);
            let member = index.map(|i| &doc.members[i]);
            let layer = index.and_then(|i| resolved[i]).map(|i| &layers[i]);
            let name = member
                .and_then(|m| m.label.clone())
                .or_else(|| layer.map(|l| l.name.clone()).filter(|n| !n.trim().is_empty()))
                .unwrap_or_else(|| end.member.clone());
            let position = match (set.frame, layer) {
                (newvolim_fitting::LinkFrame::Physical, _) => format_position(session, end.point),
                (newvolim_fitting::LinkFrame::Voxel, Some(layer)) => {
                    let t = layer.source_transform;
                    format_position(session, std::array::from_fn(|d| t.translation[d] + end.point[d] * t.scale[d]))
                }
                (newvolim_fitting::LinkFrame::Voxel, None) => {
                    format!("voxel {:.0}, {:.0}, {:.0}", end.point[0], end.point[1], end.point[2])
                }
            };
            (name, position)
        };
        let (a, b) = (end(&link.a), end(&link.b));
        let set_name = if set.label.is_empty() { set.id.clone() } else { set.label.clone() };
        let category = set
            .categories
            .iter()
            .find(|c| c.id == link.category)
            .and_then(|c| c.label.clone())
            .unwrap_or_else(|| link.category.clone());
        Some((selected, set_name, set.score_label.clone(), category, link, world, a, b))
    };
    view! {
        <div class="fitting-section fitting-selected">
            <div class="fitting-heading">"Selected link"</div>
            {move || match details() {
                None => view! { <span class="hint">"Click a link in a 2D or 3D view."</span> }.into_any(),
                Some((reference, set_name, score_label, category, link, world, a, b)) => {
                    let copy_id = link.id.clone();
                    let details_text = serde_json::to_string_pretty(&link).unwrap_or_default();
                    let jump = reference.clone();
                    let (rows, omitted) = metadata_rows(&link.metadata);
                    view! {
                        <div class="fitting-link-id">
                            <strong>{link.id.clone()}</strong>
                            <button class="plain-button" title="Copy the link id" on:click=move |_| {
                                let text = copy_id.clone();
                                leptos::task::spawn_local(async move {
                                    let _ = crate::app::services::browser_clipboard::write_browser_clipboard(&text).await;
                                });
                            }>"Copy id"</button>
                            <button class="plain-button" title="Centre the views on this link" on:click=move |_| state.jump_to(&jump)>"Go to"</button>
                            <button class="plain-button" title="Clear the selection" on:click=move |_| state.select(None)>"✕"</button>
                        </div>
                        <table class="fitting-props">
                            <tr><th>"Set"</th><td>{set_name}</td></tr>
                            {(!category.is_empty()).then(|| view! { <tr><th>"Category"</th><td>{category.clone()}</td></tr> })}
                            {link.score.map(|score| view! {
                                <tr><th>{score_label.clone().unwrap_or_else(|| "Score".into())}</th><td>{format_number(score)}</td></tr>
                            })}
                            <tr><th>"Length"</th><td>{world.map(|w| format_length(session, w.length)).unwrap_or_else(|| "a piece is hidden".into())}</td></tr>
                            <tr><th>"From"</th><td>{format!("{} · {}", a.0, a.1)}</td></tr>
                            <tr><th>"To"</th><td>{format!("{} · {}", b.0, b.1)}</td></tr>
                            {rows.into_iter().map(|(key, value)| view! { <tr><th>{key}</th><td>{value}</td></tr> }).collect_view()}
                        </table>
                        {omitted.then(|| view! {
                            <button class="plain-button" title="Copy everything known about this link (for the agent conversation)" on:click=move |_| {
                                let text = details_text.clone();
                                leptos::task::spawn_local(async move {
                                    let _ = crate::app::services::browser_clipboard::write_browser_clipboard(&text).await;
                                });
                            }>"Copy details"</button>
                        })}
                    }.into_any()
                }
            }}
        </div>
    }
}

/// Shown links sorted by score or by current length; a click selects and centres on one.
#[component]
fn LinkListPanel(state: FittingState) -> impl IntoView {
    let session = expect_context::<Session>();
    let by_length = RwSignal::new(false);
    let rows = move || {
        let drawn = state.listed.get();
        let worlds = state.worlds.get();
        let attached = state.attached().get();
        let mut rows: Vec<(LinkRef, Option<f64>, f64)> = drawn
            .iter()
            .filter_map(|d| {
                let doc = attached.get(d.fitting)?.doc.clone()?;
                let set = doc.link_sets.get(d.set)?;
                let link = set.links.get(d.link)?;
                let length = worlds.get(d.fitting)?.get(d.set)?.get(d.link).copied().flatten()?.length;
                Some((LinkRef { fitting: doc.id.clone(), set: set.id.clone(), link: link.id.clone() }, link.score, length))
            })
            .collect();
        if by_length.get() {
            rows.sort_by(|a, b| b.2.total_cmp(&a.2));
        } else {
            rows.sort_by(|a, b| b.1.unwrap_or(f64::NEG_INFINITY).total_cmp(&a.1.unwrap_or(f64::NEG_INFINITY)));
        }
        let total = rows.len();
        rows.truncate(LIST_ROWS);
        (rows, total)
    };
    view! {
        <div class="fitting-section fitting-list">
            <div class="fitting-heading">"Links"
                <button class="plain-button fitting-choice" class:active=move || !by_length.get() title="Highest score first" on:click=move |_| by_length.set(false)>"by score"</button>
                <button class="plain-button fitting-choice" class:active=move || by_length.get() title="Longest first: the links the current placement fits worst" on:click=move |_| by_length.set(true)>"by length"</button>
            </div>
            <div class="fitting-rows">
                {move || {
                    let (rows, total) = rows();
                    let selected = state.selected().get();
                    view! {
                        <table class="fitting-props">
                            <tr><th>"Id"</th><th>"Score"</th><th>"Length"</th></tr>
                            {rows.into_iter().map(|(link, score, length)| {
                                let is_selected = selected.as_ref() == Some(&link);
                                let pick = link.clone();
                                view! {
                                    <tr class="fitting-row" class:selected=is_selected on:click=move |_| { state.select(Some(pick.clone())); state.jump_to(&pick); }>
                                        <td>{link.link.clone()}</td>
                                        <td>{score.map(format_number).unwrap_or_else(|| "–".into())}</td>
                                        <td>{format_length(session, length)}</td>
                                    </tr>
                                }
                            }).collect_view()}
                        </table>
                        {(total > LIST_ROWS).then(|| view! { <div class="hint">{format!("{LIST_ROWS} of {total} shown")}</div> })}
                    }
                }}
            </div>
        </div>
    }
}

/// Questions of the search the fitting belongs to, with a button per alternative that applies its arrangement.
#[component]
fn QuestionsPanel(state: FittingState) -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        {move || state.attached().get().into_iter().next().and_then(|a| a.doc).filter(|d| !d.questions.is_empty() || d.search.is_some()).map(|doc| {
            let source = doc.search.as_ref().map(|s| s.source.clone());
            let known = source.as_ref().and_then(|s| state.questions().with(|q| q.get(s).cloned())).unwrap_or_default();
            let fitting = doc.id.clone();
            let refresh = source.clone();
            view! {
                <div class="fitting-section fitting-questions">
                    <div class="fitting-heading">"Questions "
                        {source.clone().map(|s| view! { <a class="plain-button" href=format!("/?page=search&search={s}") target="_blank" title="Open the search on the Searches page">"Searches page"</a> })}
                        {refresh.map(|s| view! { <button class="plain-button" title="Reload the questions" on:click=move |_| state.load_questions(s.clone())>"↻"</button> })}
                    </div>
                    {doc.questions.iter().map(|q| {
                        let info = known.iter().find(|k| k.id == q.question);
                        let title = info.map(|i| i.title.clone()).unwrap_or_else(|| q.question.clone());
                        let status = info.map(|i| i.status.label().to_owned()).unwrap_or_default();
                        let whole = q.arrangement.clone().map(|arrangement| {
                            let fitting = fitting.clone();
                            view! { <button class="plain-button" disabled=move || session.readonly() title="Show the situation of this question"
                                on:click=move |_| state.apply_arrangement(&fitting, &arrangement)>"Show"</button> }
                        });
                        view! {
                            <div class="fitting-question">
                                <span title=q.question.clone()>{format!("{}: {title}", q.question)}</span>
                                <small>{format!(" {status}")}</small>
                                {whole}
                                {q.alternatives.iter().map(|alt| {
                                    let label = info.and_then(|i| i.alternatives.iter().find(|a| a.id == alt.alternative)).map(|a| a.label.clone()).unwrap_or_else(|| alt.alternative.clone());
                                    let (fitting, arrangement) = (fitting.clone(), alt.arrangement.clone());
                                    view! { <button class="plain-button" disabled=move || session.readonly() title="Place the images as in this alternative"
                                        on:click=move |_| state.apply_arrangement(&fitting, &arrangement)>{label}</button> }
                                }).collect_view()}
                            </div>
                        }
                    }).collect_view()}
                </div>
            }
        })}
    }
}

/// Every arrangement that is not a main button, in a searchable list grouped by question, then saved and evaluated
/// ones (newest first), then the rest. The button shows the active arrangement when it is one of these.
#[component]
fn ArrangementPicker(state: FittingState) -> impl IntoView {
    let session = expect_context::<Session>();
    let open = RwSignal::new(None::<[f64; 2]>);
    let filter = RwSignal::new(String::new());
    let doc = Memo::new(move |_| state.attached().with(|a| a.first().and_then(|a| a.doc.clone().map(|d| (a.view.active_arrangement.clone(), d)))));
    let titles = move || {
        let source = doc.with(|d| d.as_ref().and_then(|(_, d)| d.search.as_ref().map(|s| s.source.clone())));
        source
            .and_then(|source| state.questions().with(|q| q.get(&source).cloned()))
            .unwrap_or_default()
            .into_iter()
            .map(|q| (q.id, q.title))
            .collect::<std::collections::HashMap<_, _>>()
    };
    let active_other = move || {
        doc.with(|d| {
            let (active, doc) = d.as_ref()?;
            let active = active.as_deref()?;
            if model::main_arrangements(doc).iter().any(|a| a.id == active) {
                return None;
            }
            doc.arrangements.iter().find(|a| a.id == active).map(|a| if a.label.is_empty() { a.id.clone() } else { a.label.clone() })
        })
    };
    let count = move || doc.with(|d| d.as_ref().map_or(0, |(_, d)| d.arrangements.len() - model::main_arrangements(d).len()));
    // Close on Escape and on a click outside the list.
    let close_handles = [
        window_event_listener(leptos::ev::keydown, move |ev| {
            if ev.key() == "Escape" && open.get_untracked().is_some() {
                open.set(None);
            }
        }),
        window_event_listener(leptos::ev::pointerdown, move |ev| {
            if open.get_untracked().is_none() {
                return;
            }
            let inside = ev
                .target()
                .and_then(|t| wasm_bindgen::JsCast::dyn_into::<web_sys::Element>(t).ok())
                .and_then(|e| e.closest(".fitting-picker, .fitting-picker-toggle").ok().flatten())
                .is_some();
            if !inside {
                open.set(None);
            }
        }),
    ];
    on_cleanup(move || {
        for handle in close_handles {
            handle.remove();
        }
    });
    view! {
        <button class="plain-button fitting-picker-toggle" class:active=move || active_other().is_some()
            title=move || active_other().map_or_else(|| "All arrangements: question alternatives, saved and evaluated ones".to_owned(), |l| format!("Showing \"{l}\"; click for all arrangements"))
            disabled=move || count() == 0
            on:click=move |ev| {
                if open.get_untracked().is_some() {
                    open.set(None);
                    return;
                }
                let rect = event_target::<web_sys::Element>(&ev).get_bounding_client_rect();
                open.set(Some([rect.left(), rect.bottom() + 4.0]));
            }>
            {move || match active_other() {
                Some(label) => format!("{label} ▾"),
                None => format!("More ({}) ▾", count()),
            }}
        </button>
        {move || open.get().map(|[left, top]| {
            let groups = doc.with(|d| d.as_ref().map(|(_, d)| model::arrangement_groups(d, &titles(), &filter.get())).unwrap_or_default());
            let (active, fitting) = doc.with(|d| d.as_ref().map(|(a, d)| (a.clone(), d.id.clone()))).unwrap_or((None, String::new()));
            let shown: usize = groups.iter().map(|g| g.entries.len()).sum();
            view! {
                <div class="fitting-picker" style=format!("left:{:.0}px;top:{top:.0}px", left.min(f64::from(web_sys::window().and_then(|w| w.inner_width().ok()).and_then(|v| v.as_f64()).unwrap_or(1600.0) as f64) - 760.0).max(8.0))>
                    <div class="fitting-picker-head">
                        <input type="search" placeholder="Search arrangements" aria-label="Search arrangements" autofocus
                            prop:value=move || filter.get() on:input=move |ev| filter.set(event_target_value(&ev))/>
                        <span class="hint">{format!("{shown} shown")}</span>
                    </div>
                    <div class="fitting-picker-groups">
                        {groups.into_iter().map(|group| {
                            let fitting = fitting.clone();
                            let active = active.clone();
                            view! {
                                <section class="fitting-picker-group">
                                    <h4 title=group.title.clone()>{group.title.clone()}</h4>
                                    {group.entries.into_iter().map(|entry| {
                                        let (fitting, id) = (fitting.clone(), entry.id.clone());
                                        let is_active = active.as_deref() == Some(entry.id.as_str());
                                        view! {
                                            <button class="fitting-picker-entry" class:active=is_active title=entry.label.clone()
                                                disabled=move || session.readonly()
                                                on:click=move |_| { state.apply_arrangement(&fitting, &id); open.set(None); }>
                                                {entry.label.clone()}
                                                {entry.detail.clone().map(|d| view! { <small>{format!(" · {d}")}</small> })}
                                            </button>
                                        }
                                    }).collect_view()}
                                </section>
                            }
                        }).collect_view()}
                    </div>
                </div>
            }
        })}
    }
}
