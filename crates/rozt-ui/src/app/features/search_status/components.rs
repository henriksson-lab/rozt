//! Search status page: renders a generic `search-status/1` document (header, resources, metric
//! charts, evidence graph, question queue with answers, event log). Nothing here knows what the
//! search is about; labels and IDs come from the document.

use crate::app::application::search_status::SearchStatusCoordinator;
use crate::app::application::session::Session;
use crate::search_status_model::{
    dash_for_kind, edge_width, format_age, format_duration, format_number, freshness, layout_graph,
    sparkline, split_args, view_href, Freshness, NODE_RADIUS,
};
use crate::workspace_route::WorkspaceRoute;
use leptos::prelude::*;
use rozt_search_status::api::{
    AnswerAction, AnswerRequest, SnapshotResponse, SubmittedDecision,
};
use rozt_search_status::{ElementState, Question, QuestionStatus, RunState, StatusDoc};

fn state_class(s: ElementState) -> &'static str {
    s.slug()
}

fn run_state_class(s: RunState) -> &'static str {
    match s {
        RunState::Starting | RunState::Running => "running",
        RunState::IdleWaitingForInput => "waiting",
        RunState::Finished => "finished",
        RunState::Parked => "parked",
        RunState::Failed => "failed",
    }
}

/// Selection state of the graph view, shared with the question cards (subjects select graph
/// elements). Private fields: only this page reads and writes it.
#[derive(Clone, Copy)]
struct GraphFocus {
    selection: RwSignal<Option<GraphSelection>>,
    state: RwSignal<Option<ElementState>>,
}

/// Which graph element is selected in the graph view.
#[derive(Clone, Copy, Debug, PartialEq)]
enum GraphSelection {
    Node(usize),
    Edge(usize),
}

/// A question subject (`kind:id`) refers to a graph element when its id part equals the element id.
fn subject_matches(subject: &str, element_id: &str) -> bool {
    subject == element_id
        || subject
            .split_once(':')
            .is_some_and(|(_, id)| id == element_id)
}

fn find_subject(doc: &StatusDoc, subject: &str) -> Option<GraphSelection> {
    doc.graph
        .edges
        .iter()
        .position(|e| subject_matches(subject, &e.id))
        .map(GraphSelection::Edge)
        .or_else(|| {
            doc.graph
                .nodes
                .iter()
                .position(|n| subject_matches(subject, &n.id))
                .map(GraphSelection::Node)
        })
}

#[component]
pub(in crate::app) fn SearchStatusPage() -> impl IntoView {
    let session = expect_context::<Session>();
    let coordinator = SearchStatusCoordinator::new(session.identity.origin().get_untracked());
    let initial = WorkspaceRoute::parse(&window().location().search().unwrap_or_default());
    coordinator.start(initial.search, initial.search_run);
    on_cleanup(move || coordinator.stop());
    let graph = GraphFocus {
        selection: RwSignal::new(None),
        state: RwSignal::new(None),
    };
    let graph_selection = graph.selection;
    let state_focus = graph.state;

    view! {
        <div class="search-page">
            <aside class="search-sources">
                <h2>"Searches"</h2>
                <Show when=move || coordinator.sources_loaded.get() && coordinator.sources.get().is_empty()>
                    <p class="hint">"No search is registered. A search catalog is added with the server option --search-status ID=DIR."</p>
                </Show>
                <For
                    each=move || coordinator.sources.get()
                    key=|s| (s.id.clone(), s.updated.map(f64::to_bits), s.open_questions, s.state.map(|x| x as u8))
                    children=move |s| {
                        let id = s.id.clone();
                        let select_id = id.clone();
                        let state = s.state;
                        view! {
                            <button class="search-source" class:active=move || coordinator.selected.get().as_deref() == Some(id.as_str())
                                on:click=move |_| { graph_selection.set(None); state_focus.set(None); coordinator.select(select_id.clone()); }>
                                <span class="search-source-title">{s.title.clone().unwrap_or_else(|| s.label.clone())}</span>
                                <span class="hint">{s.subject.clone().unwrap_or_default()}{format!(" · {}", s.label)}</span>
                                <span class="search-source-meta">
                                    {state.map(|st| view! { <span class=format!("search-run-state {}", run_state_class(st))>{st.label()}</span> })}
                                    {(s.open_questions > 0).then(|| format!(" {} open questions", s.open_questions))}
                                    {(!s.has_status && s.error.is_none()).then_some(" no status yet")}
                                </span>
                                {s.error.clone().map(|e| view! { <span class="error">{e}</span> })}
                            </button>
                        }
                    }
                />
            </aside>
            <main class="search-main">
                {move || coordinator.error.get().map(|e| view! { <div class="search-banner error">{e}</div> })}
                {move || coordinator.notice.get().map(|n| view! {
                    <div class="search-banner notice">{n}<button class="plain-button" on:click=move |_| coordinator.notice.set(None)>"Dismiss"</button></div>
                })}
                {move || match coordinator.snapshot.get() {
                    None => view! { <p class="hint search-empty">{move || if coordinator.selected.get().is_some() { "Loading…" } else { "Select a search on the left." }}</p> }.into_any(),
                    Some(snapshot) => view! {
                        <StatusHeader coordinator=coordinator snapshot=snapshot.clone()/>
                        <ResourcesBlock snapshot=snapshot.clone()/>
                        <MetricsBlock snapshot=snapshot.clone()/>
                        <GraphBlock snapshot=snapshot.clone() graph=graph/>
                    }.into_any(),
                }}
                <QuestionsBlock coordinator=coordinator readonly=session.readonly() graph=graph/>
                <EventsBlock coordinator=coordinator/>
            </main>
        </div>
    }
}

