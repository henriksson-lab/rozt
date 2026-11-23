use crate::app_state::CatalogRouteState;
use crate::http::error::CanonicalApiError;
use crate::server_services::scoped_blocking;
use axum::{
    extract::{Path as AxumPath, State},
    http::StatusCode,
    Json,
};
use newvolim_api_contracts::domains::catalog as endpoints;
use newvolim_protocol::{CatalogCreateDirectoryRequest, CatalogDirectoryList};
use std::path::{Path, PathBuf};

pub(super) fn catalog_source_root(
    state: &CatalogRouteState,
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

pub(super) fn is_zarr_container(path: &Path) -> bool {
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
        // These components are navigation/move targets, not opaque catalog identity keys.
        // Keep actual UTF-8 names (including spaces and literal percent signs) unchanged so
        // they agree with DatasetListEntry.path and round-trip through catalog_directory.
        // The JSON navigation API cannot address non-UTF8 paths: omit those destinations
        // rather than showing an encoded or lossy alias of a different on-disk directory.
        if let Some(components) = relative
            .components()
            .map(|component| component.as_os_str().to_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
        {
            directories.push(components);
        }
        if directories.len() >= 100_000 {
            return Err("catalog contains more than 100,000 directories".into());
        }
    }
    Ok(relevant)
}

pub(crate) async fn list_catalog_directories(
    State(state): State<CatalogRouteState>,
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
    State(state): State<CatalogRouteState>,
    Json(request): Json<CatalogCreateDirectoryRequest>,
) -> Result<Json<CatalogDirectoryList>, CanonicalApiError> {
    create_catalog_directory_transaction(state, request)
        .await
        .map(Json)
}

pub(super) async fn create_catalog_directory_transaction(
    state: CatalogRouteState,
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
