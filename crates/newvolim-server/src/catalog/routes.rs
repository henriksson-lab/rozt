use crate::catalog::identity_index::CatalogIdentityIndex;
use crate::{
    build_incremental_registry, dataset_list_entries, endpoints, hydrate_dataset_metadata,
    is_dataset_name, scoped_blocking, unified_dataset_name, unix_now_ms, walk_catalog_subtree,
    with_overlay_entries, zarr_metadata_revision, AppState, AxumPath, BTreeMap, CanonicalApiError,
    CatalogCreateDirectoryRequest, CatalogDirectoryList, CatalogMoveDatasetsRequest,
    CatalogScanMode, CatalogScanStatus, Component, DatasetList, DatasetListEntry,
    DatasetPublication, DatasetVersion, HashMap, HashSet, Json, LiveCatalogSnapshot,
    LocalSourcePolicy, Path, PathBuf, PersistedCatalogSnapshot, PersistedDatasetIdentity,
    PlateCatalog, PlateDetail, PlateListEntry, Query, State, StatusCode,
};

#[derive(Clone)]
pub(crate) struct CatalogService {
    commands: std::sync::Arc<dyn CatalogCommandPort>,
}

type CatalogCommandFuture<T> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<T, CatalogCommandError>> + Send + 'static>,
>;

/// Application boundary for catalog mutations. Implementations may adapt storage and transport
/// infrastructure, while callers and the service exchange only catalog commands and domain errors.
trait CatalogCommandPort: Send + Sync {
    fn create_directory(
        &self,
        request: CatalogCreateDirectoryRequest,
    ) -> CatalogCommandFuture<CatalogDirectoryList>;
    fn move_datasets(
        &self,
        request: CatalogMoveDatasetsRequest,
    ) -> CatalogCommandFuture<DatasetList>;
    fn rescan(
        &self,
        invalidate_features: bool,
        full_audit: bool,
        mode: CatalogScanMode,
    ) -> CatalogCommandFuture<CatalogScanStatus>;
    fn publish(&self, publication: DatasetPublication) -> CatalogCommandFuture<CatalogScanStatus>;
}

#[derive(Clone)]
struct AxumCatalogCommandAdapter {
    state: AppState,
}

#[derive(Clone, Copy, Debug)]
enum CatalogCommandErrorKind {
    Invalid,
    NotFound,
    Conflict,
    Unavailable,
    Internal,
}

#[derive(Debug)]
pub(crate) struct CatalogCommandError {
    kind: CatalogCommandErrorKind,
    message: String,
}

impl CatalogCommandError {
    pub(crate) fn into_message(self) -> String {
        self.message
    }
}

fn catalog_command_error_from_api(error: CanonicalApiError) -> CatalogCommandError {
    let (status, message) = error.into_parts();
    let kind = match status {
        StatusCode::BAD_REQUEST => CatalogCommandErrorKind::Invalid,
        StatusCode::NOT_FOUND => CatalogCommandErrorKind::NotFound,
        StatusCode::CONFLICT => CatalogCommandErrorKind::Conflict,
        StatusCode::SERVICE_UNAVAILABLE => CatalogCommandErrorKind::Unavailable,
        _ => CatalogCommandErrorKind::Internal,
    };
    CatalogCommandError { kind, message }
}

pub(crate) fn catalog_command_error_to_api(error: CatalogCommandError) -> CanonicalApiError {
    let status = match error.kind {
        CatalogCommandErrorKind::Invalid => StatusCode::BAD_REQUEST,
        CatalogCommandErrorKind::NotFound => StatusCode::NOT_FOUND,
        CatalogCommandErrorKind::Conflict => StatusCode::CONFLICT,
        CatalogCommandErrorKind::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        CatalogCommandErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    CanonicalApiError::new(status, error.message)
}

impl CatalogService {
    fn new(commands: std::sync::Arc<dyn CatalogCommandPort>) -> Self {
        Self { commands }
    }

    async fn create_directory(
        self,
        request: CatalogCreateDirectoryRequest,
    ) -> Result<CatalogDirectoryList, CatalogCommandError> {
        self.commands.create_directory(request).await
    }

    async fn move_datasets(
        self,
        request: CatalogMoveDatasetsRequest,
    ) -> Result<DatasetList, CatalogCommandError> {
        self.commands.move_datasets(request).await
    }

    pub(crate) async fn rescan_now(
        self,
        invalidate_features: bool,
        full_audit: bool,
        mode: CatalogScanMode,
    ) -> Result<CatalogScanStatus, CatalogCommandError> {
        self.commands
            .rescan(invalidate_features, full_audit, mode)
            .await
    }

    pub(crate) async fn publish(
        self,
        publication: DatasetPublication,
    ) -> Result<CatalogScanStatus, CatalogCommandError> {
        self.commands.publish(publication).await
    }
}

impl CatalogCommandPort for AxumCatalogCommandAdapter {
    fn create_directory(
        &self,
        request: CatalogCreateDirectoryRequest,
    ) -> CatalogCommandFuture<CatalogDirectoryList> {
        let state = self.state.clone();
        Box::pin(async move {
            create_catalog_directory_transaction(state, request)
                .await
                .map_err(catalog_command_error_from_api)
        })
    }

    fn move_datasets(
        &self,
        request: CatalogMoveDatasetsRequest,
    ) -> CatalogCommandFuture<DatasetList> {
        let state = self.state.clone();
        Box::pin(async move {
            move_catalog_datasets_transaction(state, request)
                .await
                .map_err(catalog_command_error_from_api)
        })
    }

    fn rescan(
        &self,
        invalidate_features: bool,
        full_audit: bool,
        mode: CatalogScanMode,
    ) -> CatalogCommandFuture<CatalogScanStatus> {
        let state = self.state.clone();
        Box::pin(async move {
            rescan_datasets_impl(state, invalidate_features, full_audit, mode)
                .await
                .map_err(catalog_command_error_from_api)
        })
    }

    fn publish(&self, publication: DatasetPublication) -> CatalogCommandFuture<CatalogScanStatus> {
        let state = self.state.clone();
        Box::pin(async move {
            publish_catalog_path_transaction(state, publication)
                .await
                .map_err(catalog_command_error_from_api)
        })
    }
}

pub(crate) fn catalog_service(state: AppState) -> CatalogService {
    CatalogService::new(std::sync::Arc::new(AxumCatalogCommandAdapter { state }))
}

fn invalidate_publication_authority(
    state: &AppState,
    datasets: &[(String, PathBuf)],
    roots: &HashSet<PathBuf>,
    invalidate_features: bool,
) -> Result<Vec<(String, DatasetVersion)>, CanonicalApiError> {
    let mut versions = Vec::with_capacity(datasets.len());
    for (dataset, root) in datasets {
        let (_, version) = state
            .sessions
            .evict_dataset(dataset, root)
            .map_err(|message| {
                CanonicalApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("session and prepared-scene invalidation failed: {message}"),
                )
            })?;
        versions.push((dataset.clone(), version));
    }
    if invalidate_features {
        state.features.invalidate_roots(roots).map_err(|message| {
            CanonicalApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("feature cache invalidation failed: {message}"),
            )
        })?;
    }
    state
        .annotations
        .invalidate_roots(roots)
        .map_err(|message| {
            CanonicalApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("annotation cache invalidation failed: {message}"),
            )
        })?;
    Ok(versions)
}