#[component]
fn StatusHeader(coordinator: SearchStatusCoordinator, snapshot: SnapshotResponse) -> impl IntoView {
    let session = expect_context::<Session>();
    let h = snapshot.doc.header.clone();
    let now = snapshot.server_time;
    let fresh = freshness(h.state, h.updated, now);
    let past_run = coordinator.run.get_untracked();
    let freshness_text = match fresh {
        Freshness::Live => format!("live · updated {}", format_age(now - h.updated)),
        Freshness::Silent { seconds } => format!(
            "no update for {} — the search may have stopped without saying so",
            format_duration(seconds)
        ),
        Freshness::Stopped => format!("last known state · updated {}", format_age(now - h.updated)),
    };
    let history = h.history.clone();
    let newest_run = history.last().map(|r| r.run_id.clone());
    let args = RwSignal::new(String::new());
    let can_start = move || {
        coordinator.search_job_available.get()
            && !session.readonly()
            && !coordinator.busy.get()
            && !coordinator.jobs.get().iter().any(|j| !j.state.terminal())
    };
    view! {
        <section class="search-header">
            <div class="search-title-row">
                <h1>{h.title.clone()}</h1>
                <span class=format!("search-run-state {}", run_state_class(h.state))>{h.state.label()}</span>
            </div>
            <div class="hint">{format!("{} · run {} · started {}", h.subject, h.run_id, format_age(now - h.started))}</div>
            <div class=format!("search-freshness {}", match fresh { Freshness::Live => "live", Freshness::Silent { .. } => "silent", Freshness::Stopped => "stopped" })>{freshness_text}</div>
            {(!h.stop_reason.is_empty()).then(|| view! { <div class="search-stop-reason">{format!("Stopped because: {}", h.stop_reason)}</div> })}
            {snapshot.doc.best.clone().map(|b| view! {
                <div class="search-best">{format!("Current best: {}{}", b.label, b.score.map(|s| format!(" · score {}", format_number(s))).unwrap_or_default())}
                    {b.view.as_deref().and_then(view_href).map(|href| view! { " " <a class="accent-button" href=href target="_blank">"Open in 3D"</a> })}
                </div>
            })}
            {past_run.clone().map(|run| view! {
                <div class="search-banner notice">{format!("Showing run {run} in read-only mode. ")}
                    <button class="plain-button" on:click=move |_| coordinator.view_run(None)>"Show the newest"</button></div>
            })}
            <div class="search-history">
                <span class="hint">"Runs: "</span>
                {history.into_iter().rev().map(|r| {
                    let id = r.run_id.clone();
                    let is_newest = newest_run.as_deref() == Some(id.as_str());
                    let shown = match &past_run { Some(p) => *p == id, None => is_newest };
                    let target = (!is_newest).then(|| id.clone());
                    let duration = r.ended.map(|e| format_duration(e - r.started)).unwrap_or_else(|| "open".into());
                    view! {
                        <button class="search-run-chip" class:active=shown title=r.stop_reason.clone()
                            on:click=move |_| coordinator.view_run(target.clone())>
                            <span class=format!("search-dot {}", run_state_class(r.state))></span>
                            {format!("{} · {} · {}", r.run_id, r.state.label(), duration)}
                        </button>
                    }
                }).collect_view()}
            </div>
            <div class="search-run-controls">
                {move || coordinator.jobs.get().first().cloned().map(|j| view! {
                    <span class="hint">"Latest job: "
                        <a href=format!("/?page=jobs&job={}", j.id)>{j.id.clone()}</a>
                        {format!(" · {:?} · by {}", j.state, j.submitter)}
                    </span>
                })}
                <Show when=move || coordinator.search_job_available.get()>
                    <details class="search-start">
                        <summary>"Start a run"</summary>
                        <p class="hint">"Runs the configured search on this catalog. It reuses everything already computed, settles what it can and stops; open questions stay here."</p>
                        <label>"Extra arguments "
                            <input type="text" placeholder="optional" prop:value=move || args.get() on:input=move |ev| args.set(event_target_value(&ev))/>
                        </label>
                        <button class="accent-button" disabled=move || !can_start()
                            on:click=move |_| coordinator.start_run(split_args(&args.get_untracked()))>"Start"</button>
                        <Show when=move || coordinator.jobs.get().iter().any(|j| !j.state.terminal())>
                            <span class="hint">" A run is already queued or running."</span>
                        </Show>
                    </details>
                </Show>
            </div>
        </section>
    }
}

