//! Top-level Leptos composition view.

use super::catalog_components::{auth_blocked, dataset_refused, FrontPage, LoginPage};
use super::input_policy::keyboard_event_edits_field;
use super::sidebar_components::{BuildPyramidAction, Sidebar};
use super::workspace_components::ViewerShell;
use crate::app::application::session::Session;
use crate::app::core::catalog_persistence::dataset_tab_identity;
use crate::app::core::route_store::RouteCommand;
#[cfg(feature = "ui-page-analysis")]
use crate::app::features::analysis::components::AnalysisPage;
#[cfg(feature = "ui-page-jobs")]
use crate::app::features::jobs::components::JobsPage;
#[cfg(feature = "ui-page-plates")]
use crate::app::features::plates::components::PlatesPage;
#[cfg(feature = "ui-page-search")]
use crate::app::features::search_status::components::SearchStatusPage;
use crate::app::services::annotation_store::AnnotationCommand;
use crate::app::services::measurement_store::MeasurementCommand;
use crate::app::services::segmentation_store::SegmentationCommand;
use crate::dataset_workspace::DatasetTabId;
use crate::ui_capabilities::{
    capability, compiled_capabilities, ToolCapability as AnnotationTool, UiCapability,
    UiCapabilityClass,
};
use crate::workspace_route::{update_workspace_url, WorkspacePage, WorkspaceRoute};
use leptos::prelude::*;
use rozt_protocol::JobLifecycleState;

fn page_is_compiled(page: WorkspacePage) -> bool {
    capability(UiCapability::WorkspacePage(page)).compiled()
}

#[derive(Clone, Copy)]
struct WorkspacePageAdapter {
    page: WorkspacePage,
    mount: fn() -> AnyView,
}

fn mount_datasets_page() -> AnyView {
    view! { <FrontPage/> }.into_any()
}

fn mount_dataset_page() -> AnyView {
    view! { <DatasetPage/> }.into_any()
}

#[cfg(feature = "ui-page-plates")]
fn mount_plates_page() -> AnyView {
    view! { <PlatesPage/> }.into_any()
}

#[cfg(feature = "ui-page-analysis")]
fn mount_analysis_page() -> AnyView {
    view! { <AnalysisPage/> }.into_any()
}

#[cfg(feature = "ui-page-jobs")]
fn mount_jobs_page() -> AnyView {
    view! { <JobsPage/> }.into_any()
}

#[cfg(feature = "ui-page-search")]
fn mount_search_page() -> AnyView {
    view! { <SearchStatusPage/> }.into_any()
}

static WORKSPACE_PAGE_ADAPTERS: &[WorkspacePageAdapter] = &[
    WorkspacePageAdapter {
        page: WorkspacePage::Datasets,
        mount: mount_datasets_page,
    },
    #[cfg(feature = "ui-page-plates")]
    WorkspacePageAdapter {
        page: WorkspacePage::Plates,
        mount: mount_plates_page,
    },
    #[cfg(feature = "ui-page-analysis")]
    WorkspacePageAdapter {
        page: WorkspacePage::Analysis,
        mount: mount_analysis_page,
    },
    #[cfg(feature = "ui-page-jobs")]
    WorkspacePageAdapter {
        page: WorkspacePage::Jobs,
        mount: mount_jobs_page,
    },
    #[cfg(feature = "ui-page-search")]
    WorkspacePageAdapter {
        page: WorkspacePage::Search,
        mount: mount_search_page,
    },
    WorkspacePageAdapter {
        page: WorkspacePage::Dataset,
        mount: mount_dataset_page,
    },
];

fn assert_workspace_page_adapter_parity() {
    assert!(
        compiled_capabilities(UiCapabilityClass::WorkspacePage).all(|spec| {
            let UiCapability::WorkspacePage(page) = spec.capability else {
                return false;
            };
            WORKSPACE_PAGE_ADAPTERS
                .iter()
                .any(|adapter| adapter.page == page)
        })
    );
    assert!(WORKSPACE_PAGE_ADAPTERS
        .iter()
        .all(|adapter| capability(UiCapability::WorkspacePage(adapter.page)).compiled()));
}

fn mount_workspace_page(page: WorkspacePage) -> AnyView {
    let spec = capability(UiCapability::WorkspacePage(page));
    if !spec.compiled() {
        return view! {
            <div class="capability-unavailable" data-capability=spec.id>
                <h2>{spec.label}</h2>
                <p>"This saved page is not included in this ROZT build."</p>
                <code>{format!("{} v{}", spec.id, spec.version)}</code>
            </div>
        }
        .into_any();
    }
    WORKSPACE_PAGE_ADAPTERS
        .iter()
        .find(|adapter| adapter.page == page)
        .map(|adapter| (adapter.mount)())
        .unwrap_or_else(|| {
            view! { <div class="capability-unavailable">"Page adapter is unavailable"</div> }
                .into_any()
        })
}