#[derive(Debug)]
struct CatalogPublicationProof {
    publication_id: String,
    job_id: String,
    dataset_name: String,
    destination_root: PathBuf,
    discovered_source: PathBuf,
    source_revision: String,
    conflict_policy: newvolim_protocol::JobOutputConflictPolicy,
    /// Every identity introduced by this publication, proven before catalog mutation.
    identities: BTreeMap<String, PathBuf>,
    overlay_identities: BTreeMap<String, PathBuf>,
}

pub(crate) fn validate_publication_identities(
    current_datasets: &HashMap<String, PathBuf>,
    current_overlays: &HashMap<String, PathBuf>,
    proposed_datasets: &BTreeMap<String, PathBuf>,
    proposed_overlays: &BTreeMap<String, PathBuf>,
) -> Result<(), String> {
    for (name, proposed) in proposed_datasets {
        if let Some(existing) = current_datasets.get(name) {
            if existing != proposed {
                return Err(format!(
                    "catalog identity {name} already belongs to {}",
                    existing.display()
                ));
            }
        }
        match (current_overlays.get(name), proposed_overlays.get(name)) {
            (Some(existing), Some(proposed)) if existing == proposed => {}
            (Some(existing), _) => {
                return Err(format!(
                    "catalog overlay identity {name} already belongs to {}",
                    existing.display()
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Advance the generation of the immediate configured-root child containing a managed write.
/// Incremental discovery signs exactly this node, so deep chunk/metadata changes cannot remain
/// hidden behind an unchanged ancestor mtime.
pub(crate) fn mark_managed_catalog_generation(
    config: &crate::RegistryConfig,
    dataset_root: &Path,
) -> Result<(), String> {
    let root = config
        .sources
        .iter()
        .filter(|source| source.writable)
        .filter_map(|source| source.root.as_ref())
        .filter(|root| dataset_root.starts_with(root))
        .max_by_key(|root| root.components().count());
    let Some(root) = root else { return Ok(()) };
    let relative = dataset_root
        .strip_prefix(root)
        .map_err(|error| format!("resolve managed catalog generation root: {error}"))?;
    let Some(first) = relative.components().next() else {
        return Ok(());
    };
    let root = crate::filesystem_capability::RetainedDirectory::open(root)?;
    let child = root.descendant(Path::new(first.as_os_str()), false)?;
    child.write_child_atomic(
        std::ffi::OsStr::new(".rozt-generation"),
        format!("{}\n", unix_now_ms()).as_bytes(),
    )
}
pub(crate) async fn list_datasets(
    State(state): State<AppState>,
) -> Result<Json<DatasetList>, CanonicalApiError> {
    state.dataset_list().map(Json).map_err(Into::into)
}
/// Publication boundary for writers outside ROZT. NGFF metadata cannot reveal an in-place chunk
/// replacement, so external tools call this after atomically publishing pixel content.
pub(crate) async fn invalidate_dataset(
    State(state): State<AppState>,
    AxumPath(endpoints::DatasetPath { dataset }): AxumPath<endpoints::DatasetPath>,
) -> Result<Json<DatasetVersion>, CanonicalApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let changed = HashSet::from([root.clone()]);
    let authorities = [(dataset.clone(), root)];
    let version = invalidate_publication_authority(&state, &authorities, &changed, true)?
        .pop()
        .expect("one invalidated dataset")
        .1;
    Ok(Json(version))
}

fn catalog_source_root(
    state: &AppState,
    source_id: &str,
    require_writable: bool,
) -> Result<PathBuf, CanonicalApiError> {
    let source = state
        .registry_config
        .sources
        .iter()
        .find(|source| source.id == source_id)
        .ok_or_else(|| (StatusCode::NOT_FOUND, "unknown catalog source".into()))?;
    if require_writable && !source.writable {
        return Err(CanonicalApiError::new(
            StatusCode::FORBIDDEN,
            "catalog source is read-only".into(),
        ));
    }
    let root = source.root.as_ref().ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "this catalog source has no directory root".into(),
        )
    })?;
    root.canonicalize().map_err(|error| {
        CanonicalApiError::from((
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("open catalog root: {error}"),
        ))
    })
}

pub(crate) fn validate_catalog_components(components: &[String]) -> Result<(), CanonicalApiError> {
    if components.len() > 128 {
        return Err(CanonicalApiError::new(
            StatusCode::BAD_REQUEST,
            "directory path is too deep".into(),
        ));
    }
    for component in components {
        if component.is_empty()
            || component.len() > 255
            || component == "."
            || component == ".."
            || component.contains('/')
            || component.contains('\\')
            || component.chars().any(char::is_control)
        {
            return Err(CanonicalApiError::from((
                StatusCode::BAD_REQUEST,
                format!("invalid directory component {component:?}"),
            )));
        }
    }
    Ok(())
}

pub(crate) fn catalog_directory(
    root: &Path,
    components: &[String],
) -> Result<PathBuf, CanonicalApiError> {
    validate_catalog_components(components)?;
    let joined = components
        .iter()
        .fold(root.to_owned(), |path, part| path.join(part));
    let canonical = joined.canonicalize().map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            format!("destination directory does not exist: {error}"),
        )
    })?;
    if !canonical.starts_with(root) || !canonical.is_dir() {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "destination is outside the catalog root or is not a directory".into(),
        )));
    }
    if catalog_path_is_inside_zarr(root, &canonical) {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "destination is inside an OME-Zarr dataset".into(),
        )));
    }
    Ok(canonical)
}

