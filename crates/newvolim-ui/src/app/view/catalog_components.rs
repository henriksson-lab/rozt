//! Catalog and login views.
use super::metadata_components::{metadata_property_text, BulkMetadataEditor, ImageMetadataEditor};
use crate::api::{
    CatalogCreateDirectoryRequest, CatalogMoveDatasetsRequest, CatalogSourceKind,
    CompatibleJobDefinitionsRequest, CreateJobLaunchDraftRequest, JobDefinitionContractSummary,
    JobLaunchSource,
};
use crate::app::application::session::Session;
use crate::app::core::catalog_persistence::{
    save_catalog_expanded_paths, save_catalog_source, save_metadata_columns,
};
use crate::app::core::job_support::job_dataset_inputs;
use crate::app::services::http_client::{get_route, post_route};
use crate::catalog::{
    CatalogProjection, CatalogQuery, CatalogRowKind, CatalogTreeState, MetadataOperator,
    MetadataPredicate,
};
use crate::catalog_choices::{
    catalog_job_definition, job_kind_for_definition, selected_image_dataset_ids,
};
use crate::lifecycle::is_unrenderable_message;
use crate::workspace_route::{open_jobs_launch_url, WorkspacePage};
use leptos::prelude::*;
use leptos::task::spawn_local;
use std::collections::HashSet;

/// The opened dataset's first view was refused for its storage (or its storage rules out every
/// view): the loading overlay then shows why and how to fix it instead of waiting.
pub(in crate::app) fn dataset_refused(session: Session) -> bool {
    session
        .error
        .get()
        .is_some_and(|error| is_unrenderable_message(&error))
        || session
            .resources
            .workspace()
            .layers
            .get()
            .iter()
            .any(|layer| {
                layer
                    .storage
                    .as_ref()
                    .is_some_and(|storage| storage.two_d_error.is_some())
            })
}

pub(in crate::app) fn auth_blocked(session: Session) -> bool {
    session.auth_checked.get()
        && session
            .auth_session
            .get()
            .is_some_and(|auth| auth.required && !auth.authenticated)
}

#[component]
pub(in crate::app) fn LoginPage() -> impl IntoView {
    let session = expect_context::<Session>();
    let username = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let submit = move || session.login(username.get_untracked(), password.get_untracked());
    view! {
        <div class="login-page">
            <form class="login-card" on:submit=move |ev| { ev.prevent_default(); submit(); }>
                <h1>"ROZT"</h1>
                <div class="subtitle">"Sign in to this server"</div>
                <Show when=move || session.auth_session.get().is_some_and(|auth| auth.no_accounts)>
                    <div class="login-warning" role="alert">
                        <strong>"No accounts exist on this server yet."</strong>
                        " Nobody can sign in until an administrator adds one on the server with "
                        <code>"newvolim-server users add <name>"</code>
                        ", or offers guest access with "
                        <code>"newvolim-server users guest enable"</code>"."
                    </div>
                </Show>
                <label>"User"<input autocomplete="username" prop:value=move || username.get() on:input=move |ev| username.set(event_target_value(&ev))/></label>
                <label>"Password"<input type="password" autocomplete="current-password" prop:value=move || password.get() on:input=move |ev| password.set(event_target_value(&ev))/></label>
                <button type="submit" class="accent-button">"Sign in"</button>
                <Show when=move || session.auth_session.get().is_some_and(|auth| auth.guest_available)>
                    <div class="login-or">"or"</div>
                    <button type="button" class="plain-button guest-button" title="No password needed. The guest account may be read-only."
                        on:click=move |_| session.login_guest()>"Continue as guest"</button>
                </Show>
                <Show when=move || session.error.get().is_some()><div class="error">{move || session.error.get().unwrap_or_default()}</div></Show>
            </form>
        </div>
    }
}

