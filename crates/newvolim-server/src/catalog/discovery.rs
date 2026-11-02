use std::{
    collections::{HashMap, HashSet},
    io::BufReader,
    path::{Component, Path, PathBuf},
    sync::{atomic::Ordering, Mutex},
};

use newvolim_io::LocalSourcePolicy;
use newvolim_protocol::{DatasetListEntry, PlateListEntry};
use sha2::Digest;
use sha2::Sha256;

use crate::{
    catalog::{
        index::CatalogIndex,
        model::{
            DiscoveredOverlay, GroupFacts, NgffNodeClassifier, NgffNodeKind,
            UnifiedCatalogDiscovery,
        },
    },
    config::{CatalogSourceConfig, RegistryConfig},
    dataset::metadata::catalog_metadata,
    dataset_identity, image_group,
    jobs::store::model::JobOutputRoot,
    plates::model::{PlateCatalog, PlateRecord},
};

pub(crate) fn overlay_authorization_failure_is_partial(
    error: &newvolim_io::SourcePolicyError,
) -> bool {
    matches!(error, newvolim_io::SourcePolicyError::Io(_))
}

/// Reversible, byte-stable identity text for filesystem names.  Display strings may be lossy,
/// but catalog keys must never alias two distinct non-UTF8 paths or silently omit one.
pub(crate) fn os_catalog_identity(value: &std::ffi::OsStr) -> String {
    let mut encoded = String::new();
    for byte in value.as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.') {
            encoded.push(*byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

pub(crate) fn path_catalog_identity(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(value) => Some(os_catalog_identity(value)),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

pub(crate) fn parse_dataset_registry(
    entries: Vec<String>,
    directories: Vec<PathBuf>,
    output_roots: &[JobOutputRoot],
    policy: &LocalSourcePolicy,
) -> Result<HashMap<String, PathBuf>, Box<dyn std::error::Error>> {
    let mut datasets = HashMap::new();
    for entry in entries {
        let (name, path) = entry
            .split_once('=')
            .ok_or("--dataset must use NAME=PATH")?;
        if !is_dataset_name(name) {
            return Err(format!("invalid browser dataset name: {name}").into());
        }
        let path = policy.authorize(path)?;
        if datasets.insert(name.to_owned(), path).is_some() {
            return Err(format!("duplicate browser dataset name: {name}").into());
        }
    }
    let explicitly_registered = datasets.values().cloned().collect::<Vec<_>>();
    let mut scanned_directories = Vec::with_capacity(directories.len());
    for directory in directories {
        let directory = policy.authorize(directory)?;
        scanned_directories.push(directory.clone());
        let discovered = discover_datasets(&directory)?;
        for path in discovered {
            if explicitly_registered.contains(&path) {
                continue;
            }
            let name = discovered_dataset_name(&directory, &path);
            if let Some(previous) = datasets.insert(name.clone(), path.clone()) {
                return Err(format!(
                    "discovered dataset name `{name}` is ambiguous between {} and {}; use explicit --dataset aliases",
                    previous.display(),
                    path.display()
                )
                .into());
            }
        }
    }
    for output_root in output_roots {
        // A normal dataset root already discovers every output below it. Avoid a second recursive
        // walk when an output root is the same directory or one of its descendants.
        if scanned_directories
            .iter()
            .any(|directory| output_root.path.starts_with(directory))
        {
            continue;
        }
        for path in discover_datasets(&output_root.path)? {
            // Output roots are also scan roots so newly published datasets appear without a
            // server restart. They may overlap a normal --dataset-dir (including being the exact
            // same directory); retain the existing registry identity in that case instead of
            // exposing a second, output-root-prefixed alias for the same image.
            if datasets.values().any(|registered| registered == &path) {
                continue;
            }
            let relative = path.strip_prefix(&output_root.path).unwrap_or(&path);
            let relative_name = path_catalog_identity(relative);
            let source = relative_name
                .strip_suffix(".ome.zarr")
                .or_else(|| relative_name.strip_suffix(".zarr"))
                .unwrap_or(relative_name.as_str());
            let name = stable_dataset_name(&format!("{}/{source}", output_root.id));
            if let Some(previous) = datasets.insert(name.clone(), path.clone()) {
                return Err(format!(
                    "configured output dataset name `{name}` is ambiguous between {} and {}",
                    previous.display(),
                    path.display()
                )
                .into());
            }
        }
    }
    if datasets.is_empty() {
        return Err("configure at least one --dataset or --dataset-dir".into());
    }
    Ok(datasets)
}

pub(crate) fn unified_dataset_name(
    config: &RegistryConfig,
    source: &CatalogSourceConfig,
    path: &Path,
) -> String {
    let root = source.root.as_deref().unwrap_or(path);
    if let Some(output) = config
        .output_roots
        .iter()
        .find(|output| output.path == root && !config.directories.contains(&output.path))
    {
        let relative = path.strip_prefix(root).unwrap_or(path);
        let relative = path_catalog_identity(relative);
        let relative = relative
            .strip_suffix(".ome.zarr")
            .or_else(|| relative.strip_suffix(".zarr"))
            .unwrap_or(relative.as_str());
        stable_dataset_name(&format!("{}/{relative}", output.id))
    } else {
        discovered_dataset_name(root, path)
    }
}

pub(crate) fn build_incremental_registry(
    config: &RegistryConfig,
    full_audit: bool,
) -> Result<
    (
        HashMap<String, PathBuf>,
        HashMap<String, PathBuf>,
        PlateCatalog,
        Vec<PathBuf>,
        Vec<String>,
    ),
    Box<dyn std::error::Error>,
> {
    let mut datasets =
        parse_dataset_registry(config.explicit.clone(), Vec::new(), &[], &config.policy).or_else(
            |error| {
                if config.explicit.is_empty() {
                    Ok(HashMap::new())
                } else {
                    Err(error)
                }
            },
        )?;
    let explicit_paths = datasets.values().cloned().collect::<HashSet<_>>();
    let mut overlays = HashMap::new();
    let mut plates = Vec::new();
    let mut manifests = Vec::new();
    let mut discovered_image_paths = HashSet::new();
    let mut source_results = Vec::new();
    let mut partial_errors = Vec::new();
    for source in &config.sources {
        if source.root.is_none() {
            continue;
        }
        let discovered = match discover_catalog_source(source, &config.catalog_index, full_audit) {
            Ok(discovered) => discovered,
            Err(error) => {
                partial_errors.push(format!("{}: {error}", source.display_name));
                continue;
            }
        };
        discovered_image_paths.extend(discovered.datasets.iter().cloned());
        source_results.push((source, discovered));
    }
    for (source, discovered) in &source_results {
        for path in &discovered.datasets {
            if explicit_paths.contains(path) || datasets.values().any(|value| value == path) {
                continue;
            }
            let name = unified_dataset_name(config, source, path);
            if let Some(previous) = datasets.insert(name.clone(), path.clone()) {
                return Err(format!(
                    "discovered dataset name `{name}` is ambiguous between {} and {}",
                    previous.display(),
                    path.display()
                )
                .into());
            }
        }
        plates.extend(discovered.plates.clone());
        manifests.extend(
            discovered
                .collection_manifests
                .iter()
                .filter(|path| {
                    config
                        .analysis_roots
                        .iter()
                        .any(|root| path.starts_with(root))
                })
                .cloned(),
        );
    }
    for (source, discovered) in source_results {
        for overlay in discovered.overlays {
            let image = match config.policy.authorize(&overlay.source) {
                Ok(image) => image,
                Err(error) if overlay_authorization_failure_is_partial(&error) => {
                    // This is an availability observation, not evidence that the overlay was
                    // deleted. Installing the candidate would turn a transient mount failure into
                    // durable catalog removal, so make the entire generation non-authoritative.
                    partial_errors.push(format!(
                        "overlay {} source {}: {error}",
                        overlay.root.display(),
                        overlay.source.display()
                    ));
                    continue;
                }
                Err(error) => {
                    eprintln!(
                        "overlay {} refused: source {} is not authorized: {error}",
                        overlay.root.display(),
                        overlay.source.display()
                    );
                    continue;
                }
            };
            if !discovered_image_paths.contains(&image) && !declares_multiscales(&image)? {
                eprintln!(
                    "overlay {} refused: source {} is not an NGFF image",
                    overlay.root.display(),
                    image.display()
                );
                continue;
            }
            let name = unified_dataset_name(config, source, &overlay.root);
            if datasets.contains_key(&name) || overlays.contains_key(&name) {
                eprintln!(
                    "overlay {} refused: dataset name `{name}` is taken",
                    overlay.root.display()
                );
                continue;
            }
            datasets.insert(name.clone(), image);
            overlays.insert(name, overlay.root);
        }
    }
    // Analysis roots may be outside every image source. Walk those roots with the same scanner,
    // but retain only collection manifests.
    for (index, root) in config.analysis_roots.iter().enumerate() {
        if config
            .sources
            .iter()
            .filter_map(|source| source.root.as_ref())
            .any(|source| root.starts_with(source))
        {
            continue;
        }
        let source = CatalogSourceConfig {
            id: format!("analysis-{index}"),
            display_name: "Analysis".into(),
            root: Some(root.clone()),
            writable: false,
        };
        match discover_catalog_source(&source, &config.catalog_index, full_audit) {
            Ok(discovered) => manifests.extend(discovered.collection_manifests),
            Err(error) => partial_errors.push(format!("analysis root {}: {error}", root.display())),
        }
    }
    plates.sort_by(|left, right| left.summary.path.cmp(&right.summary.path));
    plates.dedup_by(|left, right| left.directory == right.directory);
    manifests.sort_unstable();
    manifests.dedup();
    if datasets.is_empty() {
        return Err("configure at least one --dataset or catalog source".into());
    }
    Ok((
        datasets,
        overlays,
        PlateCatalog { records: plates },
        manifests,
        partial_errors,
    ))
}

fn catalog_source_display_name(id: &str) -> String {
    let words = id.replace(['-', '_'], " ");
    let mut chars = words.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_else(|| "Datasets".to_owned())
}

pub(crate) fn unique_catalog_source_id(
    preferred: &str,
    existing: &[CatalogSourceConfig],
    root: &Path,
) -> String {
    let base = stable_dataset_name(preferred);
    if !existing.iter().any(|source| source.id == base) {
        return base;
    }
    let mut digest = Sha256::new();
    digest.update(root.as_os_str().as_encoded_bytes());
    let digest = format!("{:x}", digest.finalize());
    format!("{base}-{}", &digest[..8])
}

pub(crate) fn parse_catalog_sources(
    named: &[String],
    legacy: &[PathBuf],
    policy: &LocalSourcePolicy,
) -> Result<Vec<CatalogSourceConfig>, Box<dyn std::error::Error>> {
    let mut sources = Vec::with_capacity(named.len() + legacy.len());
    for entry in named {
        let (id, raw_path) = entry
            .split_once('=')
            .ok_or("--catalog-source must use ID=DIR")?;
        if !is_dataset_name(id) {
            return Err(format!("invalid catalog source ID: {id}").into());
        }
        if sources
            .iter()
            .any(|source: &CatalogSourceConfig| source.id == id)
        {
            return Err(format!("duplicate catalog source ID: {id}").into());
        }
        let root = policy.authorize(raw_path)?;
        if !root.is_dir() {
            return Err(format!("catalog source is not a directory: {}", root.display()).into());
        }
        sources.push(CatalogSourceConfig {
            id: id.to_owned(),
            display_name: catalog_source_display_name(id),
            root: Some(root),
            writable: true,
        });
    }
    for raw_path in legacy {
        let root = policy.authorize(raw_path)?;
        if sources
            .iter()
            .any(|source| source.root.as_ref() == Some(&root))
        {
            continue;
        }
        let leaf = root
            .file_name()
            .map(os_catalog_identity)
            .filter(|part| !part.is_empty())
            .unwrap_or_else(|| "datasets".into());
        let id = unique_catalog_source_id(&leaf, &sources, &root);
        sources.push(CatalogSourceConfig {
            display_name: catalog_source_display_name(&leaf),
            id,
            root: Some(root),
            writable: true,
        });
    }
    Ok(sources)
}

fn catalog_source_for_path<'a>(
    path: &Path,
    sources: &'a [CatalogSourceConfig],
) -> Option<&'a CatalogSourceConfig> {
    sources
        .iter()
        .filter(|source| {
            source
                .root
                .as_ref()
                .is_some_and(|root| path.starts_with(root))
        })
        .max_by_key(|source| {
            source
                .root
                .as_ref()
                .map_or(0, |root| root.components().count())
        })
        .or_else(|| sources.iter().find(|source| source.root.is_none()))
}

pub(crate) fn parse_job_output_roots(
    entries: &[String],
    policy: &LocalSourcePolicy,
    allow_symlinks: bool,
) -> Result<Vec<JobOutputRoot>, Box<dyn std::error::Error>> {
    let mut roots = Vec::with_capacity(entries.len());
    let mut ids = std::collections::HashSet::new();
    for entry in entries {
        let (id, raw_path) = entry
            .split_once('=')
            .ok_or("--job-output-root must use ID=DIR")?;
        if !is_dataset_name(id) {
            return Err(format!("invalid job output root ID: {id}").into());
        }
        if !ids.insert(id.to_owned()) {
            return Err(format!("duplicate job output root ID: {id}").into());
        }
        let path = policy.authorize(raw_path)?;
        if !path.is_dir() {
            return Err(format!("job output root is not a directory: {}", path.display()).into());
        }
        roots.push(JobOutputRoot {
            id: id.to_owned(),
            path,
            allow_symlinks,
        });
    }
    Ok(roots)
}

pub(crate) fn read_group_facts(
    directory: &Path,
) -> Result<Option<GroupFacts>, Box<dyn std::error::Error>> {
    for (file, nested) in [("zarr.json", true), (".zattrs", false)] {
        let path = directory.join(file);
        if !path.is_file() {
            continue;
        }
        let document: serde_json::Value =
            serde_json::from_reader(BufReader::new(std::fs::File::open(path)?))?;
        let node_type = document
            .get("node_type")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let attributes = if nested {
            document
                .get("attributes")
                .cloned()
                .unwrap_or(serde_json::Value::Null)
        } else {
            document
        };
        return Ok(Some(GroupFacts {
            attributes,
            node_type,
        }));
    }
    Ok(None)
}

pub(crate) fn facts_declare_multiscales(facts: &GroupFacts) -> bool {
    facts
        .attributes
        .get("multiscales")
        .or_else(|| {
            facts
                .attributes
                .get("ome")
                .and_then(|ome| ome.get("multiscales"))
        })
        .and_then(serde_json::Value::as_array)
        .is_some_and(|items| !items.is_empty())
}

pub(crate) fn facts_declare_overlay(facts: &GroupFacts) -> bool {
    facts
        .attributes
        .get("overlay")
        .and_then(|overlay| overlay.get("version"))
        .and_then(serde_json::Value::as_u64)
        == Some(1)
}

pub(crate) fn facts_overlay_source(directory: &Path, facts: &GroupFacts) -> Option<PathBuf> {
    let overlay = facts.attributes.get("overlay")?;
    if overlay.get("version").and_then(serde_json::Value::as_u64) != Some(1) {
        return None;
    }
    let source = PathBuf::from(overlay.get("source")?.as_str()?);
    let source = if source.is_absolute() {
        source
    } else {
        directory.join(source)
    };
    source.canonicalize().ok()
}

fn plate_record_from_metadata(
    source: &CatalogSourceConfig,
    directory: &Path,
    plate: serde_json::Value,
) -> PlateRecord {
    let root = source.root.as_deref().unwrap_or(directory);
    let mut path = directory
        .strip_prefix(root)
        .unwrap_or(directory)
        .components()
        .filter_map(|component| match component {
            Component::Normal(value) => Some(os_catalog_identity(value)),
            _ => None,
        })
        .collect::<Vec<_>>();
    if let Some(leaf) = path.last_mut() {
        *leaf = leaf
            .strip_suffix(".ome.zarr")
            .or_else(|| leaf.strip_suffix(".zarr"))
            .unwrap_or(leaf)
            .to_owned();
    }
    let names = |key: &str| {
        plate
            .get(key)
            .and_then(serde_json::Value::as_array)
            .map_or(0, Vec::len)
    };
    let mut digest = Sha256::new();
    digest.update(directory.as_os_str().as_encoded_bytes());
    let digest = format!("{:x}", digest.finalize());
    PlateRecord {
        summary: PlateListEntry {
            id: digest[..16].to_owned(),
            source_id: source.id.clone(),
            name: plate
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| path.last().cloned().unwrap_or_else(|| "plate".into())),
            path,
            row_count: names("rows"),
            column_count: names("columns"),
            well_count: names("wells"),
            maximum_field_count: plate
                .get("field_count")
                .or_else(|| plate.get("fieldCount"))
                .and_then(serde_json::Value::as_u64),
            acquisition_count: names("acquisitions"),
        },
        directory: directory.to_owned(),
        metadata: plate,
        detail: None,
    }
}