fn is_zarr_container(path: &Path) -> bool {
    let named_zarr = path
        .file_name()
        .map(crate::catalog::discovery::os_catalog_identity)
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".zarr"));
    named_zarr
        || path.join("zarr.json").is_file()
        || path.join(".zgroup").is_file()
        || path.join(".zarray").is_file()
        || path.join(".zmetadata").is_file()
}

fn catalog_path_is_inside_zarr(root: &Path, path: &Path) -> bool {
    let mut current = path;
    while current != root {
        if is_zarr_container(current) {
            return true;
        }
        let Some(parent) = current.parent() else {
            break;
        };
        current = parent;
    }
    false
}

pub(crate) fn catalog_directories(root: &Path) -> Result<Vec<Vec<String>>, String> {
    let mut directories = Vec::new();
    catalog_directory_branch(root, root, 0, &mut directories)?;
    directories.sort();
    Ok(directories)
}

/// Return whether this branch is useful as catalog structure: it contains an OME-Zarr dataset or
/// an actually empty destination. Directories containing only unrelated files are deliberately not
/// offered by the move picker.
fn catalog_directory_branch(
    root: &Path,
    directory: &Path,
    depth: usize,
    directories: &mut Vec<Vec<String>>,
) -> Result<bool, String> {
    if depth > 128 {
        return Ok(false);
    }
    let children = match std::fs::read_dir(directory) {
        Ok(children) => children,
        Err(error) if directory == root => return Err(error.to_string()),
        Err(_) => return Ok(false),
    };
    let mut has_entry = false;
    let mut relevant_descendant = false;
    for child in children {
        let child = child.map_err(|error| error.to_string())?;
        has_entry = true;
        let kind = child.file_type().map_err(|error| error.to_string())?;
        if !kind.is_dir() || kind.is_symlink() {
            continue;
        }
        let path = child.path();
        let Some(name) = path
            .file_name()
            .map(crate::catalog::discovery::os_catalog_identity)
        else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if is_zarr_container(&path) {
            relevant_descendant = true;
            continue;
        }
        relevant_descendant |= catalog_directory_branch(root, &path, depth + 1, directories)?;
    }

    let relevant = !has_entry || relevant_descendant;
    if relevant && directory != root {
        let relative = directory
            .strip_prefix(root)
            .map_err(|error| error.to_string())?;
        directories.push(
            relative
                .components()
                .map(|component| {
                    crate::catalog::discovery::os_catalog_identity(component.as_os_str())
                })
                .collect(),
        );
        if directories.len() >= 100_000 {
            return Err("catalog contains more than 100,000 directories".into());
        }
    }
    Ok(relevant)
}

pub(crate) async fn list_catalog_directories(
    State(state): State<AppState>,
    AxumPath(endpoints::CatalogSourcePath { source }): AxumPath<endpoints::CatalogSourcePath>,
) -> Result<Json<CatalogDirectoryList>, CanonicalApiError> {
    let root = catalog_source_root(&state, &source, false)?;
    let listed = scoped_blocking(move || catalog_directories(&root))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "directory listing task failed".into(),
            )
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(CatalogDirectoryList {
        source_id: source,
        directories: listed,
    }))
}

pub(crate) async fn create_catalog_directory(
    State(state): State<AppState>,
    Json(request): Json<CatalogCreateDirectoryRequest>,
) -> Result<Json<CatalogDirectoryList>, CanonicalApiError> {
    catalog_service(state)
        .create_directory(request)
        .await
        .map(Json)
        .map_err(catalog_command_error_to_api)
}

async fn create_catalog_directory_transaction(
    state: AppState,
    request: CatalogCreateDirectoryRequest,
) -> Result<CatalogDirectoryList, CanonicalApiError> {
    validate_catalog_components(std::slice::from_ref(&request.name))?;
    let root = catalog_source_root(&state, &request.source_id, true)?;
    let parent = catalog_directory(&root, &request.parent)?;
    let _gate = state.catalog_scan.gate.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "catalog mutation gate failed".into(),
        )
    })?;
    let capability = crate::filesystem_capability::RetainedDirectory::open(&root)
        .and_then(|root_capability| {
            let relative = parent
                .strip_prefix(&root)
                .map_err(|_| "catalog parent escapes its retained root".to_owned())?;
            root_capability.descendant(relative, false)
        })
        .map_err(|message| CanonicalApiError::new(StatusCode::BAD_REQUEST, message))?;
    if capability
        .child_exists(std::ffi::OsStr::new(&request.name))
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?
    {
        return Err(CanonicalApiError::new(
            StatusCode::CONFLICT,
            "directory already exists".into(),
        ));
    }
    capability
        .create_child_directory(std::ffi::OsStr::new(&request.name))
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("create directory: {error}"),
            )
        })?;
    let directories = catalog_directories(&root)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(CatalogDirectoryList {
        source_id: request.source_id,
        directories,
    })
}

use crate::catalog::storage::{
    commit_catalog_move, finish_catalog_move_journal, prepare_catalog_move,
};