/// Keep the catalog mounted while another page is visible, and key every other page by identity.
///
/// The catalog can contain thousands of DOM nodes. Destroying that tree synchronously inside a
/// row's click handler made the click itself take seconds on large roots and also lost expansion,
/// selection and scroll state. Hiding it makes the navigation commit constant-time. Other pages
/// are comparatively small and retain normal keyed lifetime semantics.
#[component]
fn WorkspacePageHost(session: Session) -> impl IntoView {
    view! {
        <div style:display=move || if session.route.page.get() == WorkspacePage::Datasets { "contents" } else { "none" }>
            <FrontPage/>
        </div>
        <For
            each=move || {
                let page = session.route.page.get();
                (page != WorkspacePage::Datasets).then_some(page).into_iter().collect::<Vec<_>>()
            }
            key=|page| *page
            children=move |page| mount_workspace_page(page)
        />
    }
}

#[component]
fn DatasetPage() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <Show when=move || session.identity.dataset().get().is_some() fallback=move || view! { <FrontPage/> }>
            <For
                each=move || {
                    // The signal is the reactive notification; the registry projection is the
                    // exact scientific owner identity. Components below this boundary capture
                    // concrete per-tab stores and must never survive an owner switch.
                    let _ = session.identity.dataset_key().get();
                    // A provisional catalogue authority upgraded to the exact one keeps the
                    // catalogue key but replaces the owner: without this, the workspace kept
                    // reading the provisional owner's stores and stayed at "Image display state
                    // applied" after the first open following a server restart.
                    let _ = session.identity.owner_generation().get();
                    session
                        .resources
                        .active_tab()
                        .map(|projection| projection.id)
                        .into_iter()
                        .collect::<Vec<DatasetTabId>>()
                }
                key=|tab| tab.clone()
                children=move |_tab| view! { <DatasetWorkspaceInstance/> }
            />
        </Show>
    }
}

#[component]
fn DatasetWorkspaceInstance() -> impl IntoView {
    let session = expect_context::<Session>();
    provide_context(super::marker_tools::MarkerSelection(RwSignal::new(None)));
    view! {
        <div class="app-container" class:probing=move || !session.resources.runtime().layout_ready().get()>
            <ViewerShell/>
            <button
                class="panel-toggle"
                class:collapsed=move || !session.shell.panel_open_projection().get()
                title="Show or hide the layer panel"
                on:click=move |_| session.dispatch_ui(crate::session_shell::SessionShellCommand::TogglePanel)
            >
                {move || if session.shell.panel_open_projection().get() { "»" } else { "«" }}
            </button>
            <Sidebar/>
            <Show when=move || !session.resources.runtime().layout_ready().get()>
                <div class="dataset-loading">
                    <Show when=move || !dataset_refused(session) fallback=|| view! {
                        <span class="refused-title">"This dataset cannot be displayed as stored."</span>
                    }>
                        <span class="busy">"●"</span>
                        <span>{move || session.shell.status_projection().get()}</span>
                    </Show>
                    <Show when=move || session.shell.error_projection().get().is_some()>
                        <span class="error">{move || session.shell.error_projection().get().unwrap_or_default()}</span>
                    </Show>
                    {move || {
                        let shown = session.shell.error_projection().get().unwrap_or_default();
                        session.resources.workspace().layers.get().into_iter()
                            .filter_map(|layer| layer.storage?.three_d_error)
                            .filter(|error| *error != shown)
                            .map(|error| view! { <span class="error">{error}</span> })
                            .collect_view()
                    }}
                    <Show when=move || dataset_refused(session)>
                        {move || session.identity.dataset().get().map(|dataset| view! { <BuildPyramidAction dataset=dataset/> })}
                        <button class="plain-button" on:click=move |_| {
                            if let Some(key) = session.identity.dataset_key().get_untracked() { session.close_tab(key); }
                        }>"Close dataset"</button>
                    </Show>
                </div>
            </Show>
        </div>
    }
}

