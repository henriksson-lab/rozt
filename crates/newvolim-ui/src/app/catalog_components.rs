// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

/// The opened dataset's first view was refused for its storage (or its storage rules out every
/// view): the loading overlay then shows why and how to fix it instead of waiting.
pub(super) fn dataset_refused(session: Session) -> bool {
    session
        .error
        .get()
        .is_some_and(|error| is_unrenderable_message(&error))
        || session.workspace.layers.get().iter().any(|layer| {
            layer
                .storage
                .as_ref()
                .is_some_and(|storage| storage.two_d_error.is_some())
        })
}

pub(super) fn auth_blocked(session: Session) -> bool {
    session.auth_checked.get()
        && session
            .auth_session
            .get()
            .is_some_and(|auth| auth.required && !auth.authenticated)
}

#[component]
pub(super) fn LoginPage() -> impl IntoView {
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
pub(super) fn FrontPage() -> impl IntoView {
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
    let active_selection_count = Memo::new(move |_| {
        let source = active_source.get();
        session
            .catalog
            .get()
            .entries
            .iter()
            .filter(|entry| {
                Some(&entry.source_id) == source.as_ref() && selected.get().contains(&entry.name)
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
            expanded: catalog
                .expanded_paths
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
            active_source.set(next.clone());
        }
        if let Some(source) = next {
            save_catalog_source(&source);
        }
    });
    Effect::new(move |_| {
        let source = active_source.get();
        let origin = session.origin.get();
        catalog_directories.set(Vec::new());
        let Some(source) = source else {
            directories_loading.set(false);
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
            directories_loading.set(false);
            return;
        }
        directories_loading.set(true);
        let url = catalog_directories_url(&origin, &source);
        spawn_local(async move {
            let result = get_json::<CatalogDirectoryList>(&url).await;
            // The front page can unmount while its catalog request is in flight.
            let Some(current_source) = active_source.try_get_untracked() else {
                return;
            };
            match result {
                Ok(list) if current_source.as_ref() == Some(&list.source_id) => {
                    catalog_directories.set(list.directories);
                    directories_loading.set(false);
                }
                Ok(_) => {}
                Err(message) => {
                    if current_source.as_ref() == Some(&source) {
                        session.fail(message);
                        directories_loading.set(false);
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
                visible_columns.set(defaults);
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
        let _definitions_revision = session.job_store.definitions.get();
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
        spawn_local(async move {
            let request = CompatibleJobDefinitionsRequest {
                inputs: job_dataset_inputs("", &dataset_ids),
            };
            let compatible = post_json::<CompatibleJobDefinitions, _>(
                &compatible_job_definitions_url(&origin),
                &request,
            )
            .await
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
            if compatibility_generation.try_get_untracked() == Some(generation) {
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
                                on:click=move |_| active_source.set(Some(source_id.get_value()))>
                                <span>{source.display_name}</span>
                                <small>{move || session.catalog.get().entries.iter().filter(|entry| entry.source_id == count_id && entry.overlay_of.is_none()).count()}</small>
                            </button>
                        }
                    }/>
                </div>
                <div class="catalog-toolbar">
                    <input class="catalog-search" type="search" placeholder="Search names and paths" prop:value=move || search.get() on:input=move |event| search.set(event_target_value(&event))/>
                    <select prop:value=move || filter_key.get() on:change=move |event| filter_key.set(event_target_value(&event))>
                        <option value="">"Metadata key"</option>
                        {move || session.catalog.get().metadata_keys.into_iter().map(|summary| view! { <option value=summary.key.clone()>{summary.key.clone()}</option> }).collect_view()}
                    </select>
                    <select prop:value=move || filter_mode.get() on:change=move |event| filter_mode.set(event_target_value(&event))>
                        <option value="has">"is present"</option>
                        <option value="equals">"equals"</option>
                        <option value="absent">"is absent"</option>
                    </select>
                    <Show when=move || filter_mode.get() == "equals">
                        <input class="catalog-filter-value" list="metadata-filter-values" placeholder="value" prop:value=move || filter_value.get() on:input=move |event| filter_value.set(event_target_value(&event))/>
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
                        filters.update(|items| items.push(MetadataPredicate { key, operator, value }));
                        filter_key.set(String::new());
                        filter_value.set(String::new());
                    }>"Add filter"</button>
                    <details class="catalog-columns">
                        <summary>"Columns"</summary>
                        <div class="catalog-column-menu">
                            {move || session.catalog.get().metadata_keys.into_iter().map(|summary| {
                                let key = StoredValue::new(summary.key.clone());
                                view! { <label><input type="checkbox" prop:checked=move || visible_columns.get().contains(&key.get_value()) on:change=move |_| {
                                    let key = key.get_value();
                                    visible_columns.update(|columns| { if !columns.remove(&key) { columns.insert(key); } });
                                    save_metadata_columns(&visible_columns.get_untracked());
                                }/>{summary.key}</label> }
                            }).collect_view()}
                        </div>
                    </details>
                </div>
                <div class="catalog-filter-chips">
                    {move || filters.get().into_iter().enumerate().map(|(index, filter)| view! {
                        <button class="filter-chip" title="Remove filter" on:click=move |_| filters.update(|items| { items.remove(index); })>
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
                        let selected_count = source_entries.iter().filter(|entry| selected.get().contains(&entry.name)).count();
                        format!("{visible} of {total} images · {selected_count} selected")
                    }}</span>
                    <button class="plain-button" on:click=move |_| {
                        let visible = catalog_rows.get_untracked().matching_images;
                        selected.update(|selection| selection.extend(visible));
                    }>"Select visible"</button>
                    <Show when=move || { active_selection_count.get() > 0 }>
                        <button class="plain-button" on:click=move |_| {
                            let source = active_source.get_untracked();
                            let names = session.catalog.get_untracked().entries.into_iter().filter(|entry| Some(&entry.source_id) == source.as_ref()).map(|entry| entry.name).collect::<HashSet<_>>();
                            selected.update(|selection| selection.retain(|name| !names.contains(name)));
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
                            let request = CreateJobLaunchDraftRequest {
                                definition_id: definition.id.clone(),
                                definition_version: definition.version,
                                inputs: job_dataset_inputs(&definition.id.0, &dataset_ids),
                                source: JobLaunchSource::CatalogSelection,
                                payload: serde_json::Value::Null,
                                output: None,
                            };
                            spawn_local(async move {
                                match post_json::<JobLaunchDraft, _>(&job_launch_drafts_url(&origin), &request).await {
                                    Ok(draft) => {
                                        if let Some(kind) = job_kind_for_definition(&draft.definition_id.0) {
                                            session.job_store.new_kind.set(kind.to_owned());
                                            session.job_store.selected.set(None);
                                            open_jobs_launch_url(&draft.id.0);
                                            session.route.page.set(WorkspacePage::Jobs);
                                            session.refresh_jobs();
                                        } else {
                                            launch_status.set(Some("This job does not have a Jobs-page form.".into()));
                                        }
                                    }
                                    Err(message) => launch_status.set(Some(message)),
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
                            let active = session.catalog.get_untracked().entries.into_iter().filter(|entry| Some(&entry.source_id) == source.as_ref() && selected.get_untracked().contains(&entry.name)).map(|entry| entry.name).collect();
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
                    {move || {
                        let source = active_source.get();
                        let rows = catalog_rows.get().rows;
                        if rows.is_empty() {
                            view! { <div class="hint">"No datasets match."</div> }.into_any()
                        } else {
                            let columns = displayed_metadata_columns.get();
                            rows.into_iter().map(|row| match row {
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
                                            !descendants.is_empty() && descendants.iter().all(|name| selected.get().contains(name))
                                        } on:change=move |event| {
                                            let checked = event_target_checked(&event);
                                            let source = active_source.get_untracked();
                                            let descendants = source.as_ref().map(|source| session.catalog.get_untracked().descendant_images(source, &folder_key.get_value())).unwrap_or_default();
                                            selected.update(|selection| for name in descendants { if checked { selection.insert(name); } else { selection.remove(&name); } });
                                        }/>
                                        <button class="browser-folder-main" on:click=move |_| {
                                            let source = folder_source.get_value();
                                            if !search.get_untracked().trim().is_empty() || !filters.get_untracked().is_empty() {
                                                catalog_filter_collapsed_paths.update(|sources| {
                                                    let folders = sources.entry(source).or_default();
                                                    if !folders.remove(&key) {
                                                        folders.insert(key.clone());
                                                    }
                                                });
                                            } else {
                                                session.catalog.update(|catalog| catalog.toggle_folder(&source, &key));
                                                save_catalog_expanded_paths(&session.catalog.get_untracked().expanded_paths);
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
                                    let open_name = entry.name.clone();
                                    let select_name = StoredValue::new(entry.name.clone());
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
                                            <input type="checkbox" disabled=!selectable prop:checked=move || selected.get().contains(&select_name.get_value()) on:change=move |event| {
                                                let name = select_name.get_value();
                                                selected.update(|selection| { if event_target_checked(&event) { selection.insert(name); } else { selection.remove(&name); } });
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
                            }).collect_view().into_any()
                        }
                    }}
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
                        on:input=move |ev| session.origin_entry.set(event_target_value(&ev))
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
                            organizing.set(true);
                            session.error.set(None);
                            spawn_local(async move {
                                let result=post_json::<CatalogDirectoryList,_>(&catalog_create_directory_url(&origin),&CatalogCreateDirectoryRequest{source_id:source_id.clone(),parent,name:name.clone()}).await;
                                match result {
                                    Ok(list)=>{
                                        let path=Some(created_components.join("/"));
                                        catalog_directories.set(list.directories);
                                        if let Some(path)=path {session.catalog.update(|catalog|catalog.expand_ancestors(&source_id,&path));save_catalog_expanded_paths(&session.catalog.get_untracked().expanded_paths);}
                                        create_directory_open.set(false);
                                        session.status.set(format!("Created folder {name}"));
                                    }
                                    Err(message)=>session.fail(message),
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
                            let datasets=session.catalog.get_untracked().entries.into_iter().filter(|entry|entry.source_id==source_id&&selected.get_untracked().contains(&entry.name)&&entry.overlay_of.is_none()).map(|entry|entry.name).collect::<Vec<_>>();
                            if datasets.is_empty(){return;}
                            let destination=move_destination.get_untracked().split('/').filter(|part|!part.is_empty()).map(str::to_owned).collect();
                            let origin=session.origin.get_untracked();
                            organizing.set(true);
                            session.error.set(None);
                            session.status.set(format!("Moving {} image{}…",datasets.len(),if datasets.len()==1{""}else{"s"}));
                            spawn_local(async move {
                                match post_json::<DatasetList,_>(&catalog_move_url(&origin),&CatalogMoveDatasetsRequest{source_id:source_id.clone(),datasets,destination}).await {
                                    Ok(list)=>{
                                        session.apply_dataset_list(list);
                                        selected.set(HashSet::new());
                                        move_open.set(false);
                                        session.status.set("Images moved".into());
                                        if let Ok(list)=get_json::<CatalogDirectoryList>(&catalog_directories_url(&origin,&source_id)).await {catalog_directories.set(list.directories);}
                                    }
                                    Err(message)=>session.fail(message),
                                }
                                organizing.set(false);
                            });
                        }>
                        <header><h3>{move||{let source=active_source.get();let count=session.catalog.get().entries.iter().filter(|entry|Some(&entry.source_id)==source.as_ref()&&selected.get().contains(&entry.name)).count();format!("Move {count} image{}",if count==1{""}else{"s"})}}</h3></header>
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