fn spawn_catalog_move_reconciliation(state: AppState, root: PathBuf, journal_path: PathBuf) {
    tokio::spawn(async move {
        let mut attempts = 0_u32;
        loop {
            match catalog_service(state.clone())
                .rescan_now(true, false, CatalogScanMode::Publication)
                .await
            {
                Ok(_) => {
                    let path = journal_path.clone();
                    let retained_root = root.clone();
                    match scoped_blocking(move || {
                        finish_catalog_move_journal(&retained_root, &path)
                    })
                    .await
                    {
                        Ok(Ok(())) => return,
                        Ok(Err(error)) => eprintln!(
                            "catalog move reconciled but journal retirement failed: {error}"
                        ),
                        Err(error) => {
                            eprintln!("catalog move journal retirement task failed: {error}")
                        }
                    }
                }
                Err(error) => eprintln!(
                    "catalog move reconciliation attempt {} failed: {}",
                    attempts.saturating_add(1),
                    error.into_message()
                ),
            }
            attempts = attempts.saturating_add(1);
            let delay_ms = 500_u64.saturating_mul(1_u64 << attempts.min(5)).min(10_000);
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        }
    });
}

pub(crate) async fn move_catalog_datasets(
    State(state): State<AppState>,
    Json(request): Json<CatalogMoveDatasetsRequest>,
) -> Result<Json<DatasetList>, CanonicalApiError> {
    catalog_service(state)
        .move_datasets(request)
        .await
        .map(Json)
        .map_err(catalog_command_error_to_api)
}

async fn move_catalog_datasets_transaction(
    state: AppState,
    request: CatalogMoveDatasetsRequest,
) -> Result<DatasetList, CanonicalApiError> {
    if request.datasets.is_empty() || request.datasets.len() > 10_000 {
        return Err(CanonicalApiError::from((
            StatusCode::BAD_REQUEST,
            "select between one and 10,000 datasets".into(),
        )));
    }
    let root = catalog_source_root(&state, &request.source_id, true)?;
    let destination = catalog_directory(&root, &request.destination)?;
    let snapshot = state.catalog_snapshot()?;
    let entries = snapshot.entries.clone();
    let datasets = snapshot.datasets.clone();
    let mut sources = Vec::<PathBuf>::new();
    for name in &request.datasets {
        let entry = entries
            .iter()
            .find(|entry| &entry.name == name)
            .ok_or_else(|| (StatusCode::NOT_FOUND, format!("unknown dataset {name}")))?;
        if entry.source_id != request.source_id || entry.overlay_of.is_some() {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("dataset {name} is not a movable image in this source"),
            )
                .into());
        }
        let source = datasets
            .get(name)
            .ok_or_else(|| {
                (
                    StatusCode::NOT_FOUND,
                    format!("dataset {name} is unavailable"),
                )
            })?
            .canonicalize()
            .map_err(|error| {
                CanonicalApiError::new(
                    StatusCode::BAD_REQUEST,
                    format!("open {name}: {error}").into(),
                )
            })?;
        if source == root || !source.starts_with(&root) {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("dataset {name} is not contained by its catalog root"),
            )
                .into());
        }
        let mut ancestor = source.parent();
        while let Some(path) = ancestor {
            if path == root {
                break;
            }
            if is_zarr_container(path) {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("dataset {name} is an image group inside another Zarr container"),
                )
                    .into());
            }
            ancestor = path.parent();
        }
        if !sources.contains(&source) {
            sources.push(source);
        }
    }
    for (index, left) in sources.iter().enumerate() {
        if sources
            .iter()
            .enumerate()
            .any(|(other, right)| index != other && right.starts_with(left))
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "selection contains nested dataset directories".into(),
            )
                .into());
        }
        if destination.starts_with(left) {
            return Err((
                StatusCode::BAD_REQUEST,
                "cannot move a dataset into itself".into(),
            )
                .into());
        }
    }
    let mut targets = HashSet::new();
    let mut pairs = Vec::new();
    for source in sources {
        let file_name = source.file_name().ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "dataset has no directory name".into(),
            )
        })?;
        let target = destination.join(file_name);
        if target == source {
            return Err((
                StatusCode::CONFLICT,
                "dataset is already in that directory".into(),
            )
                .into());
        }
        if target.exists() || !targets.insert(target.clone()) {
            return Err((
                StatusCode::CONFLICT,
                format!(
                    "destination already contains {}",
                    file_name.to_string_lossy()
                ),
            )
                .into());
        }
        pairs.push((source, target));
    }
    let mutation_gate = state.catalog_scan.gate.clone();
    let move_root = root.clone();
    let journal_path = scoped_blocking(move || {
        let _gate = mutation_gate
            .lock()
            .map_err(|_| "catalog mutation gate failed".to_owned())?;
        let (path, mut journal) = prepare_catalog_move(&move_root, &pairs)?;
        commit_catalog_move(&move_root, &pairs, &path, &mut journal)?;
        Ok::<_, String>(path)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "dataset move task failed".into(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    if let Err(error) = catalog_service(state.clone())
        .rescan_now(true, false, CatalogScanMode::Publication)
        .await
    {
        spawn_catalog_move_reconciliation(state.clone(), root.clone(), journal_path.clone());
        return Err(CanonicalApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "dataset move committed; catalog reconciliation is pending and the move must not be retried: {}",
                error.into_message()
            ),
        ));
    }
    scoped_blocking(move || finish_catalog_move_journal(&root, &journal_path))
        .await
        .map_err(|message| {
            CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message.to_string())
        })?
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    state.dataset_list().map_err(Into::into)
}