#[component]
pub(in crate::app) fn FrontPage() -> impl IntoView {
    let session = expect_context::<Session>();
    let active_source = session.catalog_view.active_source;
    let selected = session.catalog_view.selected;
    let search = session.catalog_view.search;
    let filters = session.catalog_view.filters;
    let filter_key = session.catalog_view.filter_key;
    let filter_mode = session.catalog_view.filter_mode;
    let filter_value = session.catalog_view.filter_value;
    let visible_columns = session.catalog_view.visible_columns;
    let metadata_dataset = RwSignal::new(None::<String>);
    let metadata_open = RwSignal::new(false);
    let bulk_open = RwSignal::new(false);
    let bulk_selected = RwSignal::new(HashSet::<String>::new());
    let catalog_directories = session.catalog_view.directories;
    // Search/filter results auto-expand their paths, but an explicit user collapse must still
    // win. Keep that transient override separate from the persisted ordinary expansion state.
    let catalog_filter_collapsed_paths = session.catalog_view.filter_collapsed_paths;
    let directories_loading = session.catalog_view.directories_loading;
    let create_directory_open = RwSignal::new(false);
    let create_directory_parent = RwSignal::new(String::new());
    let create_directory_name = RwSignal::new(String::new());
    let move_open = RwSignal::new(false);
    let move_destination = RwSignal::new(String::new());
    let organizing = RwSignal::new(false);
    let compatible_jobs = RwSignal::new(Vec::<JobDefinitionContractSummary>::new());
    let compatible_jobs_loading = RwSignal::new(false);
    let launch_status = RwSignal::new(None::<String>);
    let compatibility_generation = RwSignal::new(0_u64);
    let directories_generation = StoredValue::new(0_u64);
    let launch_generation = StoredValue::new(0_u64);
    let move_generation = StoredValue::new(0_u64);
    let active_selection_count = Memo::new(move |_| {
        let source = active_source.get();
        session
            .catalog
            .get()
            .entries
            .iter()
            .filter(|entry| {
                Some(&entry.source_id) == source.as_ref()
                    && selected
                        .get()
                        .contains(&crate::catalog::CatalogDatasetKey::from_entry(entry))
            })
            .count()
    });
    // Build hierarchy and row visibility once. The table header and body must consume the same
    // projection; otherwise metadata from a closed branch can reserve blank columns.
    let catalog_rows = Memo::new(move |_| {
        let Some(source) = active_source.get() else {
            return CatalogProjection::default();
        };
        let catalog = session.catalog.get();
        let tree = CatalogTreeState {
            expanded: session
                .catalog_view
                .expanded_paths
                .get()
                .get(&source)
                .cloned()
                .unwrap_or_default(),
            filter_collapsed: catalog_filter_collapsed_paths
                .get()
                .get(&source)
                .cloned()
                .unwrap_or_default(),
        };
        catalog.project(
            &source,
            &CatalogQuery {
                search: search.get(),
                metadata: filters.get(),
            },
            &tree,
            &catalog_directories.get(),
        )
    });
    let displayed_metadata_columns = Memo::new(move |_| {
        catalog_rows
            .get()
            .displayed_metadata_columns(&visible_columns.get())
    });
    Effect::new(move |_| {
        let sources = session.catalog.get().sources;
        let current = active_source.get();
        let next = if sources
            .iter()
            .any(|source| Some(&source.id) == current.as_ref())
        {
            current.clone()
        } else {
            sources.first().map(|source| source.id.clone())
        };
        if next != current {
            session.catalog_view.apply(
                crate::app::services::catalog_view_store::CatalogViewCommand::SourceSelected(
                    next.clone(),
                ),
            );
        }
        if let Some(source) = next {
            save_catalog_source(&source);
        }
    });
    Effect::new(move |_| {
        let source = active_source.get();
        let origin = session.origin.get();
        session.catalog_view.apply(
            crate::app::services::catalog_view_store::CatalogViewCommand::DirectoriesCleared,
        );
        let Some(source) = source else {
            session
                .catalog_view
                .apply(crate::app::services::catalog_view_store::CatalogViewCommand::DirectoriesLoadingFinished);
            return;
        };
        if !session
            .catalog
            .get()
            .sources
            .into_iter()
            .find(|catalog| catalog.id == source)
            .is_some_and(|catalog| catalog.capabilities.organize)
        {
            session
                .catalog_view
                .apply(crate::app::services::catalog_view_store::CatalogViewCommand::DirectoriesLoadingFinished);
            return;
        }
        session.catalog_view.apply(
            crate::app::services::catalog_view_store::CatalogViewCommand::DirectoriesLoading,
        );
        let connection = session.request_authority().connection_generation();
        let generation = directories_generation.get_value().wrapping_add(1).max(1);
        directories_generation.set_value(generation);
        let target = crate::api::core::route_target::<
            newvolim_api_contracts::endpoints::CatalogDirectories,
        >(
            &origin,
            &newvolim_api_contracts::endpoints::CatalogSourcePath {
                source: source.clone(),
            },
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            // The front page can unmount while its catalog request is in flight.
            let Some(current_source) = active_source.try_get_untracked() else {
                return;
            };
            match result {
                Ok(list)
                    if current_source.as_ref() == Some(&list.source_id)
                        && session.accepts_connection(connection, &origin)
                        && directories_generation.get_value() == generation =>
                {
                    session
                        .catalog_view
                        .apply(crate::app::services::catalog_view_store::CatalogViewCommand::DirectoriesLoaded(
                            list.directories,
                        ));
                }
                Ok(_) => {}
                Err(message) => {
                    if current_source.as_ref() == Some(&source)
                        && session.accepts_connection(connection, &origin)
                        && directories_generation.get_value() == generation
                    {
                        session.fail(message.to_string());
                        session
                            .catalog_view
                            .apply(crate::app::services::catalog_view_store::CatalogViewCommand::DirectoriesLoadingFinished);
                    }
                }
            }
        });
    });
    Effect::new(move |_| {
        if visible_columns.get().is_empty() {
            let defaults = session
                .catalog
                .get()
                .metadata_keys
                .into_iter()
                .take(3)
                .map(|summary| summary.key)
                .collect::<HashSet<_>>();
            if !defaults.is_empty() {
                session
                    .catalog_view
                    .apply(crate::app::services::catalog_view_store::CatalogViewCommand::DefaultColumnsChosen(
                        defaults,
                    ));
            }
        }
    });
    Effect::new(move |_| {
        let source = active_source.get();
        let selected_now = selected.get();
        let entries = session
            .catalog
            .get()
            .entries
            .into_iter()
            .filter(|entry| Some(&entry.source_id) == source.as_ref())
            .collect::<Vec<_>>();
        let dataset_ids = selected_image_dataset_ids(&entries, &selected_now);
        // Refresh when the installed definition registry changes; the compatibility endpoint is
        // authoritative for contracts and catalog advertising.
        let _definitions_revision = session.job_store.domain().definitions().get();
        compatibility_generation.update(|generation| *generation += 1);
        let generation = compatibility_generation.get_untracked();
        compatible_jobs.set(Vec::new());
        launch_status.set(None);
        if dataset_ids.is_empty() || session.readonly() {
            compatible_jobs_loading.set(false);
            return;
        }
        compatible_jobs_loading.set(true);
        let origin = session.origin.get_untracked();
        let connection = session.request_authority().connection_generation();
        spawn_local(async move {
            let request = CompatibleJobDefinitionsRequest {
                inputs: job_dataset_inputs("", &dataset_ids),
            };
            let target = crate::api::core::route_target::<
                newvolim_api_contracts::endpoints::CompatibleJobDefinitionsRoute,
            >(
                &origin,
                &newvolim_protocol::NoParameters {},
                &newvolim_protocol::NoParameters {},
            );
            let compatible = match target {
                Ok(target) => post_route(&target, &request).await,
                Err(error) => Err(error.into()),
            }
            .map(|response| {
                response
                    .definitions
                    .into_iter()
                    .filter(|candidate| {
                        candidate.compatible
                            && candidate.definition.catalog_advertised
                            && catalog_job_definition(&candidate.definition.id.0)
                    })
                    .map(|candidate| candidate.definition)
                    .collect()
            })
            .unwrap_or_default();
            if compatibility_generation.try_get_untracked() == Some(generation)
                && session.accepts_connection(connection, &origin)
            {
                compatible_jobs.set(compatible);
                compatible_jobs_loading.set(false);
            }
        });
    });
    view! {
        <div class="front-page">
            <div class="front-browser">
                <h1>"ROZT"</h1>
                <div class="catalog-source-tabs" role="tablist" aria-label="Dataset sources">
                    <For each=move || session.catalog.get().sources key=|source| source.id.clone() children=move |source| {
                        let source_id = StoredValue::new(source.id.clone());
                        let count_id = source.id.clone();
                        view! {
                            <button role="tab" class:active=move || active_source.get().as_ref() == Some(&source_id.get_value())
                                aria-selected=move || (active_source.get().as_ref() == Some(&source_id.get_value())).to_string()
                                title=source.error.clone().unwrap_or_else(|| format!("{} source", match source.kind { CatalogSourceKind::Local => "Local", CatalogSourceKind::S3 => "S3", CatalogSourceKind::RemoteCatalog => "Remote catalog" }))
                                on:click=move |_| session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::SourceSelected(Some(source_id.get_value())))>
                                <span>{source.display_name}</span>
                                <small>{move || session.catalog.get().entries.iter().filter(|entry| entry.source_id == count_id && entry.overlay_of.is_none()).count()}</small>
                            </button>
                        }
                    }/>
                </div>
                <div class="catalog-toolbar">
                    <input class="catalog-search" type="search" placeholder="Search names and paths" prop:value=move || search.get() on:input=move |event| session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::SearchEntered(event_target_value(&event)))/>
                    <select prop:value=move || filter_key.get() on:change=move |event| session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::DraftFilterKeyChosen(event_target_value(&event)))>
                        <option value="">"Metadata key"</option>
                        {move || session.catalog.get().metadata_keys.into_iter().map(|summary| view! { <option value=summary.key.clone()>{summary.key.clone()}</option> }).collect_view()}
                    </select>
                    <select prop:value=move || filter_mode.get() on:change=move |event| session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::DraftFilterModeChosen(event_target_value(&event)))>
                        <option value="has">"is present"</option>
                        <option value="equals">"equals"</option>
                        <option value="absent">"is absent"</option>
                    </select>
                    <Show when=move || filter_mode.get() == "equals">
                        <input class="catalog-filter-value" list="metadata-filter-values" placeholder="value" prop:value=move || filter_value.get() on:input=move |event| session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::DraftFilterValueEntered(event_target_value(&event)))/>
                        <datalist id="metadata-filter-values">{move || session.catalog.get().metadata_keys.into_iter().find(|summary| summary.key == filter_key.get()).map(|summary| summary.values.into_iter().map(|value| view! { <option value=value/> }).collect_view())}</datalist>
                    </Show>
                    <button class="plain-button" disabled=move || filter_key.get().is_empty() on:click=move |_| {
                        let key = filter_key.get_untracked();
                        let mode = filter_mode.get_untracked();
                        let value = filter_value.get_untracked();
                        let operator = match mode.as_str() {
                            "equals" => MetadataOperator::Equals,
                            "absent" => MetadataOperator::Absent,
                            _ => MetadataOperator::Present,
                        };
                        session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::FilterAdded(MetadataPredicate { key, operator, value }));
                    }>"Add filter"</button>
                    <details class="catalog-columns">
                        <summary>"Columns"</summary>
                        <div class="catalog-column-menu">
                            {move || session.catalog.get().metadata_keys.into_iter().map(|summary| {
                                let key = StoredValue::new(summary.key.clone());
                                view! { <label><input type="checkbox" prop:checked=move || visible_columns.get().contains(&key.get_value()) on:change=move |_| {
                                    let key = key.get_value();
                                    session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::VisibleColumnToggled(key));
                                    save_metadata_columns(&visible_columns.get_untracked());
                                }/>{summary.key}</label> }
                            }).collect_view()}
                        </div>
                    </details>
                </div>
                <div class="catalog-filter-chips">
                    {move || filters.get().into_iter().enumerate().map(|(index, filter)| view! {
                        <button class="filter-chip" title="Remove filter" on:click=move |_| session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::FilterRemoved(index))>
                            {filter.label()}" ×"
                        </button>
                    }).collect_view()}
                </div>
                <div class="catalog-selection-bar">
                    <span>{move || {
                        let source = active_source.get();
                        let source_entries = session.catalog.get().entries.into_iter().filter(|entry| Some(&entry.source_id) == source.as_ref()).collect::<Vec<_>>();
                        let total = source_entries.iter().filter(|entry| entry.overlay_of.is_none()).count();
                        let visible = catalog_rows.get().matching_images.len();
                        let selected_count = source_entries.iter().filter(|entry| selected.get().contains(&crate::catalog::CatalogDatasetKey::from_entry(entry))).count();
                        format!("{visible} of {total} images · {selected_count} selected")
                    }}</span>
                    <button class="plain-button" on:click=move |_| {
                        let visible = catalog_rows.get_untracked().matching_images;
                        session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::SelectionExtended(visible));
                    }>"Select visible"</button>
                    <Show when=move || { active_selection_count.get() > 0 }>
                        <button class="plain-button" on:click=move |_| {
                            let source = active_source.get_untracked();
                            let datasets = session.catalog.get_untracked().entries.into_iter().filter(|entry| Some(&entry.source_id) == source.as_ref()).map(|entry| crate::catalog::CatalogDatasetKey::from_entry(&entry)).collect::<Vec<_>>();
                            session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::SelectionRemoved(datasets));
                        }>"Clear selection"</button>
                    </Show>
                    <Show when=move || { active_selection_count.get() > 0 }>
                        <select class="catalog-run-job" aria-label="Run a job on selected images"
                        disabled=move || session.readonly() || compatible_jobs_loading.get() || compatible_jobs.get().is_empty()
                        on:change=move |event| {
                            let definition_id = event_target_value(&event);
                            if definition_id.is_empty() { return; }
                            let Some(definition) = compatible_jobs.get_untracked().into_iter().find(|definition| definition.id.0 == definition_id) else { return; };
                            let source = active_source.get_untracked();
                            let entries = session.catalog.get_untracked().entries.into_iter()
                                .filter(|entry| Some(&entry.source_id) == source.as_ref()).collect::<Vec<_>>();
                            let dataset_ids = selected_image_dataset_ids(&entries, &selected.get_untracked());
                            if dataset_ids.is_empty() { return; }
                            launch_status.set(Some("Preparing job…".into()));
                            let origin = session.origin.get_untracked();
                            let connection = session.request_authority().connection_generation();
                            let generation = launch_generation.get_value().wrapping_add(1).max(1);
                            launch_generation.set_value(generation);
                            let request = CreateJobLaunchDraftRequest {
                                definition_id: definition.id.clone(),
                                definition_version: definition.version,
                                inputs: job_dataset_inputs(&definition.id.0, &dataset_ids),
                                source: JobLaunchSource::CatalogSelection,
                                payload: serde_json::Value::Null,
                                output: None,
                            };
                            spawn_local(async move {
                                let target = crate::api::core::route_target::<newvolim_api_contracts::endpoints::CreateJobLaunchDraft>(&origin, &newvolim_protocol::NoParameters {}, &newvolim_protocol::NoParameters {});
                                match match target { Ok(target) => post_route(&target, &request).await, Err(error) => Err(error.into()) } {
                                    Ok(draft) if session.accepts_connection(connection, &origin) && launch_generation.get_value() == generation => {
                                        if let Some(kind) = job_kind_for_definition(&draft.definition_id.0) {
                                            session.job_store.presentation().select_form(kind);
                                            session.job_store.clear_selection();
                                            open_jobs_launch_url(&draft.id.0);
                                            session.route.apply(crate::app::core::route_store::RouteCommand::PageOpened(WorkspacePage::Jobs));
                                            session.refresh_jobs();
                                        } else {
                                            launch_status.set(Some("This job does not have a Jobs-page form.".into()));
                                        }
                                    }
                                    Ok(_) => {}
                                    Err(message) if session.accepts_connection(connection, &origin) && launch_generation.get_value() == generation => launch_status.set(Some(message.to_string())),
                                    Err(_) => {}
                                }
                            });
                        }>
                        <option value="">{move || if compatible_jobs_loading.get() { "Checking jobs…" } else if compatible_jobs.get().is_empty() { "No compatible jobs" } else { "Run job…" }}</option>
                        <For each=move || compatible_jobs.get() key=|definition| definition.id.clone() children=move |definition| {
                            view! { <option value=definition.id.0>{definition.name}</option> }
                        }/>
                        </select>
                    </Show>
                    <Show when=move || { active_selection_count.get() > 0 && launch_status.get().is_some() }>
                        <span class="hint">{move || launch_status.get().unwrap_or_default()}</span>
                    </Show>
                    <Show when=move || { active_selection_count.get() > 0 }>
                        <button class="accent-button catalog-metadata-action" disabled=move || session.readonly() on:click=move |_| {
                            let source = active_source.get_untracked();
                            let selected = selected.get_untracked();
                            let active = session.catalog.get_untracked().entries.into_iter().filter(|entry| Some(&entry.source_id) == source.as_ref() && selected.contains(&crate::catalog::CatalogDatasetKey::from_entry(entry))).map(|entry| entry.name).collect();
                            bulk_selected.set(active);
                            bulk_open.set(true);
                        }>{move || format!("Edit metadata ({})", active_selection_count.get())}</button>
                    </Show>
                    <button class="plain-button" disabled=move || {
                        session.readonly() || organizing.get() || !active_source.get().and_then(|id|session.catalog.get().source(&id).cloned()).is_some_and(|source|source.capabilities.organize)
                    } on:click=move |_| {
                        create_directory_parent.set(String::new());
                        create_directory_name.set(String::new());
                        create_directory_open.set(true);
                    }>{move || if directories_loading.get() {"Loading folders…"} else {"New folder"}}</button>
                    <Show when=move || { active_selection_count.get() > 0 }>
                        <button class="plain-button" disabled=move || {
                            let source=active_source.get();
                            session.readonly() || organizing.get()
                                || !source.as_ref().and_then(|id|session.catalog.get().source(id).cloned()).is_some_and(|catalog|catalog.capabilities.organize)
                        } on:click=move |_| {
                            move_destination.set(String::new());
                            move_open.set(true);
                        }>{move || format!("Move ({})…", active_selection_count.get())}</button>
                    </Show>
                </div>
                <div class="browser-list catalog-table">
                    <div class="catalog-header"
                        class:no-metadata=move || displayed_metadata_columns.get().is_empty()
                        style=move || format!("--metadata-columns:{}", displayed_metadata_columns.get().len())>
                        <span></span><span>"Name"</span><span>"Kind"</span>
                        {move || displayed_metadata_columns.get().into_iter().map(|key| view! { <span>{key}</span> }).collect_view()}
                        <span></span>
                    </div>
                    <Show when=move || !catalog_rows.get().rows.is_empty()
                        fallback=|| view! { <div class="hint">"No datasets match."</div> }>
                        <For each=move || catalog_rows.get().rows key=|row| row.id.clone() children=move |row| {
                            let source = active_source.get_untracked();
                            let columns = displayed_metadata_columns.get_untracked();
                            match row {
                                crate::catalog::CatalogRow { depth, kind: CatalogRowKind::Folder { name, path: key, open, plate, descendant_plate_count }, .. } => {
                                    let plate_id = StoredValue::new(plate.as_ref().map(|plate| plate.id.clone()));
                                    let action = plate.as_ref().map(|_| "Open plate".to_owned()).or_else(||
                                        (descendant_plate_count > 0).then(|| format!("{descendant_plate_count} plate{}", if descendant_plate_count == 1 { "" } else { "s" })));
                                    let has_action = action.is_some();
                                    let action_label = StoredValue::new(action.unwrap_or_default());
                                    let direct_plate = plate.is_some();
                                    let folder_key = StoredValue::new(key.clone());
                                    let folder_source = StoredValue::new(source.clone().unwrap_or_default());
                                    view! {
                                    <div class="browser-folder catalog-row" class:plate-catalog-folder=direct_plate class:no-metadata=columns.is_empty() style=format!("--tree-indent:{}px;--metadata-columns:{}", depth * 14, columns.len())>
                                        <input type="checkbox" title="Select all images in folder" prop:checked=move || {
                                            let source = active_source.get();
                                            let descendants = source.as_ref().map(|source| session.catalog.get().descendant_images(source, &folder_key.get_value())).unwrap_or_default();
                                            !descendants.is_empty() && descendants.iter().all(|dataset| selected.get().contains(dataset))
                                        } on:change=move |event| {
                                            let checked = event_target_checked(&event);
                                            let source = active_source.get_untracked();
                                            let descendants = source.as_ref().map(|source| session.catalog.get_untracked().descendant_images(source, &folder_key.get_value())).unwrap_or_default();
                                            session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::DescendantsToggled { datasets: descendants, selected: checked });
                                        }/>
                                        <button class="browser-folder-main" on:click=move |_| {
                                            let source = folder_source.get_value();
                                            if !search.get_untracked().trim().is_empty() || !filters.get_untracked().is_empty() {
                                                session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::CollapsedPathToggled { source, path: key.clone() });
                                            } else {
                                                session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::FolderToggled { source, path: key.clone() });
                                                save_catalog_expanded_paths(&session.catalog_view.expanded_paths.get_untracked());
                                            }
                                        }>
                                            <span class="icon">{if open { "▾" } else { "▸" }}</span>
                                            <span class="name">{name}</span>
                                        </button>
                                        <Show when=move || has_action>
                                            <button class="plate-folder-action" on:click=move |_| {
                                                if let Some(id) = plate_id.get_value() { session.open_plate(id); } else { session.show_plates(); }
                                            }>{move || action_label.get_value()}</button>
                                        </Show>
                                    </div>
                                    }.into_any()
                                },
                                crate::catalog::CatalogRow { depth, kind: CatalogRowKind::Image(entry), .. }
                                | crate::catalog::CatalogRow { depth, kind: CatalogRowKind::Overlay { entry, .. }, .. }
                                | crate::catalog::CatalogRow { depth, kind: CatalogRowKind::FilteredOverlay { entry, .. }, .. } => {
                                    let open_name = crate::catalog::CatalogDatasetKey::from_entry(&entry).route_token();
                                    let select_key = StoredValue::new(crate::catalog::CatalogDatasetKey::from_entry(&entry));
                                    let edit_name = StoredValue::new(entry.name.clone());
                                    let label = entry.path.last().cloned().unwrap_or_else(|| entry.name.clone());
                                    let kind = if entry.overlay_of.is_some() {
                                        "overlay".to_owned()
                                    } else if !entry.overlays.is_empty() {
                                        format!("OME-Zarr · {} overlay{}", entry.overlays.len(), if entry.overlays.len() == 1 { "" } else { "s" })
                                    } else {
                                        "OME-Zarr".to_owned()
                                    };
                                    let title = match &entry.overlay_of {
                                        Some(image) => format!("{} — labels and tables over {image}", entry.path.join("/")),
                                        None => entry.path.join("/"),
                                    };
                                    let values = columns.iter().map(|key| entry.metadata.as_ref().and_then(|metadata| metadata.properties.get(key)).map(metadata_property_text).unwrap_or_default()).collect::<Vec<_>>();
                                    let selectable = entry.overlay_of.is_none() && entry.metadata.as_ref().is_some_and(|metadata| metadata.error.is_none());
                                    view! {
                                        <div class="browser-dataset-row catalog-row" class:no-metadata=columns.is_empty() style=format!("--tree-indent:{}px;--metadata-columns:{}", depth * 14, columns.len())>
                                            <input type="checkbox" disabled=!selectable prop:checked=move || selected.get().contains(&select_key.get_value()) on:change=move |event| {
                                                let dataset = select_key.get_value();
                                                session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::DatasetToggled { dataset, selected: event_target_checked(&event) });
                                            }/>
                                            <button class="browser-row" style=format!("--tree-indent:{}px", depth * 14) title=title on:click=move |_| session.open(open_name.clone())>
                                                <span class="icon">{if entry.overlay_of.is_some() { "◫" } else { "▣" }}</span>
                                                <span class="name">{label}</span>
                                            </button>
                                            <span class="kind">{kind}</span>
                                            {values.into_iter().map(|value| view! { <span class="metadata-cell" title=value.clone()>{value.clone()}</span> }).collect_view()}
                                            <button class="browser-row-menu" title="Edit image metadata" aria-label="Edit image metadata" disabled=!selectable on:click=move |_| { metadata_dataset.set(Some(edit_name.get_value())); metadata_open.set(true); }>"…"</button>
                                        </div>
                                    }.into_any()
                                }
                            }
                        }/>
                    </Show>
                </div>
            </div>
            <div class="front-connection">
                <div class="connect">
                    <button class="accent-button" disabled=move || session.readonly() on:click=move |_| session.show_upload()>"Upload"</button>
                    <button class="accent-button" on:click=move |_| session.connect()>"Connect"</button>
                    <input
                        type="url"
                        placeholder="server URL (empty = this page's origin)"
                        prop:value=move || session.origin_entry.get()
                        on:input=move |ev| session.dispatch_ui(crate::app::application::session::SessionUiCommand::OriginEntryChanged(event_target_value(&ev)))
                        on:keydown=move |ev: web_sys::KeyboardEvent| if ev.key() == "Enter" { session.connect() }
                    />
                    <button class="plain-button" title="Reuse unchanged indexed subtrees and metadata" on:click=move |_| session.rescan_datasets(false)>"Rescan"</button>
                    <button class="plain-button" title="Ignore the index and audit every configured directory" on:click=move |_| session.rescan_datasets(true)>"Full audit"</button>
                    <button class="plain-button" title="Reload image metadata without scanning for datasets" on:click=move |_| session.refresh_catalog_metadata()>"Refresh metadata"</button>
                </div>
                <div class="hint">{move || session.status.get()}</div>
                <Show when=move || session.error.get().is_some()>
                    <div class="error">{move || session.error.get().unwrap_or_default()}</div>
                </Show>
            </div>
            <Show when=move || create_directory_open.get()>
                <div class="modal-backdrop" on:pointerdown=move |_| create_directory_open.set(false)>
                    <form class="metadata-dialog catalog-organize-dialog" on:pointerdown=|event: web_sys::PointerEvent| event.stop_propagation()
                        on:submit=move |event| {
                            event.prevent_default();
                            let Some(source_id)=active_source.get_untracked() else {return};
                            let name=create_directory_name.get_untracked().trim().to_owned();
                            if name.is_empty(){return;}
                            let parent=create_directory_parent.get_untracked().split('/').filter(|part|!part.is_empty()).map(str::to_owned).collect::<Vec<_>>();
                            let mut created_components=parent.clone();
                            created_components.push(name.clone());
                            let origin=session.origin.get_untracked();
                            let connection_generation=session.request_authority().connection_generation();
                            let request_generation=session.begin_catalog_refresh_request();
                            organizing.set(true);
                            session.dispatch_ui(crate::app::application::session::SessionUiCommand::ErrorChanged(None));
                            spawn_local(async move {
                                let target=crate::api::core::route_target::<newvolim_api_contracts::endpoints::CatalogCreateDirectory>(&origin,&newvolim_protocol::NoParameters {},&newvolim_protocol::NoParameters {});
                                let result=match target { Ok(target) => post_route(&target,&CatalogCreateDirectoryRequest{source_id:source_id.clone(),parent,name:name.clone()}).await, Err(error) => Err(error.into()) };
                                match result {
                                    Ok(list) if session.accepts_connection(connection_generation,&origin) && session.catalog_refresh_request_is_current(request_generation)=>{
                                        let path=Some(created_components.join("/"));
                                        session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::DirectoriesLoaded(list.directories));
                                        if let Some(path)=path {session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::AncestorsExpanded { source: source_id.clone(), path });save_catalog_expanded_paths(&session.catalog_view.expanded_paths.get_untracked());}
                                        create_directory_open.set(false);
                                        session.dispatch_ui(crate::app::application::session::SessionUiCommand::StatusChanged(format!("Created folder {name}")));
                                    }
                                    Ok(_)=>{}
                                    Err(message) if session.accepts_connection(connection_generation,&origin) && session.catalog_refresh_request_is_current(request_generation)=>session.fail(message.to_string()),
                                    Err(_)=>{}
                                }
                                organizing.set(false);
                            });
                        }>
                        <header><h3>"New folder"</h3></header>
                        <label>"Parent folder"<select prop:value=move||create_directory_parent.get() on:change=move|event|create_directory_parent.set(event_target_value(&event))>
                            <option value="">"/ (source root)"</option>
                            {move||catalog_directories.get().into_iter().map(|path|{let value=path.join("/");view!{<option value=value.clone()>{value.clone()}</option>}}).collect_view()}
                        </select></label>
                        <label>"Folder name"<input autofocus type="text" maxlength="255" prop:value=move||create_directory_name.get() on:input=move|event|create_directory_name.set(event_target_value(&event))/></label>
                        <footer><button type="button" class="plain-button" disabled=move||organizing.get() on:click=move |_|create_directory_open.set(false)>"Cancel"</button><button type="submit" class="accent-button" disabled=move||organizing.get()||create_directory_name.get().trim().is_empty()>{move||if organizing.get(){"Creating…"}else{"Create"}}</button></footer>
                    </form>
                </div>
            </Show>
            <Show when=move || move_open.get()>
                <div class="modal-backdrop" on:pointerdown=move |_| move_open.set(false)>
                    <form class="metadata-dialog catalog-organize-dialog" on:pointerdown=|event: web_sys::PointerEvent| event.stop_propagation()
                        on:submit=move |event| {
                            event.prevent_default();
                            let Some(source_id)=active_source.get_untracked() else {return};
                            let selected=selected.get_untracked();
                            let datasets=session.catalog.get_untracked().entries.into_iter().filter(|entry|entry.source_id==source_id&&selected.contains(&crate::catalog::CatalogDatasetKey::from_entry(entry))&&entry.overlay_of.is_none()).map(|entry|entry.name).collect::<Vec<_>>();
                            if datasets.is_empty(){return;}
                            let destination=move_destination.get_untracked().split('/').filter(|part|!part.is_empty()).map(str::to_owned).collect();
                            let origin=session.origin.get_untracked();
                            let connection_generation=session.request_authority().connection_generation();
                            let request_generation=move_generation.get_value().wrapping_add(1).max(1);
                            move_generation.set_value(request_generation);
                            organizing.set(true);
                            session.dispatch_ui(crate::app::application::session::SessionUiCommand::ErrorChanged(None));
                            session.dispatch_ui(crate::app::application::session::SessionUiCommand::StatusChanged(format!("Moving {} image{}…",datasets.len(),if datasets.len()==1{""}else{"s"})));
                            spawn_local(async move {
                                let target=crate::api::core::route_target::<newvolim_api_contracts::endpoints::CatalogMove>(&origin,&newvolim_protocol::NoParameters {},&newvolim_protocol::NoParameters {});
                                match match target { Ok(target) => post_route(&target,&CatalogMoveDatasetsRequest{source_id:source_id.clone(),datasets,destination}).await, Err(error) => Err(error.into()) } {
                                    Ok(list) if session.accepts_connection(connection_generation,&origin) && move_generation.get_value()==request_generation=>{
                                        session.apply_dataset_list(list);
                                        session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::SelectionCleared);
                                        move_open.set(false);
                                        session.dispatch_ui(crate::app::application::session::SessionUiCommand::StatusChanged("Images moved".into()));
                                        if let Ok(target)=crate::api::core::route_target::<newvolim_api_contracts::endpoints::CatalogDirectories>(&origin,&newvolim_api_contracts::endpoints::CatalogSourcePath{source:source_id.clone()},&newvolim_protocol::NoParameters {}) { if let Ok(list)=get_route(&target).await { if session.accepts_connection(connection_generation,&origin) && move_generation.get_value()==request_generation {session.catalog_view.apply(crate::app::services::catalog_view_store::CatalogViewCommand::DirectoriesLoaded(list.directories));} } }
                                    }
                                    Ok(_)=>{}
                                    Err(message) if session.accepts_connection(connection_generation,&origin) && move_generation.get_value()==request_generation=>session.fail(message.to_string()),
                                    Err(_)=>{}
                                }
                                if session.accepts_connection(connection_generation,&origin) && move_generation.get_value()==request_generation {organizing.set(false);}
                            });
                        }>
                        <header><h3>{move||{let source=active_source.get();let selected=selected.get();let count=session.catalog.get().entries.iter().filter(|entry|Some(&entry.source_id)==source.as_ref()&&selected.contains(&crate::catalog::CatalogDatasetKey::from_entry(entry))).count();format!("Move {count} image{}",if count==1{""}else{"s"})}}</h3></header>
                        <label>"Destination folder"<select prop:value=move||move_destination.get() on:change=move|event|move_destination.set(event_target_value(&event))>
                            <option value="">"/ (source root)"</option>
                            {move||catalog_directories.get().into_iter().map(|path|{let value=path.join("/");view!{<option value=value.clone()>{value.clone()}</option>}}).collect_view()}
                        </select></label>
                        <div class="hint">"The complete OME-Zarr dataset directory, including labels, tables and metadata stored inside it, will be moved."</div>
                        <footer><button type="button" class="plain-button" disabled=move||organizing.get() on:click=move |_|move_open.set(false)>"Cancel"</button><button type="submit" class="accent-button" disabled=move||organizing.get()>{move||if organizing.get(){"Moving…"}else{"Move"}}</button></footer>
                    </form>
                </div>
            </Show>
            {move || metadata_dataset.get().map(|dataset| view! { <ImageMetadataEditor dataset=dataset open=metadata_open/> })}
            <BulkMetadataEditor open=bulk_open selected=bulk_selected/>
        </div>
    }
}