pub(crate) fn walk_catalog_subtree(
    root: &Path,
    source: &CatalogSourceConfig,
) -> Result<UnifiedCatalogDiscovery, Box<dyn std::error::Error>> {
    let mut discovered = UnifiedCatalogDiscovery::default();
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        if directory
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".rozt-analysis"))
        {
            let manifest = directory.join("collection.json");
            if manifest.is_file() {
                discovered.collection_manifests.push(manifest);
                continue;
            }
        }
        let classification = NgffNodeClassifier::classify(&directory)?;
        if let Some(plate) = classification.plate {
            discovered
                .plates
                .push(plate_record_from_metadata(source, &directory, plate));
        }
        match classification.kind {
            NgffNodeKind::Image => {
                discovered.datasets.push(directory);
                continue;
            }
            NgffNodeKind::Overlay {
                source: Some(image),
            } => {
                discovered.overlays.push(DiscoveredOverlay {
                    root: directory,
                    source: image,
                });
                continue;
            }
            NgffNodeKind::Overlay { source: None } | NgffNodeKind::Array => {
                continue;
            }
            NgffNodeKind::Container => {}
        }
        let mut children = Vec::new();
        for entry in std::fs::read_dir(&directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if !kind.is_dir() || kind.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let name = name.as_encoded_bytes();
            let hidden = name.first() == Some(&b'.');
            let reserved = matches!(name, b"labels" | b"tables" | b"annotations");
            let bulky = matches!(name, b"target" | b"node_modules") || name.ends_with(b".n5");
            if !hidden && !bulky && (!classification.ome_container || !reserved) {
                children.push(entry.path());
            }
        }
        children.sort_unstable();
        pending.extend(children.into_iter().rev());
    }
    discovered.sort();
    Ok(discovered)
}