pub(crate) async fn refresh_dataset_metadata_catalog(
    State(state): State<AppState>,
) -> Result<Json<DatasetList>, CanonicalApiError> {
    let worker_state = state.clone();
    scoped_blocking(move || {
        let _gate = worker_state.catalog_scan.gate.lock().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog gate failed".into(),
            )
        })?;
        let current = worker_state.catalog_snapshot()?;
        let datasets = current.datasets.clone();
        let mut entries = current.entries.clone();
        hydrate_dataset_metadata(
            &mut entries,
            &datasets,
            &worker_state.registry_config.catalog_index,
            true,
        );
        let mut next = (*current).clone();
        next.entries = entries;
        next.revision = current.revision.saturating_add(1);
        persist_catalog_generation(&worker_state, &next).map_err(|message| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("persist metadata catalog: {message}"),
            )
        })?;
        worker_state.install_catalog(next)?;
        if let Ok(mut status) = worker_state.catalog_scan.status.write() {
            status.catalog_revision = current.revision.saturating_add(1);
        }
        worker_state.dataset_list().map(Json)
    })
    .await
    .map_err(|error| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
    .map_err(Into::into)
}

pub(crate) async fn list_plates(
    State(state): State<AppState>,
) -> Result<Json<Vec<PlateListEntry>>, CanonicalApiError> {
    let snapshot = state.catalog_snapshot()?;
    Ok(Json(
        snapshot
            .plates
            .records
            .iter()
            .map(|record| record.summary.clone())
            .collect(),
    ))
}

pub(crate) async fn get_plate(
    State(state): State<AppState>,
    AxumPath(endpoints::PlatePath { id }): AxumPath<endpoints::PlatePath>,
) -> Result<Json<PlateDetail>, CanonicalApiError> {
    let snapshot = state.catalog_snapshot()?;
    let record = snapshot
        .plates
        .records
        .iter()
        .find(|record| record.summary.id == id)
        .cloned()
        .ok_or_else(|| {
            CanonicalApiError::from((StatusCode::NOT_FOUND, "unknown plate".to_owned()))
        })?;
    if let Some(detail) = record.detail {
        return Ok(Json(detail));
    }
    let datasets = snapshot.datasets.clone();
    let overlays = snapshot.overlays.clone();
    let computed = record.clone();
    let detail = scoped_blocking(move || plate_detail(&computed, &datasets, &overlays))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "plate detail task failed".to_owned(),
            )
        })?;
    let _gate = state.catalog_scan.gate.lock().map_err(|_| {
        CanonicalApiError::from((
            StatusCode::INTERNAL_SERVER_ERROR,
            "catalog mutation gate failed".to_owned(),
        ))
    })?;
    let current = state.catalog_snapshot()?;
    let mut next = (*current).clone();
    if let Some(record) = next
        .plates
        .records
        .iter_mut()
        .find(|record| record.summary.id == id)
    {
        record.detail = Some(detail.clone());
    }
    state.install_catalog(next)?;
    Ok(Json(detail))
}

use crate::plates::detail::plate_detail;

pub(crate) async fn catalog_scan_status(
    State(state): State<AppState>,
) -> Result<Json<CatalogScanStatus>, CanonicalApiError> {
    Ok(Json(state.catalog_scan.status()))
}

pub(crate) fn mark_catalog_scan_failed(state: &AppState, message: String) {
    if let Ok(mut status) = state.catalog_scan.status.write() {
        let now = unix_now_ms();
        status.running = false;
        status.phase = "failed".into();
        status.completed_at_ms = Some(now);
        status.elapsed_ms = status
            .started_at_ms
            .map(|started| now.saturating_sub(started));
        status.error = Some(message);
    }
}

pub(crate) async fn rescan_datasets(
    State(state): State<AppState>,
    Query(query): Query<newvolim_api_contracts::endpoints::CatalogRescanQuery>,
) -> Result<(StatusCode, Json<CatalogScanStatus>), CanonicalApiError> {
    let now = unix_now_ms();
    let scheduled_full = state
        .catalog_scan
        .status()
        .next_full_audit_due_ms
        .is_none_or(|due| due <= now);
    let full_audit = query.full || scheduled_full;
    let mode = if full_audit {
        CatalogScanMode::FullAudit
    } else {
        CatalogScanMode::Incremental
    };
    {
        let mut status = state.catalog_scan.status.write().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog scan lock failed".into(),
            )
        })?;
        if status.running {
            return Ok((StatusCode::ACCEPTED, Json(status.clone())));
        }
        status.running = true;
        status.mode = mode;
        status.phase = "queued".into();
        status.started_at_ms = Some(now);
        status.completed_at_ms = None;
        status.elapsed_ms = None;
        status.error = None;
    }
    let worker = state.clone();
    tokio::spawn(async move {
        if let Err(error) = catalog_service(worker.clone())
            .rescan_now(true, full_audit, mode)
            .await
        {
            mark_catalog_scan_failed(&worker, error.into_message());
        }
    });
    Ok((StatusCode::ACCEPTED, Json(state.catalog_scan.status())))
}

pub(crate) fn catalog_candidate_is_installable(partial_errors: &[String]) -> bool {
    partial_errors.is_empty()
}