#[component]
fn ResourcesBlock(snapshot: SnapshotResponse) -> impl IntoView {
    let r = snapshot.doc.resources.clone();
    let t = r.tasks.clone();
    let budget = r
        .budget_s
        .map(|b| (r.compute_s / b.max(1e-9)).clamp(0.0, 1.0));
    let cards: Vec<(&str, String, &str)> = vec![
        ("Workers", format!("{} live", r.workers_live), ""),
        (
            "Requested / queued",
            format!("{} / {}", r.workers_requested, r.workers_queued),
            "",
        ),
        ("Tasks pending", t.pending.to_string(), ""),
        ("Running (leased)", t.leased.to_string(), ""),
        ("Done", t.done.to_string(), ""),
        (
            "Failed",
            t.failed.to_string(),
            if t.failed > 0 { "warn" } else { "" },
        ),
        ("Reissued", t.reissued.to_string(), ""),
        (
            "From cache",
            format!("{} · {:.0} %", t.cached, 100.0 * r.cache_hit_rate),
            "",
        ),
        ("Compute", format_duration(r.compute_s), ""),
    ];
    view! {
        <section class="search-block">
            <h2>"Resources"</h2>
            <div class="search-cards">
                {cards.into_iter().map(|(label, value, class)| view! {
                    <div class=format!("search-card {class}")><span class="hint">{label}</span><b>{value}</b></div>
                }).collect_view()}
                {budget.map(|f| view! {
                    <div class="search-card"><span class="hint">"Budget used"</span><b>{format!("{:.0} %", 100.0 * f)}</b>
                        <div class="search-meter"><div style:width=format!("{:.1}%", 100.0 * f)></div></div></div>
                })}
            </div>
        </section>
    }
}

#[component]
fn MetricsBlock(snapshot: SnapshotResponse) -> impl IntoView {
    let metrics = snapshot.doc.metrics.clone();
    (!metrics.is_empty()).then(|| {
        view! {
            <section class="search-block">
                <h2>"Over time"</h2>
                <div class="search-cards metrics">
                    {metrics.into_iter().map(|m| {
                        let (w, h) = (200.0, 44.0);
                        let (points, lo, hi) = sparkline(&m.points, w, h);
                        let last = m.points.last().map(|p| p.1);
                        let title = format!("{} points, range {} – {}", m.points.len(), format_number(lo), format_number(hi));
                        view! {
                            <div class="search-card metric" title=title>
                                <span class="hint">{m.label.clone()}{(!m.unit.is_empty()).then(|| format!(" ({})", m.unit))}</span>
                                <b>{last.map(format_number).unwrap_or_else(|| "–".into())}</b>
                                <svg viewBox=format!("-2 -2 {} {}", w + 4.0, h + 4.0) preserveAspectRatio="none" class="search-spark">
                                    <polyline points=points fill="none" stroke="currentColor" stroke-width="1.5" vector-effect="non-scaling-stroke"/>
                                </svg>
                            </div>
                        }
                    }).collect_view()}
                </div>
            </section>
        }
    })
}