/// Incremental scans cache each immediate source child as one independently signed subtree.
/// ROZT-published outputs update their exact subtree; a full audit bypasses every cached entry to
/// discover external deep changes whose ancestors retained timestamps.
pub(crate) fn discover_catalog_source(
    source: &CatalogSourceConfig,
    index: &CatalogIndex,
    full_audit: bool,
) -> Result<UnifiedCatalogDiscovery, Box<dyn std::error::Error>> {
    let Some(root) = source.root.as_ref() else {
        return Ok(UnifiedCatalogDiscovery::default());
    };
    let root_classification = NgffNodeClassifier::classify(root)?;
    if matches!(
        root_classification.kind,
        NgffNodeKind::Image | NgffNodeKind::Overlay { .. }
    ) {
        return walk_catalog_subtree(root, source);
    }
    let mut result = UnifiedCatalogDiscovery::default();
    // Preserve plate metadata declared directly on a configured source root, then scan its
    // children independently. A collection artifact is terminal.
    if let Some(plate) = root_classification.plate {
        result
            .plates
            .push(plate_record_from_metadata(source, root, plate));
    }
    if root
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".rozt-analysis"))
        && root.join("collection.json").is_file()
    {
        result
            .collection_manifests
            .push(root.join("collection.json"));
        return Ok(result);
    }
    let mut children = Vec::new();
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir()
            && !kind.is_symlink()
            && !entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with('.'))
        {
            children.push(entry.path());
        }
    }
    children.sort_unstable();
    for child in children {
        let signature = crate::catalog::index::PathSignature::read(&child)?;
        let cached = (!full_audit)
            .then(|| index.load_subtree(&source.id, &child, &signature))
            .transpose()?
            .flatten();
        let subtree = if let Some(cached) = cached {
            cached
        } else {
            let subtree = walk_catalog_subtree(&child, source)?;
            index.save_subtree(&source.id, &child, &signature, &subtree)?;
            subtree
        };
        result.append(subtree);
    }
    result.sort();
    Ok(result)
}