#[component]
pub fn App() -> impl IntoView {
    assert_workspace_page_adapter_parity();
    let session = Session::new();
    provide_context(session);
    crate::app::features::deformation::DeformationEditor::provide();
    let pose_tool = crate::app::features::layer_pose::PoseTool::provide(session);
    let selection = crate::app::features::selection::Selection::provide(session, pose_tool);
    crate::app::features::undo_history::provide(session);
    crate::app::features::fitting::FittingState::provide(session);
    session.connect();
    window_event_listener(leptos::ev::popstate, move |_| {
        let route = WorkspaceRoute::parse(&window().location().search().unwrap_or_default());
        session.restore_workspace_route(route);
    });
    Effect::new(move |_| {
        let _ = session.resources.workspace().layers.get();
        let _ = session.resources.placement().overlay_states().get();
        let _ = session.resources.workspace().timepoint.get();
        session.refresh_instance_overlays();
    });
    Effect::new(move |_| {
        let _ = session.resources.measurements().feature_generation().get();
        if session.identity.dataset().get_untracked().is_some()
            && session
                .resources
                .measurements()
                .object_layers()
                .get_untracked()
                .iter()
                .any(|layer| layer.visible)
        {
            session.request_volume();
        }
    });
    // Review writes and job transitions refresh their affected stores directly. A focus audit is
    // the bounded recovery path for changes made by another browser while this one was hidden;
    // never keep every dataset tab alive with an unconditional polling loop.
    window_event_listener(leptos::ev::focus, move |_| {
        // A non-preserved WebGL framebuffer is deliberately used for fast high-DPI 2D motion.
        // Browser-tab restoration must therefore invalidate pane presentation even when the
        // scientific state and camera are unchanged.
        session.dispatch_ui(crate::session_shell::SessionShellCommand::LayoutChanged);
        if session.identity.dataset().get_untracked().is_some() {
            session.refresh_object_reviews();
            session.refresh_label_reviews();
            session.refresh_segment_maps(true);
        }
    });
    window_event_listener(leptos::ev::resize, move |_| {
        session.dispatch_ui(crate::session_shell::SessionShellCommand::LayoutChanged);
        if session.identity.dataset().get_untracked().is_some() {
            session.request_volume();
        }
    });
    // Leaving the Select annotation tool (Pan, a drawing tool, Esc) ends proofreading clicks.
    Effect::new(move |_| {
        if session.resources.annotations().tool.get() != AnnotationTool::Select
            && session
                .resources
                .measurements()
                .proofread()
                .with_untracked(|s| s.tool.is_some())
        {
            session.proofread.set_tool(None);
        }
    });
    window_event_listener(leptos::ev::keydown, move |ev| {
        if keyboard_event_edits_field(&ev) {
            return;
        }
        if session.route.page.get_untracked() == WorkspacePage::Dataset
            && ev.key() == "Escape"
            && selection.handle_escape()
        {
            ev.prevent_default();
            return;
        }
        if session.route.page.get_untracked() == WorkspacePage::Dataset
            && crate::app::features::layer_pose::handle_key(session, pose_tool, &ev)
        {
            ev.prevent_default();
            return;
        }
        if session.route.page.get_untracked() == WorkspacePage::Dataset
            && session.identity.dataset().get_untracked().is_some()
            && !(ev.ctrl_key() || ev.meta_key() || ev.alt_key())
            && matches!(
                ev.key().to_ascii_lowercase().as_str(),
                "a" | "d" | "w" | "s"
            )
        {
            ev.prevent_default();
            match ev.key().to_ascii_lowercase().as_str() {
                "a" => session.set_timepoint(
                    session
                        .resources
                        .workspace()
                        .timepoint
                        .get_untracked()
                        .saturating_sub(1),
                ),
                "d" => session.set_timepoint(
                    session
                        .resources
                        .workspace()
                        .timepoint
                        .get_untracked()
                        .saturating_add(1)
                        .min(
                            session
                                .resources
                                .workspace()
                                .timepoint_count
                                .get_untracked()
                                .saturating_sub(1),
                        ),
                ),
                "w" => {
                    let mut next = session.resources.workspace().crosshair.get_untracked();
                    next[2] = next[2].saturating_add(1);
                    session.move_crosshair(next);
                }
                "s" => {
                    let mut next = session.resources.workspace().crosshair.get_untracked();
                    next[2] = next[2].saturating_sub(1);
                    session.move_crosshair(next);
                }
                _ => unreachable!(),
            }
            return;
        }
        if session.route.page.get_untracked() != WorkspacePage::Plates
            && session.proof_shortcut(&ev)
        {
            ev.prevent_default();
            return;
        }
        if session.route.page.get_untracked() == WorkspacePage::Plates
            && session.plate.selected.get_untracked().is_some()
            && matches!(
                ev.key().as_str(),
                "ArrowLeft" | "ArrowRight" | "ArrowUp" | "ArrowDown"
            )
        {
            ev.prevent_default();
            match ev.key().as_str() {
                "ArrowLeft" => session.plate_actions.move_plate_well(0, -1),
                "ArrowRight" => session.plate_actions.move_plate_well(0, 1),
                "ArrowUp" => session.plate_actions.move_plate_well(-1, 0),
                "ArrowDown" => session.plate_actions.move_plate_well(1, 0),
                _ => unreachable!(),
            }
        } else if ev.key() == " " {
            ev.prevent_default();
            session.resources.annotations().change_temporary_pan(true);
        } else if (ev.ctrl_key() || ev.meta_key()) && ev.key().eq_ignore_ascii_case("z") {
            // One app-wide history (see `undo_history`): placement, deformation, annotations,
            // SAM prompts and label corrections, newest first.
            ev.prevent_default();
            if ev.shift_key() {
                crate::app::features::undo_history::redo(session);
            } else {
                crate::app::features::undo_history::undo(session);
            }
        } else if (ev.ctrl_key() || ev.meta_key()) && ev.key().eq_ignore_ascii_case("y") {
            ev.prevent_default();
            crate::app::features::undo_history::redo(session);
        } else if matches!(ev.key().as_str(), "[" | "]")
            && !(ev.ctrl_key() || ev.meta_key() || ev.alt_key())
            && session.route.page.get_untracked() == WorkspacePage::Dataset
            && !session
                .resources
                .annotations()
                .tool
                .get_untracked()
                .is_sam_brush()
            && !session
                .resources
                .presentation()
                .plane_bookmarks()
                .get_untracked()
                .is_empty()
            && session
                .resources
                .features()
                .selected_track()
                .get_untracked()
                .is_none()
        {
            // Step through the view's plane bookmarks on the active pane.
            ev.prevent_default();
            super::pane_slot_controls::step_plane_bookmark(
                session,
                if ev.key() == "]" { 1 } else { -1 },
            );
        } else if matches!(ev.key().as_str(), "[" | "]" | "{" | "}")
            && session
                .resources
                .annotations()
                .tool
                .get_untracked()
                .is_sam_brush()
        {
            ev.prevent_default();
            let factor = if matches!(ev.key().as_str(), "[" | "{") {
                0.8
            } else {
                1.25
            };
            session
                .resources
                .segmentation()
                .apply(SegmentationCommand::BrushDiameterScaled(factor));
        } else if matches!(ev.key().as_str(), "[" | "]" | "{" | "}")
            && session
                .resources
                .features()
                .selected_track()
                .get_untracked()
                .is_some()
        {
            ev.prevent_default();
            match ev.key().as_str() {
                "[" => session.tracking_actions().step_track(-1),
                "]" => session.tracking_actions().step_track(1),
                "{" => session.tracking_actions().jump_lineage(false),
                _ => session.tracking_actions().jump_lineage(true),
            }
        } else if ev.key() == "Escape" {
            session
                .resources
                .annotations()
                .dispatch(AnnotationCommand::ClearDraft);
            session
                .resources
                .measurements()
                .apply(MeasurementCommand::GateDraftCleared);
            session
                .resources
                .annotations()
                .dispatch(AnnotationCommand::SelectTool(AnnotationTool::Pan));
        } else if ev.key() == "Enter"
            && session
                .resources
                .measurements()
                .gate_polygon_draft()
                .get_untracked()
                .len()
                >= 3
        {
            session.gates.set_polygon(
                session
                    .resources
                    .measurements()
                    .gate_polygon_draft()
                    .get_untracked(),
                ev.shift_key(),
            );
            session
                .resources
                .measurements()
                .apply(MeasurementCommand::GateDraftCleared);
        } else if ev.key() == "Enter"
            && session.resources.annotations().tool.get_untracked() == AnnotationTool::SamPolygon
        {
            session.sam_actions().finish_sam_polygon();
        } else if ev.key() == "Enter"
            && matches!(
                session.resources.annotations().tool.get_untracked(),
                AnnotationTool::Polygon | AnnotationTool::Polyline
            )
        {
            session.finish_annotation_draft();
        } else if ev.key() == "Delete"
            && session.resources.annotations().tool.get_untracked() == AnnotationTool::Select
        {
            if let Some(id) = session.resources.annotations().selected.get_untracked() {
                session.delete_annotation(id);
            }
        }
    });
    window_event_listener(leptos::ev::keyup, move |ev| {
        if ev.key() == " " {
            session.resources.annotations().change_temporary_pan(false);
        }
    });
    window_event_listener(leptos::ev::blur, move |_| {
        session.resources.annotations().change_temporary_pan(false);
    });
    window_event_listener(leptos::ev::beforeunload, move |ev| {
        if session.resources.any_dirty_annotations() {
            ev.prevent_default();
            ev.set_return_value("Unsaved annotations");
        }
    });
    view! {
        <Show when=move || auth_blocked(session)>
            <LoginPage/>
        </Show>
        <div class="workspace" class:auth-blocked=move || auth_blocked(session)>
            <nav class="workspace-tabs">
                <button class="brand" title="Show datasets" on:click=move |_| {
                    session.show_datasets();
                }><img class="brand-logo" src="/rozt-logo.svg" alt=""/>"ROZT"</button>
                <Show when=move || page_is_compiled(WorkspacePage::Plates)>
                    <button class="tab" class:active=move || session.route.page.get() == WorkspacePage::Plates on:click=move |_| session.plate_actions.show_plates()>
                        {move || format!("{} ({})", capability(UiCapability::WorkspacePage(WorkspacePage::Plates)).label, session.identity.catalog().get().plates.len())}
                    </button>
                </Show>
                <Show when=move || page_is_compiled(WorkspacePage::Analysis)>
                    <button class="tab" class:active=move || session.route.page.get() == WorkspacePage::Analysis on:click=move |_| session.analysis_actions.show_analysis()>
                        {move || format!("{} ({})", capability(UiCapability::WorkspacePage(WorkspacePage::Analysis)).label, session.analysis.collections.get().len())}
                    </button>
                </Show>
                <Show when=move || page_is_compiled(WorkspacePage::Jobs)>
                    <button class="tab" class:active=move || session.route.page.get() == WorkspacePage::Jobs on:click=move |_| session.show_jobs()>
                    {move || {
                        let jobs = session.job_store.domain().jobs().get();
                        let active = jobs.iter().filter(|job| !job.state.terminal()).count();
                        let failed = jobs.iter().filter(|job| matches!(job.state,
                            JobLifecycleState::Failed | JobLifecycleState::Lost | JobLifecycleState::CleanupFailed)).count();
                        format!("{}{}{}", capability(UiCapability::WorkspacePage(WorkspacePage::Jobs)).label,
                            (active > 0).then(|| format!(" ({active})")).unwrap_or_default(),
                            (failed > 0).then(|| format!(" · {failed} failed")).unwrap_or_default())
                    }}
                    </button>
                </Show>
                <Show when=move || page_is_compiled(WorkspacePage::Search)>
                    <button class="tab" class:active=move || session.route.page.get() == WorkspacePage::Search
                        title="Status and open questions of long-running search jobs"
                        on:click=move |_| {
                            session.route.apply(RouteCommand::PageOpened(WorkspacePage::Search));
                            crate::workspace_route::update_search_url(None, None);
                        }>
                        {capability(UiCapability::WorkspacePage(WorkspacePage::Search)).label}
                    </button>
                </Show>
                <For
                    each=move || session.identity.open_datasets().get()
                    key=|dataset| dataset.clone()
                    children=move |dataset| {
                        let open_id = dataset.route_token();
                        let close_key = dataset.clone();
                        let active_key = dataset.clone();
                        let label_key = dataset.clone();
                        let title_key = dataset.clone();
                        view! {
                            <span class="tab"
                                title=move || { let catalog = session.identity.catalog().get(); dataset_tab_identity(&catalog.entries, &catalog.sources, &title_key).1 }
                                class:active=move || session.identity.dataset_key().get().as_ref() == Some(&active_key) && session.route.page.get() == WorkspacePage::Dataset
                                on:click=move |_| session.open(open_id.clone())>
                                <span class="tab-name">{move || { let catalog = session.identity.catalog().get(); dataset_tab_identity(&catalog.entries, &catalog.sources, &label_key).0 }}</span>
                                <button class="tab-close" title="Close dataset" on:click=move |ev| { ev.stop_propagation(); session.close_tab(close_key.clone()); }>"✕"</button>
                            </span>
                        }
                    }
                />
                <span class="spacer"></span>
                <Show when=move || session.identity.auth_session().get().is_some_and(|auth| auth.required && auth.authenticated)>
                    <Show when=move || session.readonly()>
                        <span class="readonly-badge" title="This account can view data but not change it or run jobs">"read-only"</span>
                    </Show>
                    <button class="plain-button" title="Sign out" on:click=move |_| session.logout()>{move || session.identity.auth_session().get().and_then(|auth| auth.username).unwrap_or_default()}</button>
                </Show>
                <span class="origin">{move || session.identity.origin().get()}</span>
            </nav>
            <WorkspacePageHost session=session/>
        </div>
    }
}