pub(crate) async fn rescan_datasets_impl(
    scan_state: AppState,
    invalidate_features: bool,
    full_audit: bool,
    mode: CatalogScanMode,
) -> Result<CatalogScanStatus, CanonicalApiError> {
    let task_state = scan_state.clone();
    let result = scoped_blocking(move || {
        let _gate = task_state.catalog_scan.gate.lock().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog gate failed".into(),
            )
        })?;
        if let Ok(mut status) = task_state.catalog_scan.status.write() {
            status.phase = "discovering".into();
        }
        let scan_state = &task_state;
        let config = &scan_state.registry_config;
        let (datasets, overlays, plate_catalog, manifests, partial_errors) =
            build_incremental_registry(config, full_audit).map_err(|error| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
            })?;
        // A candidate assembled without one of its configured sources is not a catalog
        // generation.  Installing it would turn a transient mount/network failure into durable
        // dataset deletion.  Retain the complete live/persisted generation and expose the partial
        // observation only through scan status; a later successful scan advances atomically.
        if !catalog_candidate_is_installable(&partial_errors) {
            let now = unix_now_ms();
            let retained = scan_state.catalog_snapshot()?;
            let mut partial = scan_state.catalog_scan.status();
            partial.running = false;
            partial.mode = mode;
            partial.phase = "partial".into();
            partial.completed_at_ms = Some(now);
            partial.elapsed_ms = partial
                .started_at_ms
                .map(|started| now.saturating_sub(started));
            partial.datasets = retained.datasets.len();
            partial.authoritative = false;
            partial.error = Some(format!(
                "partial catalog scan retained the previous generation; unavailable sources: {}",
                partial_errors.join("; ")
            ));
            *scan_state.catalog_scan.status.write().map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "catalog scan lock failed".into(),
                )
            })? = partial.clone();
            return Ok(partial);
        }
        let collections = config
            .collections
            .generation_from_manifests(&manifests)
            .map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })?;
        if let Ok(mut status) = scan_state.catalog_scan.status.write() {
            status.phase = "metadata".into();
        }
        let mut entries = with_overlay_entries(
            dataset_list_entries(&datasets, &config.sources),
            &datasets,
            &overlays,
            &config.sources,
        );
        let (metadata_reused, metadata_loaded) =
            hydrate_dataset_metadata(&mut entries, &datasets, &config.catalog_index, full_audit);
        let old_catalog = scan_state.catalog_snapshot()?;
        let old_datasets = old_catalog.datasets.clone();
        let old_overlays = old_catalog.overlays.clone();
        let fingerprints = datasets
            .iter()
            .filter_map(|(name, root)| {
                zarr_metadata_revision(root)
                    .ok()
                    .map(|fingerprint| (name.clone(), fingerprint))
            })
            .collect::<HashMap<_, _>>();
        let feature_root = |name: &str,
                            dataset_map: &HashMap<String, PathBuf>,
                            overlay_map: &HashMap<String, PathBuf>| {
            overlay_map
                .get(name)
                .or_else(|| dataset_map.get(name))
                .cloned()
        };
        let mut changed_roots = HashSet::new();
        let mut changed_datasets = Vec::new();
        for name in old_datasets
            .keys()
            .chain(datasets.keys())
            .collect::<HashSet<_>>()
        {
            let old = feature_root(name, &old_datasets, &old_overlays);
            let new = feature_root(name, &datasets, &overlays);
            if dataset_publication_changed(
                name,
                &old_datasets,
                &datasets,
                &old_catalog.fingerprints,
                &fingerprints,
            ) {
                changed_roots.extend(old);
                changed_roots.extend(new);
                if let Some(root) = old_datasets.get(name).or_else(|| datasets.get(name)) {
                    changed_datasets.push((name.clone(), root.clone()));
                }
            }
        }
        let revision = scan_state
            .catalog_scan
            .status()
            .catalog_revision
            .saturating_add(1);
        let persisted =
            persisted_catalog_snapshot(&datasets, &overlays, &entries, &plate_catalog, &manifests);
        config
            .catalog_index
            .save_snapshot(revision, unix_now_ms(), &persisted)
            .map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })?;
        let dataset_count = datasets.len();
        // Retire every authority derived from the previous catalog before the replacement
        // snapshot becomes observable.
        invalidate_publication_authority(
            scan_state,
            &changed_datasets,
            &changed_roots,
            invalidate_features,
        )?;
        scan_state.install_catalog(LiveCatalogSnapshot {
            identity: CatalogIdentityIndex::default(),
            datasets,
            overlays,
            fingerprints,
            entries,
            plates: plate_catalog,
            collections,
            revision,
        })?;
        let now = unix_now_ms();
        let mut completed = scan_state.catalog_scan.status();
        completed.catalog_revision = revision;
        completed.running = false;
        completed.mode = mode;
        completed.phase = "complete".into();
        completed.completed_at_ms = Some(now);
        completed.elapsed_ms = completed
            .started_at_ms
            .map(|started| now.saturating_sub(started));
        completed.datasets = dataset_count;
        completed.metadata_reused = metadata_reused;
        completed.metadata_loaded = metadata_loaded;
        completed.error = None;
        match mode {
            CatalogScanMode::FullAudit => {
                completed.authoritative = true;
                completed.last_full_audit_ms = Some(now);
                completed.next_full_audit_due_ms = Some(now.saturating_add(24 * 60 * 60 * 1_000));
            }
            CatalogScanMode::Incremental => completed.authoritative = false,
            CatalogScanMode::Publication => {}
        }
        *scan_state.catalog_scan.status.write().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog scan lock failed".into(),
            )
        })? = completed.clone();
        Ok(completed)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "dataset rescan task failed".into(),
        )
    })?;
    result
}

pub(crate) fn dataset_publication_changed(
    name: &str,
    old_datasets: &HashMap<String, PathBuf>,
    new_datasets: &HashMap<String, PathBuf>,
    old_fingerprints: &HashMap<String, String>,
    new_fingerprints: &HashMap<String, String>,
) -> bool {
    old_datasets.get(name) != new_datasets.get(name)
        || old_fingerprints.get(name) != new_fingerprints.get(name)
}

