//! Typed adapter around Blockflow's image-metadata lock and atomic replacement.
//!
//! Blockflow deliberately exposes a compact general error enum. We recover a concurrent revision
//! conflict without parsing its message by rereading the authoritative document after a failed
//! atomic replace. Validation and backend failures remain storage errors.

use std::path::Path;

use blockflow::image_metadata::{ImageMetadataDocument, ImageMetadataSnapshot};

use crate::versioned_document::{RevisionConflict, VersionedCommit, VersionedDocument};

pub(super) type MetadataDocument = VersionedDocument<String, ImageMetadataDocument>;
pub(super) type MetadataCommit = VersionedCommit<String, ImageMetadataDocument>;

#[derive(Debug)]
pub(super) enum MetadataStorageError {
    Conflict(RevisionConflict<String>),
    ReadOnly(String),
    Storage(String),
}

impl MetadataStorageError {
    pub(super) fn message(&self) -> String {
        match self {
            Self::Conflict(conflict) => conflict.to_string(),
            Self::ReadOnly(message) => message.clone(),
            Self::Storage(message) => message.clone(),
        }
    }
}

impl From<ImageMetadataSnapshot> for MetadataDocument {
    fn from(snapshot: ImageMetadataSnapshot) -> Self {
        Self::new(snapshot.revision, snapshot.document)
    }
}

pub(super) fn read(image_group: &Path) -> Result<MetadataDocument, MetadataStorageError> {
    blockflow::image_metadata::read_image_metadata(image_group)
        .map(Into::into)
        .map_err(|error| MetadataStorageError::Storage(error.to_string()))
}

pub(super) fn replace(
    image_group: &Path,
    expected_revision: &str,
    replacement: &ImageMetadataDocument,
) -> Result<MetadataCommit, MetadataStorageError> {
    let current = read(image_group)?;
    replace_observed(image_group, current, expected_revision, replacement)
}

pub(super) fn replace_observed(
    image_group: &Path,
    current: MetadataDocument,
    expected_revision: &str,
    replacement: &ImageMetadataDocument,
) -> Result<MetadataCommit, MetadataStorageError> {
    let expected_revision = expected_revision.to_owned();
    let witness = current
        .verify_expected(&expected_revision)
        .map_err(MetadataStorageError::Conflict)?;
    ensure_writable(image_group)?;
    match blockflow::image_metadata::replace_image_metadata(
        image_group,
        Some(&expected_revision),
        replacement,
    ) {
        Ok(next) => Ok(witness.commit(next.into())),
        Err(error) => {
            // A concurrent writer can win after our observation but before Blockflow acquires its
            // file lock. Identify that case from authoritative state, never from error text.
            if let Ok(observed) = read(image_group) {
                if observed.revision != expected_revision {
                    return Err(MetadataStorageError::Conflict(RevisionConflict {
                        expected: expected_revision,
                        current: observed.revision,
                    }));
                }
            }
            Err(MetadataStorageError::Storage(error.to_string()))
        }
    }
}

fn ensure_writable(image_group: &Path) -> Result<(), MetadataStorageError> {
    let metadata_path = [image_group.join("zarr.json"), image_group.join(".zattrs")]
        .into_iter()
        .find(|path| path.is_file())
        .ok_or_else(|| {
            MetadataStorageError::Storage(format!(
                "invalid argument: {} is not a Zarr v2/v3 group",
                image_group.display()
            ))
        })?;
    let directory = std::fs::metadata(image_group)
        .map_err(|error| MetadataStorageError::Storage(error.to_string()))?;
    let metadata = std::fs::metadata(&metadata_path)
        .map_err(|error| MetadataStorageError::Storage(error.to_string()))?;
    if directory.permissions().readonly() || metadata.permissions().readonly() {
        return Err(MetadataStorageError::ReadOnly(format!(
            "backend: read-only metadata path {}",
            metadata_path.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use blockflow::image_metadata::ImageMetadataProperty;
    use std::{fs, sync::Arc, thread};

    fn image_group() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("zarr.json"),
            br#"{"zarr_format":3,"node_type":"group","attributes":{}}"#,
        )
        .unwrap();
        root
    }

    fn document(value: &str) -> ImageMetadataDocument {
        let mut document = ImageMetadataDocument::default();
        document.properties.insert(
            "condition".into(),
            ImageMetadataProperty::Categorical {
                value: value.into(),
                display_name: None,
                unit: None,
                description: None,
            },
        );
        document
    }

    #[test]
    fn metadata_noop_and_stale_conflict_are_typed() {
        let root = image_group();
        let initial = read(root.path()).unwrap();
        let first = replace(root.path(), &initial.revision, &document("wild-type")).unwrap();
        assert!(first.changed());
        let committed = first.into_document();
        let noop = replace(root.path(), &committed.revision, &committed.document).unwrap();
        assert!(!noop.changed());
        assert!(matches!(
            replace(root.path(), &initial.revision, &document("mutant")),
            Err(MetadataStorageError::Conflict(_))
        ));
    }

    #[test]
    fn concurrent_metadata_writers_produce_one_update_and_one_conflict() {
        let root = Arc::new(image_group());
        let revision = read(root.path()).unwrap().revision;
        let handles = ["wild-type", "mutant"].map(|value| {
            let root = Arc::clone(&root);
            let revision = revision.clone();
            thread::spawn(move || replace(root.path(), &revision, &document(value)))
        });
        let results = handles.map(|handle| handle.join().unwrap());
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|result| matches!(result, Err(MetadataStorageError::Conflict(_))))
                .count(),
            1
        );
    }
}
