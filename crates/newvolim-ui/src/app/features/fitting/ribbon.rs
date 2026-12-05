//! The Fitting ribbon tab: attach a fitting, apply and save arrangements, lay layers out, show and style link sets,
//! inspect the selected link and the open questions of the search behind the fitting.

use crate::app::features::fitting::{Attached, FittingState};
use crate::fitting_model as model;
use crate::app::application::session::Session;
use crate::app::view::ribbon::RibbonGroup;
use leptos::prelude::*;
use model::LinkRef;
use newvolim_fitting::Author;
use newvolim_protocol::LinkEncoding;

const LIST_ROWS: usize = 200;

fn encoding_label(e: LinkEncoding) -> &'static str {
    match e {
        LinkEncoding::Category => "Category",
        LinkEncoding::Score => "Score",
        LinkEncoding::Length => "Length",
        LinkEncoding::Set => "Set",
        LinkEncoding::None => "Same",
    }
}

fn format_point(p: [f64; 3]) -> String {
    format!("{:.1}, {:.1}, {:.1}", p[0], p[1], p[2])
}

#[component]
pub(in crate::app) fn FittingTab() -> impl IntoView {
    let session = expect_context::<Session>();
    let Some(state) = FittingState::get() else {
        return view! { <span class="capability-unavailable">"Fitting is unavailable"</span> }.into_any();
    };
    state.refresh_available();
    let panel = RwSignal::new(true);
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
                            view! { <button class="plain-button" title=format!("Attach fitting {} (revision {})", f.id, f.revision)
                                on:click=move |_| state.attach(&id, None)>{title}</button> }
                        }).collect_view()}
                        <button class="plain-button" title="Look for fittings again" on:click=move |_| state.refresh_available()>"↻"</button>
                    }.into_any(),
                    Some(Attached { view, doc, error }) => {
                        let id = view.id.clone();
                        let reload = id.clone();
                        let title = doc.as_ref().map(|d| if d.title.is_empty() { d.id.clone() } else { d.title.clone() }).unwrap_or_else(|| id.clone());
                        let revision = doc.as_ref().map(|d| d.revision).unwrap_or_default();
                        view! {
                            <span class="ribbon-note fitting-title" title=format!("Fitting {id}, revision {revision}")>{title}</span>
                            {error.map(|e| view! { <span class="error ribbon-note" title=e.clone()>"not loaded"</span> })}
                            <button class="plain-button" title="Load the newest revision" on:click=move |_| state.load(&reload)>"↻"</button>
                            <button class="plain-button" title="Remove the fitting from this view" on:click=move |_| state.detach(&id)>"✕"</button>
                        }.into_any()
                    }
                }}
            </RibbonGroup>
            <RibbonGroup label="Arrangements">
                {move || current.get().and_then(|c| c.doc.clone().map(|doc| (c.view.active_arrangement.clone(), doc))).map(|(active, doc)| {
                    let fitting = doc.id.clone();
                    doc.arrangements.iter().filter(|a| a.author == Author::Producer).cloned().collect::<Vec<_>>().into_iter().map(|a| {
                        let (fitting, id) = (fitting.clone(), a.id.clone());
                        let is_active = active.as_deref() == Some(a.id.as_str());
                        let label = if a.label.is_empty() { a.id.clone() } else { a.label.clone() };
                        let title = format!("Place the images as in \"{label}\"{} (Ctrl+Z undoes)", a.score.map(|s| format!(", score {s:.3}")).unwrap_or_default());
                        view! { <button class="plain-button" class:active=is_active title=title disabled=move || session.readonly()
                            on:click=move |_| state.apply_arrangement(&fitting, &id)>{label}</button> }
                    }).collect_view()
                })}
                <button class="plain-button" title="Lay all images out in rows, one row per group (the fitting's member groups, else the name without its last letters)"
                    disabled=move || session.readonly() on:click=move |_| state.lay_out(true)>"Rows"</button>
                <button class="plain-button" title="Lay all images out on a grid in name order"
                    disabled=move || session.readonly() on:click=move |_| state.lay_out(false)>"Grid"</button>
            </RibbonGroup>
            <Show when=move || current.with(|c| c.as_ref().is_some_and(|c| c.doc.is_some()))>
            <RibbonGroup label="Saved">
                {move || current.get().and_then(|c| c.doc.clone().map(|doc| (c.view.active_arrangement.clone(), doc))).map(|(active, doc)| {
                    let fitting = doc.id.clone();
                    doc.arrangements.iter().filter(|a| a.author == Author::User).rev().take(5).cloned().collect::<Vec<_>>().into_iter().map(|a| {
                        let (fitting, id) = (fitting.clone(), a.id.clone());
                        let is_active = active.as_deref() == Some(a.id.as_str());
                        let label = if a.label.is_empty() { a.id.clone() } else { a.label.clone() };
                        let title = format!("Place the images as saved in \"{label}\" ({})", a.id);
                        view! { <button class="plain-button" class:active=is_active title=title
                            disabled=move || session.readonly() on:click=move |_| state.apply_arrangement(&fitting, &id)>{label}</button> }
                    }).collect_view()
                })}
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
                <LinkStyleControls state=state/>
            </RibbonGroup>
            </Show>
            <RibbonGroup label="Details">
                <button class="plain-button" aria-expanded=move || panel.get().to_string() on:click=move |_| panel.update(|p| *p = !*p)>
                    {move || if panel.get() { "Hide details" } else { "Show details" }}</button>
                {move || state.message().get().map(|m| view! { <span class="ribbon-note" title=m.clone()>{m.clone()}</span> })}
            </RibbonGroup>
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
    let choices = move |current: Option<LinkEncoding>, options: &'static [LinkEncoding], colour: bool| {
        options
            .iter()
            .map(|&e| {
                view! { <button class="plain-button fitting-choice" class:active=current == Some(e)
                    title=if colour { format!("Colour links by {}", encoding_label(e).to_lowercase()) } else { format!("Width by {}", encoding_label(e).to_lowercase()) }
                    on:click=move |_| edit(Box::new(move |s| if colour { s.color_by = e } else { s.width_by = e }))>{encoding_label(e)}</button> }
            })
            .collect_view()
    };
    view! {
        <span class="ribbon-note">"Colour"</span>
        {move || choices(style().map(|s| s.color_by), &[LinkEncoding::Category, LinkEncoding::Score, LinkEncoding::Length, LinkEncoding::Set], true)}
        <span class="ribbon-note">"Width"</span>
        {move || choices(style().map(|s| s.width_by), &[LinkEncoding::None, LinkEncoding::Score, LinkEncoding::Length], false)}
        <label class="ribbon-number" title="Hide links whose score is below this (links without a score stay); empty shows all">"Min score"
            <input type="number" step="0.05" prop:value=move || style().and_then(|s| s.min_score).map(|v| v.to_string()).unwrap_or_default()
                on:change=move |ev| {
                    let value = event_target_value(&ev).trim().parse::<f64>().ok().filter(|v| v.is_finite());
                    edit(Box::new(move |s| s.min_score = value));
                }/></label>
        <label class="ribbon-number" title="Line width in pixels">"Width"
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
                            <label class="ribbon-check" title=format!("Link set {}", set.id)>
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
    let details = move || {
        let selected = state.selected().get()?;
        let _ = state.worlds.get();
        let (doc, s, l) = state.resolve(&selected)?;
        let set = &doc.link_sets[s];
        let link = set.links[l].clone();
        let f = state.attached().with_untracked(|a| a.iter().position(|a| a.view.id == doc.id))?;
        let world = state.worlds.with_untracked(|w| w.get(f)?.get(s)?.get(l).copied().flatten());
        let member = |id: &str| doc.member(id).map(|m| m.label.clone().unwrap_or_else(|| m.dataset_id.clone())).unwrap_or_else(|| id.to_owned());
        Some((selected, set.label.clone(), set.score_label.clone(), link.clone(), world, member(&link.a.member), member(&link.b.member)))
    };
    view! {
        <div class="fitting-section fitting-selected">
            <div class="fitting-heading">"Selected link"</div>
            {move || match details() {
                None => view! { <span class="hint">"Click a link in a 2D or 3D view."</span> }.into_any(),
                Some((reference, set_label, score_label, link, world, a_name, b_name)) => {
                    let copy_id = link.id.clone();
                    let jump = reference.clone();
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
                        {link.label.clone().map(|l| view! { <div>{l}</div> })}
                        <table class="fitting-props">
                            <tr><th>"Set"</th><td>{if set_label.is_empty() { reference.set.clone() } else { set_label }}</td></tr>
                            <tr><th>{score_label.unwrap_or_else(|| "Score".into())}</th><td>{link.score.map(|s| format!("{s:.4}")).unwrap_or_else(|| "–".into())}</td></tr>
                            <tr><th>"Category"</th><td>{link.category.clone()}</td></tr>
                            <tr><th>"Length"</th><td>{world.map(|w| format!("{:.2}", w.length)).unwrap_or_else(|| "a layer is hidden or not loaded".into())}</td></tr>
                            <tr><th>"A"</th><td>{format!("{a_name}: {}", format_point(link.a.point))}</td></tr>
                            <tr><th>"B"</th><td>{format!("{b_name}: {}", format_point(link.b.point))}</td></tr>
                        </table>
                        {(!link.metadata.is_null()).then(|| view! {
                            <pre class="fitting-metadata">{serde_json::to_string_pretty(&link.metadata).unwrap_or_default()}</pre>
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
    let by_length = RwSignal::new(false);
    let rows = move || {
        let drawn = state.drawn.get();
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
            <div class="fitting-heading">"Links "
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
                                        <td>{score.map(|s| format!("{s:.3}")).unwrap_or_else(|| "–".into())}</td>
                                        <td>{format!("{length:.1}")}</td>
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
                        let status = info.map(|i| format!("{:?}", i.status).to_lowercase()).unwrap_or_default();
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
                                    view! { <button class="plain-button" disabled=move || session.readonly() title=format!("Place the images as in alternative {} (arrangement {})", alt.alternative, alt.arrangement)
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