async fn publish_catalog_path_transaction(
    state: AppState,
    publication: DatasetPublication,
) -> Result<CatalogScanStatus, CanonicalApiError> {
    let task_state = state.clone();
    scoped_blocking(move || {
        let _gate = task_state.catalog_scan.gate.lock().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog gate failed".into(),
            )
        })?;
        let root = task_state
            .registry_config
            .policy
            .authorize(&publication.root)
            .map_err(|error| CanonicalApiError::new(StatusCode::BAD_REQUEST, error.to_string()))?;
        mark_managed_catalog_generation(&task_state.registry_config, &root).map_err(|message| {
            CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
        })?;
        let source = task_state
            .registry_config
            .sources
            .iter()
            .filter(|source| {
                source
                    .root
                    .as_ref()
                    .is_some_and(|source_root| root.starts_with(source_root))
            })
            .max_by_key(|source| {
                source
                    .root
                    .as_ref()
                    .map_or(0, |root| root.components().count())
            })
            .cloned()
            .ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    "published dataset is outside every catalog source".into(),
                )
            })?;
        if let Some(source_root) = source.root.as_ref() {
            let cached_subtree = root
                .strip_prefix(source_root)
                .ok()
                .and_then(|relative| relative.components().next())
                .and_then(|component| match component {
                    Component::Normal(name) => Some(source_root.join(name)),
                    _ => None,
                });
            if let Some(cached_subtree) = cached_subtree {
                task_state
                    .registry_config
                    .catalog_index
                    .remove_subtree(&source.id, &cached_subtree)
                    .map_err(|message| {
                        CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
                    })?;
            }
        }
        if let Ok(mut status) = task_state.catalog_scan.status.write() {
            status.phase = "publishing".into();
        }
        let discovered = walk_catalog_subtree(&root, &source).map_err(|error| {
            CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
        })?;
        let declared = discovered
            .datasets
            .iter()
            .filter(|path| *path == &root)
            .map(|path| path.clone())
            .chain(
                discovered
                    .overlays
                    .iter()
                    .filter(|overlay| overlay.root == root)
                    .map(|overlay| overlay.source.clone()),
            )
            .collect::<Vec<_>>();
        if declared.len() != 1 {
            return Err(CanonicalApiError::new(
                StatusCode::CONFLICT,
                format!(
                    "published output must declare exactly one image or overlay at its destination; found {}",
                    declared.len()
                ),
            ));
        }
        let discovered_source = task_state
            .registry_config
            .policy
            .authorize(&declared[0])
            .map_err(|error| CanonicalApiError::new(StatusCode::BAD_REQUEST, error.to_string()))?;
        let source_revision = zarr_metadata_revision(&discovered_source).map_err(|message| {
            CanonicalApiError::new(
                StatusCode::CONFLICT,
                format!("published image has no stable scientific revision: {message}"),
            )
        })?;
        let current_catalog = task_state.catalog_snapshot()?;
        // Derive the complete identity set before touching a catalog generation. Nested images
        // and overlays are just as authoritative as the requested top-level alias.
        let single_dataset = discovered.datasets.len() == 1;
        let mut proposed_datasets = BTreeMap::<String, PathBuf>::new();
        let mut proposed_overlays = BTreeMap::<String, PathBuf>::new();
        for path in &discovered.datasets {
            let name = if path == &root || single_dataset {
                publication.dataset_name.clone()
            } else {
                unified_dataset_name(&task_state.registry_config, &source, path)
            };
            if proposed_datasets.insert(name.clone(), path.clone()).is_some() {
                return Err(CanonicalApiError::new(
                    StatusCode::CONFLICT,
                    format!("publication derives duplicate catalog identity {name}"),
                ));
            }
        }
        for overlay in &discovered.overlays {
            let name = if overlay.root == root {
                publication.dataset_name.clone()
            } else {
                unified_dataset_name(&task_state.registry_config, &source, &overlay.root)
            };
            let image = task_state
                .registry_config
                .policy
                .authorize(&overlay.source)
                .map_err(|error| {
                    CanonicalApiError::new(StatusCode::BAD_REQUEST, error.to_string())
                })?;
            if proposed_datasets.insert(name.clone(), image).is_some()
                || proposed_overlays
                    .insert(name.clone(), overlay.root.clone())
                    .is_some()
            {
                return Err(CanonicalApiError::new(
                    StatusCode::CONFLICT,
                    format!("publication derives duplicate catalog identity {name}"),
                ));
            }
        }
        validate_publication_identities(
            &current_catalog.datasets,
            &current_catalog.overlays,
            &proposed_datasets,
            &proposed_overlays,
        )
        .map_err(|message| CanonicalApiError::new(StatusCode::CONFLICT, message))?;
        let proof = CatalogPublicationProof {
            publication_id: publication.publication_id.clone(),
            job_id: publication.job_id.clone(),
            dataset_name: publication.dataset_name.clone(),
            destination_root: root.clone(),
            discovered_source,
            source_revision,
            conflict_policy: publication.conflict_policy,
            identities: proposed_datasets.clone(),
            overlay_identities: proposed_overlays.clone(),
        };
        if proof.publication_id != proof.job_id
            || proof.dataset_name != publication.dataset_name
            || proof.destination_root != root
            || proof.discovered_source != declared[0]
            || proof.source_revision.is_empty()
            || proof.identities.is_empty()
            || proof
                .overlay_identities
                .keys()
                .any(|name| !proof.identities.contains_key(name))
        {
            return Err(CanonicalApiError::new(
                StatusCode::CONFLICT,
                "catalog publication proof is internally inconsistent".into(),
            ));
        }
        let _conflict_policy = proof.conflict_policy;
        let mut datasets = current_catalog.datasets.clone();
        let mut overlays = current_catalog.overlays.clone();
        let mut fingerprints = current_catalog.fingerprints.clone();
        let published_identities = proposed_datasets;
        datasets.extend(published_identities.clone());
        overlays.extend(proposed_overlays);
        // Publication is the atomic content boundary. Invalidate old readers and persist a new
        // generation before the catalog exposes the replacement path.
        for (name, path) in &published_identities {
            if let Ok(fingerprint) = zarr_metadata_revision(path) {
                fingerprints.insert(name.clone(), fingerprint);
            }
        }
        let mut plate_catalog = current_catalog.plates.clone();
        for record in discovered.plates {
            plate_catalog
                .records
                .retain(|existing| existing.directory != record.directory);
            plate_catalog.records.push(record);
        }
        plate_catalog
            .records
            .sort_by(|left, right| left.summary.path.cmp(&right.summary.path));
        let collections = current_catalog
            .collections
            .generation_with_upserts(&discovered.collection_manifests)
            .map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })?;
        let old_entries = current_catalog.entries.clone();
        let old_metadata = old_entries
            .iter()
            .filter_map(|entry| {
                entry
                    .metadata
                    .clone()
                    .map(|metadata| (entry.name.clone(), (entry.absolute_path.clone(), metadata)))
            })
            .collect::<HashMap<_, _>>();
        let mut entries = with_overlay_entries(
            dataset_list_entries(&datasets, &task_state.registry_config.sources),
            &datasets,
            &overlays,
            &task_state.registry_config.sources,
        );
        for entry in &mut entries {
            if let Some((path, metadata)) = old_metadata.get(&entry.name) {
                if path == &entry.absolute_path {
                    entry.metadata = Some(metadata.clone());
                }
            }
        }
        let carried_metadata = entries
            .iter()
            .filter(|entry| entry.metadata.is_some())
            .count();
        let (cached_metadata, metadata_loaded) = hydrate_dataset_metadata(
            &mut entries,
            &datasets,
            &task_state.registry_config.catalog_index,
            false,
        );
        let mut manifests = task_state
            .registry_config
            .catalog_index
            .load_snapshot::<PersistedCatalogSnapshot>()
            .ok()
            .flatten()
            .map(|(_, snapshot)| snapshot.collection_manifests)
            .unwrap_or_default();
        manifests.extend(discovered.collection_manifests);
        manifests.sort_unstable();
        manifests.dedup();
        let revision = task_state
            .catalog_scan
            .status()
            .catalog_revision
            .saturating_add(1);
        let persisted =
            persisted_catalog_snapshot(&datasets, &overlays, &entries, &plate_catalog, &manifests);
        task_state
            .registry_config
            .catalog_index
            .save_snapshot(revision, unix_now_ms(), &persisted)
            .map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })?;
        let published_authorities = published_identities.into_iter().collect::<Vec<_>>();
        invalidate_publication_authority(
            &task_state,
            &published_authorities,
            &HashSet::from([root.clone()]),
            true,
        )?;
        let dataset_count = datasets.len();
        task_state.install_catalog(LiveCatalogSnapshot {
            identity: CatalogIdentityIndex::default(),
            datasets,
            overlays,
            fingerprints,
            entries,
            plates: plate_catalog,
            collections,
            revision,
        })?;
        let now = unix_now_ms();
        let mut completed = task_state.catalog_scan.status();
        completed.catalog_revision = revision;
        completed.running = false;
        completed.mode = CatalogScanMode::Publication;
        completed.phase = "complete".into();
        completed.completed_at_ms = Some(now);
        completed.elapsed_ms = completed
            .started_at_ms
            .map(|started| now.saturating_sub(started));
        completed.datasets = dataset_count;
        completed.metadata_reused = carried_metadata.saturating_add(cached_metadata);
        completed.metadata_loaded = metadata_loaded;
        completed.error = None;
        *task_state.catalog_scan.status.write().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog scan lock failed".into(),
            )
        })? = completed.clone();
        Ok(completed)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "catalog publication task failed".into(),
        )
    })?
}