/// Find NGFF image groups rather than directories that merely happen to end in `.zarr`.
/// Once a multiscale group is found its array and label descendants cannot become independent
/// top-level datasets, so the traversal stops there.
fn discover_datasets(root: &Path) -> Result<Vec<PathBuf>, Box<dyn std::error::Error>> {
    let mut pending = vec![root.to_owned()];
    let mut datasets = Vec::new();
    while let Some(directory) = pending.pop() {
        let classification = NgffNodeClassifier::classify(&directory)?;
        match classification.kind {
            NgffNodeKind::Image => {
                datasets.push(directory);
                continue;
            }
            // An overlay's labels belong to the overlay dataset, not beside it.
            NgffNodeKind::Overlay { .. } | NgffNodeKind::Array => continue,
            NgffNodeKind::Container => {}
        }
        let mut children = Vec::new();
        for entry in std::fs::read_dir(&directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if !kind.is_dir() || kind.is_symlink() {
                continue;
            }
            let hidden = entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with('.'));
            let reserved = matches!(
                entry.file_name().to_str(),
                Some("labels" | "tables" | "annotations")
            );
            if !hidden && (!classification.ome_container || !reserved) {
                children.push(entry.path());
            }
        }
        children.sort_unstable();
        pending.extend(children.into_iter().rev());
    }
    datasets.sort_unstable();
    Ok(datasets)
}