#[component]
fn GraphBlock(snapshot: SnapshotResponse, graph: GraphFocus) -> impl IntoView {
    let selection = graph.selection;
    let focus = graph.state;
    let doc = StoredValue::new(snapshot.doc.clone());
    let graph = snapshot.doc.graph.clone();
    if graph.nodes.is_empty() {
        return ().into_any();
    }
    let layout = layout_graph(&graph);
    let kinds = layout.kinds.clone();
    let mut counts: Vec<(ElementState, usize)> = ElementState::ALL
        .iter()
        .map(|s| {
            (
                *s,
                graph.nodes.iter().filter(|n| n.state == *s).count()
                    + graph.edges.iter().filter(|e| e.state == *s).count(),
            )
        })
        .filter(|(_, c)| *c > 0)
        .collect();
    counts.sort_by_key(|(s, _)| ElementState::ALL.iter().position(|x| x == s));
    // Elements touching the selection stay bright; a state filter dims other states.
    let edge_ends: Vec<(usize, usize)> = graph
        .edges
        .iter()
        .map(|e| {
            let i = |id: &str| {
                graph
                    .nodes
                    .iter()
                    .position(|n| n.id == id)
                    .unwrap_or(usize::MAX)
            };
            (i(&e.a), i(&e.b))
        })
        .collect();
    let edge_ends = StoredValue::new(edge_ends);
    let edge_dim = move |index: usize, state: ElementState| {
        if focus.get().is_some_and(|f| f != state) {
            return true;
        }
        match selection.get() {
            Some(GraphSelection::Edge(i)) => i != index,
            Some(GraphSelection::Node(n)) => {
                edge_ends.with_value(|ends| ends[index].0 != n && ends[index].1 != n)
            }
            None => false,
        }
    };
    let node_dim = move |index: usize, state: ElementState| {
        if focus.get().is_some_and(|f| f != state) {
            return true;
        }
        match selection.get() {
            Some(GraphSelection::Node(n)) => {
                n != index
                    && !edge_ends.with_value(|ends| {
                        ends.iter()
                            .any(|&(a, b)| (a == n && b == index) || (b == n && a == index))
                    })
            }
            Some(GraphSelection::Edge(i)) => {
                edge_ends.with_value(|ends| ends[i].0 != index && ends[i].1 != index)
            }
            None => false,
        }
    };
    let width = layout.width;
    let height = layout.height;
    view! {
        <section class="search-block">
            <h2>"Evidence graph"</h2>
            <div class="search-legend">
                {counts.into_iter().map(|(s, c)| view! {
                    <button class="search-legend-item" class:active=move || focus.get() == Some(s)
                        title="Show only this state"
                        on:click=move |_| focus.update(|f| *f = if *f == Some(s) { None } else { Some(s) })>
                        <span class=format!("search-dot {}", state_class(s))></span>{format!("{} ({c})", s.label())}
                    </button>
                }).collect_view()}
                {(kinds.len() > 1).then(|| kinds.iter().map(|k| {
                    let dash = dash_for_kind(&kinds, k);
                    view! { <span class="search-legend-kind"><svg width="26" height="8"><line x1="1" y1="4" x2="25" y2="4" stroke="currentColor" stroke-width="2" stroke-dasharray=dash/></svg>{k.clone()}</span> }
                }).collect_view())}
            </div>
            <div class="search-graph-layout">
                <div class="search-graph-wrap">
                    <svg class="search-graph" viewBox=format!("0 0 {width:.0} {height:.0}") style:min-width=format!("{:.0}px", width.min(1400.0))
                        on:click=move |_| selection.set(None)>
                        {layout.groups.iter().map(|g| view! {
                            <text class="search-group-label" x=format!("{:.1}", g.x) y="12" text-anchor="middle">{g.label.clone()}</text>
                        }).collect_view()}
                        {layout.edges.iter().map(|le| {
                            let e = graph.edges[le.index].clone();
                            let index = le.index;
                            let state = e.state;
                            let title = format!("{} ({}) · {}{}", e.id, e.kind, e.state.label(),
                                e.confidence.map(|c| format!(" · confidence {c:.2}")).unwrap_or_default());
                            view! {
                                <g class="search-edge" class:dim=move || edge_dim(index, state) class:selected=move || selection.get() == Some(GraphSelection::Edge(index))
                                    on:click=move |ev| { ev.stop_propagation(); selection.set(Some(GraphSelection::Edge(index))); }>
                                    <path class="hit" d=le.path.clone()/>
                                    <path class=format!("line {}", state_class(state)) d=le.path.clone()
                                        stroke-width=format!("{:.1}", edge_width(e.confidence)) stroke-dasharray=dash_for_kind(&kinds, &e.kind)/>
                                    <title>{title}</title>
                                </g>
                            }
                        }).collect_view()}
                        {layout.nodes.iter().map(|ln| {
                            let n = graph.nodes[ln.index].clone();
                            let index = ln.index;
                            let state = n.state;
                            let title = format!("{} · {}{}", n.label, n.state.label(), n.confidence.map(|c| format!(" · confidence {c:.2}")).unwrap_or_default());
                            view! {
                                <g class="search-node" class:dim=move || node_dim(index, state) class:selected=move || selection.get() == Some(GraphSelection::Node(index))
                                    on:click=move |ev| { ev.stop_propagation(); selection.set(Some(GraphSelection::Node(index))); }>
                                    <circle cx=format!("{:.1}", ln.x) cy=format!("{:.1}", ln.y) r=NODE_RADIUS class=state_class(state)/>
                                    <text x=format!("{:.1}", ln.x) y=format!("{:.1}", ln.y + 3.5) text-anchor="middle">{n.label.clone()}</text>
                                    <title>{title}</title>
                                </g>
                            }
                        }).collect_view()}
                    </svg>
                </div>
                <div class="search-graph-detail">
                    {move || match selection.get() {
                        None => view! { <p class="hint">"Select a node or a link in the graph to see its details. Select a state above to show only that state."</p> }.into_any(),
                        Some(sel) => doc.with_value(|doc| element_detail(doc, sel, selection)).into_any(),
                    }}
                </div>
            </div>
        </section>
    }
    .into_any()
}