type RestoredCatalog = (
    HashMap<String, PathBuf>,
    HashMap<String, PathBuf>,
    Vec<DatasetListEntry>,
    PlateCatalog,
    Vec<PathBuf>,
);

pub(crate) fn restore_persisted_catalog(
    snapshot: PersistedCatalogSnapshot,
    policy: &LocalSourcePolicy,
) -> Result<RestoredCatalog, String> {
    let load_paths = |paths: BTreeMap<String, String>| -> HashMap<String, PathBuf> {
        paths
            .into_iter()
            .filter_map(|(name, path)| {
                is_dataset_name(&name)
                    .then(|| policy.authorize(path).ok())
                    .flatten()
                    .filter(|path| path.is_dir())
                    .map(|path| (name, path))
            })
            .collect()
    };
    let datasets = load_paths(snapshot.datasets);
    if datasets.is_empty() {
        return Err("persistent catalog contains no authorized datasets".into());
    }
    let overlays = load_paths(snapshot.overlays)
        .into_iter()
        .filter(|(name, _)| datasets.contains_key(name))
        .collect();
    let available = datasets.keys().collect::<HashSet<_>>();
    let entries = snapshot
        .entries
        .into_iter()
        .filter(|entry| available.contains(&entry.name))
        .collect();
    let manifests = snapshot
        .collection_manifests
        .into_iter()
        .filter_map(|path| policy.authorize(path).ok())
        .filter(|path| path.is_file())
        .collect();
    Ok((datasets, overlays, entries, snapshot.plates, manifests))
}

fn persisted_catalog_snapshot(
    datasets: &HashMap<String, PathBuf>,
    overlays: &HashMap<String, PathBuf>,
    entries: &[DatasetListEntry],
    plates: &PlateCatalog,
    manifests: &[PathBuf],
) -> PersistedCatalogSnapshot {
    let mut identity_records = CatalogIdentityIndex::build(datasets, overlays)
        .map(|index| {
            index
                .by_id
                .into_iter()
                .map(
                    |(id, (legacy_name, image_path, feature_path))| PersistedDatasetIdentity {
                        id,
                        legacy_name,
                        image_path: image_path.display().to_string(),
                        feature_path: feature_path.display().to_string(),
                    },
                )
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    identity_records.sort_by(|left, right| left.id.cmp(&right.id));
    PersistedCatalogSnapshot {
        identity_records,
        datasets: datasets
            .iter()
            .map(|(name, path)| (name.clone(), path.display().to_string()))
            .collect(),
        overlays: overlays
            .iter()
            .map(|(name, path)| (name.clone(), path.display().to_string()))
            .collect(),
        entries: entries.to_vec(),
        plates: plates.clone(),
        collection_manifests: manifests.to_vec(),
    }
}

pub(crate) fn persist_catalog_generation(
    state: &AppState,
    live: &LiveCatalogSnapshot,
) -> Result<(), String> {
    let manifests = live.collections.manifest_paths()?;
    let snapshot = persisted_catalog_snapshot(
        &live.datasets,
        &live.overlays,
        &live.entries,
        &live.plates,
        &manifests,
    );
    state
        .registry_config
        .catalog_index
        .save_snapshot(live.revision, unix_now_ms(), &snapshot)
}