fn declares_multiscales(directory: &Path) -> Result<bool, Box<dyn std::error::Error>> {
    Ok(matches!(
        NgffNodeClassifier::classify(directory)?.kind,
        NgffNodeKind::Image
    ))
}

fn discovered_dataset_name(scan_root: &Path, image_root: &Path) -> String {
    let logical = logical_dataset_path(image_root);
    let relative = logical.strip_prefix(scan_root).unwrap_or(logical);
    let source = if relative.as_os_str().is_empty() {
        logical
            .file_name()
            .map(os_catalog_identity)
            .unwrap_or_else(|| "dataset".into())
    } else {
        path_catalog_identity(relative)
    };
    let source = source
        .strip_suffix(".ome.zarr")
        .or_else(|| source.strip_suffix(".zarr"))
        .unwrap_or(source.as_str());
    stable_dataset_name(source)
}

pub(crate) fn dataset_list_entries(
    datasets: &HashMap<String, PathBuf>,
    sources: &[CatalogSourceConfig],
) -> Vec<DatasetListEntry> {
    // OME-Zarr 0.6 scenes are logical images whose sources may deliberately use different
    // grids and timelines. Keep every child image in `datasets` so render routes and the image
    // group endpoint can address it, but publish the container only once in the catalog. The
    // first source referenced by the scene is the primary image used to open the scene; the UI
    // then loads the other scene sources as independently transformed channels.
    let scene_primaries = scene_catalog_primaries(datasets);
    let mut entries = datasets
        .iter()
        .filter_map(|(name, image_root)| {
            let scene = image_root
                .parent()
                .and_then(|parent| scene_primaries.get(parent).map(|primary| (parent, primary)));
            if scene.is_some_and(|(_, primary)| image_root != primary) {
                return None;
            }
            let logical = scene
                .map(|(container, _)| container)
                .unwrap_or_else(|| logical_dataset_path(image_root));
            let source = catalog_source_for_path(logical, sources);
            let root = source.and_then(|source| source.root.as_ref());
            let relative = root
                .and_then(|root| logical.strip_prefix(root).ok())
                .filter(|relative| !relative.as_os_str().is_empty());
            let mut path = relative
                .map(|relative| {
                    relative
                        .components()
                        .filter_map(|component| match component {
                            Component::Normal(value) => value.to_str().map(str::to_owned),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_else(|| vec![name.clone()]);
            if let Some(leaf) = path.last_mut() {
                *leaf = leaf
                    .strip_suffix(".ome.zarr")
                    .or_else(|| leaf.strip_suffix(".zarr"))
                    .unwrap_or(leaf)
                    .to_owned();
            }
            Some(DatasetListEntry {
                dataset_id: dataset_identity::stable_dataset_id(image_root).ok()?,
                name: name.clone(),
                source_id: source
                    .map(|source| source.id.clone())
                    .unwrap_or_else(|| "explicit".to_owned()),
                path,
                absolute_path: Some(logical.display().to_string()),
                overlay_of: None,
                overlays: Vec::new(),
                metadata: None,
            })
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| left.path.cmp(&right.path).then(left.name.cmp(&right.name)));
    entries
}

/// Logical image container -> first registered source named by that container.
///
/// This is intentionally a catalog projection, not a rewrite of the dataset registry. Child
/// arrays retain stable route IDs and native storage; only their presentation in the picker is
/// collapsed to the scene that owns them.
fn scene_catalog_primaries(datasets: &HashMap<String, PathBuf>) -> HashMap<PathBuf, PathBuf> {
    let registered = datasets.values().cloned().collect::<HashSet<_>>();
    let parents = registered
        .iter()
        .filter_map(|path| path.parent().map(Path::to_owned))
        .collect::<HashSet<_>>();
    parents
        .into_iter()
        .filter_map(|container| {
            image_group::logical_container_members(&container)?
                .into_iter()
                .map(|(source, _derived)| source)
                .find(|source| registered.contains(source))
                .map(|primary| (container, primary))
        })
        .collect()
}

/// List overlay datasets at their own location, and cross-reference them with the image
/// datasets they overlay.
pub(crate) fn with_overlay_entries(
    mut entries: Vec<DatasetListEntry>,
    datasets: &HashMap<String, PathBuf>,
    overlays: &HashMap<String, PathBuf>,
    sources: &[CatalogSourceConfig],
) -> Vec<DatasetListEntry> {
    let plain_by_root: HashMap<&PathBuf, &String> = datasets
        .iter()
        .filter(|(name, _)| !overlays.contains_key(*name))
        .map(|(name, root)| (root, name))
        .collect();
    let overlay_paths = dataset_list_entries(overlays, sources);
    for entry in &mut entries {
        if let Some(overlay_entry) = overlay_paths.iter().find(|item| item.name == entry.name) {
            entry.path = overlay_entry.path.clone();
            entry.source_id = overlay_entry.source_id.clone();
            entry.overlay_of = datasets
                .get(&entry.name)
                .and_then(|root| plain_by_root.get(root))
                .map(|name| (*name).clone());
        }
    }
    let mut by_image: HashMap<String, Vec<String>> = HashMap::new();
    for entry in &entries {
        if let Some(image) = &entry.overlay_of {
            by_image
                .entry(image.clone())
                .or_default()
                .push(entry.name.clone());
        }
    }
    for entry in &mut entries {
        if let Some(mut names) = by_image.remove(&entry.name) {
            names.sort_unstable();
            entry.overlays = names;
        }
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path).then(left.name.cmp(&right.name)));
    entries
}

pub(crate) fn hydrate_dataset_metadata(
    entries: &mut [DatasetListEntry],
    datasets: &HashMap<String, PathBuf>,
    index: &CatalogIndex,
    force: bool,
) -> (usize, usize) {
    // This compact record is the search index. It is rebuilt only during discovery and then
    // updated in memory after metadata writes; searches never walk the filesystem.
    let tasks = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.overlay_of.is_none())
        .filter(|(_, entry)| force || entry.metadata.is_none())
        .filter_map(|(index, entry)| datasets.get(&entry.name).cloned().map(|root| (index, root)))
        .collect::<Vec<_>>();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(tasks.len()));
    let workers = tasks.len().min(8).max(1);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let tasks = &tasks;
            let next = &next;
            let results = &results;
            let index_handle = index.clone();
            scope.spawn(move || loop {
                let task = next.fetch_add(1, Ordering::Relaxed);
                let Some((entry_index, root)) = tasks.get(task) else {
                    break;
                };
                let signature = crate::catalog::index::metadata_signature(root);
                let cached = signature.as_ref().ok().and_then(|signature| {
                    (!force)
                        .then(|| index_handle.load_metadata(root, signature).ok().flatten())
                        .flatten()
                });
                let reused = cached.is_some();
                let metadata = cached.unwrap_or_else(|| {
                    let metadata = catalog_metadata(root);
                    if let Ok(signature) = &signature {
                        if let Err(error) = index_handle.save_metadata(root, signature, &metadata) {
                            eprintln!("catalog metadata cache {}: {error}", root.display());
                        }
                    }
                    metadata
                });
                if let Ok(mut results) = results.lock() {
                    results.push((*entry_index, metadata, reused));
                }
            });
        }
    });
    let mut reused = 0;
    let mut loaded = 0;
    if let Ok(results) = results.into_inner() {
        for (index, metadata, was_reused) in results {
            entries[index].metadata = Some(metadata);
            if was_reused {
                reused += 1;
            } else {
                loaded += 1;
            }
        }
    }
    (reused, loaded)
}