fn attrs_view(attrs: &std::collections::BTreeMap<String, serde_json::Value>) -> impl IntoView {
    (!attrs.is_empty()).then(|| view! {
        <dl class="search-attrs">
            {attrs.iter().map(|(k, v)| view! { <dt>{k.clone()}</dt><dd>{match v { serde_json::Value::String(s) => s.clone(), other => other.to_string() }}</dd> }).collect_view()}
        </dl>
    })
}

fn element_detail(
    doc: &StatusDoc,
    sel: GraphSelection,
    selection: RwSignal<Option<GraphSelection>>,
) -> AnyView {
    let questions = |id: &str| -> Vec<String> {
        doc.questions
            .iter()
            .filter(|q| q.subjects.iter().any(|s| subject_matches(s, id)))
            .map(|q| format!("{} ({})", q.title, q.status.label()))
            .collect()
    };
    match sel {
        GraphSelection::Node(i) => {
            let Some(n) = doc.graph.nodes.get(i) else {
                return ().into_any();
            };
            let links: Vec<(usize, String)> = doc
                .graph
                .edges
                .iter()
                .enumerate()
                .filter(|(_, e)| e.a == n.id || e.b == n.id)
                .map(|(j, e)| {
                    (
                        j,
                        format!(
                            "{} · {}{}",
                            e.id,
                            e.state.label(),
                            e.confidence
                                .map(|c| format!(" · {c:.2}"))
                                .unwrap_or_default()
                        ),
                    )
                })
                .collect();
            let qs = questions(&n.id);
            view! {
                <h3>{n.label.clone()}</h3>
                <div><span class=format!("search-dot {}", state_class(n.state))></span>{n.state.label()}
                    {n.confidence.map(|c| format!(" · confidence {c:.2}"))}{n.group.clone().map(|g| format!(" · {g}"))}</div>
                {attrs_view(&n.attrs)}
                <h4>{format!("Links ({})", links.len())}</h4>
                <ul class="search-detail-list">
                    {links.into_iter().map(|(j, text)| view! { <li><button class="link-button" on:click=move |_| selection.set(Some(GraphSelection::Edge(j)))>{text}</button></li> }).collect_view()}
                </ul>
                {(!qs.is_empty()).then(|| view! { <h4>"Questions"</h4><ul class="search-detail-list">{qs.into_iter().map(|q| view! { <li>{q}</li> }).collect_view()}</ul> })}
            }
            .into_any()
        }
        GraphSelection::Edge(i) => {
            let Some(e) = doc.graph.edges.get(i) else {
                return ().into_any();
            };
            let ends: Vec<(usize, String)> = [e.a.clone(), e.b.clone()]
                .into_iter()
                .filter_map(|id| {
                    doc.graph
                        .nodes
                        .iter()
                        .position(|n| n.id == id)
                        .map(|j| (j, doc.graph.nodes[j].label.clone()))
                })
                .collect();
            let qs = questions(&e.id);
            view! {
                <h3>{format!("{} ({})", e.id, e.kind)}</h3>
                <div><span class=format!("search-dot {}", state_class(e.state))></span>{e.state.label()}
                    {e.confidence.map(|c| format!(" · confidence {c:.2}"))}</div>
                {(!e.label.is_empty()).then(|| view! { <div class="hint">{e.label.clone()}</div> })}
                {attrs_view(&e.attrs)}
                <div class="search-detail-ends">"Between "
                    {ends.into_iter().map(|(j, label)| view! { <button class="link-button" on:click=move |_| selection.set(Some(GraphSelection::Node(j)))>{label}</button>" " }).collect_view()}
                </div>
                {(!qs.is_empty()).then(|| view! { <h4>"Questions"</h4><ul class="search-detail-list">{qs.into_iter().map(|q| view! { <li>{q}</li> }).collect_view()}</ul> })}
            }
            .into_any()
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum QuestionFilter {
    Open,
    All,
}

#[component]
fn QuestionsBlock(
    coordinator: SearchStatusCoordinator,
    readonly: bool,
    graph: GraphFocus,
) -> impl IntoView {
    let filter = RwSignal::new(QuestionFilter::Open);
    let questions = move || {
        let queue = coordinator.questions.get()?;
        let shown: Vec<Question> = queue
            .questions
            .iter()
            .filter(|q| {
                filter.get() == QuestionFilter::All
                    || matches!(q.status, QuestionStatus::Open | QuestionStatus::Parked)
            })
            .cloned()
            .collect();
        Some((queue, shown))
    };
    view! {
        <section class="search-block">
            <div class="search-section-head">
                <h2>{move || {
                    let open = coordinator.questions.get().map(|q| q.questions.iter().filter(|q| q.status == QuestionStatus::Open).count()).unwrap_or(0);
                    format!("Questions ({open} open)")
                }}</h2>
                <div class="search-segmented">
                    <button class:active=move || filter.get() == QuestionFilter::Open on:click=move |_| filter.set(QuestionFilter::Open)>"Open"</button>
                    <button class:active=move || filter.get() == QuestionFilter::All on:click=move |_| filter.set(QuestionFilter::All)>"All"</button>
                </div>
            </div>
            {readonly.then(|| view! { <p class="hint">"Read-only account: you can follow the search but not answer."</p> })}
            {move || match questions() {
                None => view! { <p class="hint">"No questions loaded."</p> }.into_any(),
                Some((_, shown)) if shown.is_empty() => view! { <p class="hint">"Nothing to answer."</p> }.into_any(),
                Some((queue, shown)) => {
                    // Cards link to fitting arrangements; they are rebuilt only when those change.
                    coordinator.fittings.track();
                    let can_answer = queue.can_answer && !readonly && coordinator.run.get().is_none();
                    let submitted = queue.submitted.clone();
                    shown.into_iter().map(|q| {
                        let mine: Vec<SubmittedDecision> = submitted.iter().filter(|d| d.decision.answers.as_deref() == Some(q.id.as_str())).cloned().collect();
                        view! { <QuestionCard coordinator=coordinator question=q submitted=mine can_answer=can_answer graph=graph/> }
                    }).collect_view().into_any()
                }
            }}
        </section>
    }
}

#[component]
fn QuestionCard(
    coordinator: SearchStatusCoordinator,
    question: Question,
    submitted: Vec<SubmittedDecision>,
    can_answer: bool,
    graph: GraphFocus,
) -> impl IntoView {
    let selection = graph.selection;
    let note = RwSignal::new(String::new());
    let q = StoredValue::new(question.clone());
    let send = move |action: AnswerAction| {
        let request = AnswerRequest {
            question_id: q.with_value(|q| q.id.clone()),
            action,
            subject: None,
            note: note.get_untracked().trim().to_owned(),
            confidence: None,
            strength: None,
        };
        coordinator.answer(request, move || note.set(String::new()));
    };
    let disabled = move || !can_answer || coordinator.busy.get();
    let best = question
        .alternatives
        .iter()
        .filter_map(|a| a.score)
        .fold(f64::NEG_INFINITY, f64::max);
    let href = question.view.as_deref().and_then(view_href);
    let arrangement_links = coordinator
        .fittings
        .with_untracked(|f| crate::search_status_model::question_arrangement_links(f, &question.id));
    let whole_links: Vec<(String, String)> =
        arrangement_links.iter().filter(|l| l.0.is_none()).map(|l| (l.1.clone(), l.2.clone())).collect();
    let status = question.status;
    view! {
        <article class="search-question" class:closed=!matches!(status, QuestionStatus::Open | QuestionStatus::Parked)>
            <header>
                <span class="search-priority" title="Priority">{format!("{:.2}", question.priority)}</span>
                <h3>{question.title.clone()}</h3>
                <span class=format!("search-qstatus {:?}", status).to_lowercase()>{status.label()}</span>
                {href.map(|h| view! { <a class="accent-button" href=h target="_blank" title="Open the prepared view in a new tab">"Open view"</a> })}
                {whole_links.into_iter().map(|(label, h)| view! {
                    <a class="plain-button" href=h target="_blank" title=format!("Open the fitting's view with arrangement \"{label}\"")>"Show in view"</a>
                }).collect_view()}
            </header>
            <div class="search-question-subjects">
                {(!question.kind.is_empty()).then(|| view! { <span class="hint">{question.kind.clone()}" · "</span> })}
                {question.subjects.iter().map(|s| {
                    let subject = s.clone();
                    view! {
                        <button class="link-button" title="Show in the evidence graph" on:click=move |_| {
                            if let Some(snapshot) = coordinator.snapshot.get_untracked() {
                                selection.set(find_subject(&snapshot.doc, &subject));
                            }
                        }>{s.clone()}</button>
                    }
                }).collect_view()}
            </div>
            {(!question.alternatives.is_empty()).then(|| view! {
                <table class="search-alternatives">
                    <tbody>
                    {question.alternatives.iter().map(|a| {
                        let alt = a.id.clone();
                        let show = arrangement_links.iter().find(|l| l.0.as_deref() == Some(a.id.as_str())).cloned();
                        let frac = a.score.map(|s| if best > 0.0 { (s / best).clamp(0.0, 1.0) } else { 0.0 });
                        view! {
                            <tr>
                                <td>{a.label.clone()}</td>
                                <td class="search-score">{a.score.map(|s| format!("{s:.3}")).unwrap_or_else(|| "–".into())}
                                    {frac.map(|f| view! { <div class="search-meter"><div style:width=format!("{:.1}%", 100.0 * f)></div></div> })}</td>
                                <td><button class="plain-button" disabled=disabled on:click=move |_| send(AnswerAction::Pick { alternative: alt.clone() })>"Choose"</button>
                                    {show.map(|(_, label, h)| view! { <a class="plain-button" href=h target="_blank"
                                        title=format!("Open the fitting's view with arrangement \"{label}\"")>"Show"</a> })}</td>
                            </tr>
                        }
                    }).collect_view()}
                    </tbody>
                </table>
            })}
            {(!question.tried.is_empty()).then(|| view! {
                <details class="search-tried"><summary>{format!("What was tried ({})", question.tried.len())}</summary>
                    <ul>{question.tried.iter().map(|t| view! { <li>{t.clone()}</li> }).collect_view()}</ul></details>
            })}
            <div class="search-answer">
                <input type="text" placeholder="Note (optional; sent with your answer, or alone)"
                    prop:value=move || note.get() on:input=move |ev| note.set(event_target_value(&ev)) disabled=move || !can_answer/>
                <button class="plain-button" disabled=disabled title="The proposal is right" on:click=move |_| send(AnswerAction::Accept)>"Accept"</button>
                <button class="plain-button" disabled=disabled title="The proposal is wrong" on:click=move |_| send(AnswerAction::Reject)>"Reject"</button>
                <button class="plain-button" disabled=move || disabled() || note.get().trim().is_empty() title="Send the note only, as a hint"
                    on:click=move |_| send(AnswerAction::Text { text: note.get_untracked().trim().to_owned() })>"Send note"</button>
            </div>
            {(!submitted.is_empty()).then(|| view! {
                <ul class="search-submitted">
                    {submitted.into_iter().map(|d| {
                        let key = d.key.clone();
                        let what = match d.decision.kind.as_str() {
                            "pick" => format!("chose {}", d.decision.value.as_str().unwrap_or("?")),
                            "accept" => "accepted".into(),
                            "reject" => "rejected".into(),
                            "comment" => format!("noted: {}", d.decision.value.as_str().unwrap_or("")),
                            other => other.to_owned(),
                        };
                        let state = if d.withdrawn { "withdrawn" } else if d.ingested { "taken into account by the search" } else { "waiting for the search to read it" };
                        view! {
                            <li class:withdrawn=d.withdrawn>
                                {format!("{} {}{} · {}", d.decision.author, what,
                                    if d.decision.note.is_empty() || d.decision.kind == "comment" { String::new() } else { format!(" (\"{}\")", d.decision.note) }, state)}
                                {(!d.withdrawn && can_answer).then(|| view! {
                                    <button class="link-button" on:click=move |_| coordinator.withdraw(key.clone())>"Withdraw"</button>
                                })}
                            </li>
                        }
                    }).collect_view()}
                </ul>
            })}
        </article>
    }
}

#[component]
fn EventsBlock(coordinator: SearchStatusCoordinator) -> impl IntoView {
    let toggle = move |list: RwSignal<Vec<String>>, value: String| {
        list.update(|l| {
            if let Some(i) = l.iter().position(|x| *x == value) {
                l.remove(i);
            } else {
                l.push(value);
            }
        });
        coordinator.reload_events();
    };
    view! {
        <section class="search-block">
            <div class="search-section-head">
                <h2>{move || format!("Event log ({} shown of {} matching)", coordinator.events.get().len(), coordinator.events_matching.get())}</h2>
                <input type="search" placeholder="Filter text" prop:value=move || coordinator.filter_text.get()
                    on:input=move |ev| coordinator.filter_text.set(event_target_value(&ev))
                    on:change=move |_| coordinator.reload_events()/>
            </div>
            <div class="search-chips">
                {["info", "warn", "error"].into_iter().map(|level| view! {
                    <button class=format!("search-chip level-{level}") class:active=move || coordinator.filter_levels.get().iter().any(|l| l == level)
                        on:click=move |_| toggle(coordinator.filter_levels, level.to_owned())>{level}</button>
                }).collect_view()}
                <span class="search-chip-sep"></span>
                <For
                    each=move || coordinator.event_kinds.get()
                    key=|k| (k.kind.clone(), k.count)
                    children=move |k| {
                        let kind = k.kind.clone();
                        let active_kind = kind.clone();
                        view! {
                            <button class="search-chip" class:active=move || coordinator.filter_kinds.get().contains(&active_kind)
                                on:click=move |_| toggle(coordinator.filter_kinds, kind.clone())>{format!("{} ({})", k.kind, k.count)}</button>
                        }
                    }
                />
            </div>
            <table class="search-events">
                <tbody>
                    <For
                        each=move || coordinator.events.get()
                        key=|e| e.seq
                        children=move |e| view! {
                            <tr class=format!("level-{}", e.level)>
                                <td class="hint">{e.seq}</td>
                                <td class="hint search-event-time">{format_clock(e.t)}</td>
                                <td>{e.kind.clone()}</td>
                                <td class="search-event-subject">{e.subject.clone()}</td>
                                <td>{e.message.clone()}</td>
                                <td class="hint">{e.run_id.clone()}</td>
                            </tr>
                        }
                    />
                </tbody>
            </table>
            <Show when=move || coordinator.events_next_before.get().is_some()>
                <button class="plain-button" on:click=move |_| coordinator.older_events()>"Show older"</button>
            </Show>
        </section>
    }
}

/// Local wall-clock time of a unix timestamp.
fn format_clock(t: f64) -> String {
    let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(t * 1000.0));
    format!(
        "{:02}-{:02} {:02}:{:02}:{:02}",
        date.get_month() + 1,
        date.get_date(),
        date.get_hours(),
        date.get_minutes(),
        date.get_seconds()
    )
}