fn logical_dataset_path(image_root: &Path) -> &Path {
    if image_root
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.bytes().all(|byte| byte.is_ascii_digit()))
    {
        if let Some(parent) = image_root
            .parent()
            .filter(|parent| is_zarr_store_name(parent))
        {
            return parent;
        }
    }
    image_root
}

fn is_zarr_store_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".zarr"))
}

fn stable_dataset_name(source: &str) -> String {
    let mut name = String::with_capacity(source.len());
    for character in source.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
            name.push(character);
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    let name = name.trim_matches('-');
    let name = if name.is_empty() { "dataset" } else { name };
    if name.len() <= 64 {
        return name.to_owned();
    }
    let hash = source.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    format!("{}-{hash:08x}", &name[..47], hash = hash as u32)
}

pub(crate) fn is_dataset_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

pub(crate) fn zarr_asset_path(root: &Path, asset: &str) -> Result<PathBuf, String> {
    let relative = Path::new(asset);
    if asset.is_empty()
        || relative.is_absolute()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err("Zarr asset path must be a non-empty relative path".to_owned());
    }
    let path = root
        .join(relative)
        .canonicalize()
        .map_err(|_| "Zarr asset does not exist")?;
    if !path.starts_with(root) {
        return Err("Zarr asset escapes configured dataset root".to_owned());
    }
    Ok(path)
}
