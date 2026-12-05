//! Identity-scoped bookmarks and immutable token-addressed shared viewer snapshots.

use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use newvolim_protocol::{
    Bookmark, BookmarkCreate, BookmarkSummary, BookmarkUpdate, ShareCurrentView, ShareLink,
    SharedView, SharedViewSummary,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::versioned_document::next_durable_revision;

#[derive(Clone, Default)]
pub struct ViewStore {
    root: Option<Arc<PathBuf>>,
    bookmarks: Arc<Mutex<HashMap<String, Bookmark>>>,
    shares: Arc<Mutex<HashMap<String, StoredShare>>>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredShare {
    owner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_bookmark_id: Option<String>,
    view: SharedView,
}

#[derive(Debug)]
pub(crate) enum BookmarkUpdateError {
    Conflict(String),
    Invalid(String),
}

impl BookmarkUpdateError {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::Conflict(message) | Self::Invalid(message) => message,
        }
    }
}

impl ViewStore {
    pub fn open(root: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(root.join("bookmarks")).map_err(|e| e.to_string())?;
        fs::create_dir_all(root.join("shares")).map_err(|e| e.to_string())?;
        let mut bookmarks = HashMap::new();
        for path in json_files(root.join("bookmarks"))? {
            let value: Bookmark = read_json(&path)?;
            value
                .snapshot
                .validate()
                .map_err(|e| format!("{}: {e}", path.display()))?;
            bookmarks.insert(value.id.clone(), value);
        }
        let mut shares = HashMap::new();
        for path in json_files(root.join("shares"))? {
            let value: StoredShare = read_json(&path)?;
            value
                .view
                .snapshot
                .validate()
                .map_err(|e| format!("{}: {e}", path.display()))?;
            shares.insert(value.view.token.clone(), value);
        }
        Ok(Self {
            root: Some(Arc::new(root)),
            bookmarks: Arc::new(Mutex::new(bookmarks)),
            shares: Arc::new(Mutex::new(shares)),
        })
    }

    pub fn list(&self, owner: &str, dataset: &str) -> Result<Vec<BookmarkSummary>, String> {
        let mut values = self
            .bookmarks
            .lock()
            .map_err(|_| "bookmark store is unavailable")?
            .values()
            .filter(|v| v.owner == owner && v.dataset_id == dataset)
            .map(BookmarkSummary::from)
            .collect::<Vec<_>>();
        values.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
        Ok(values)
    }

    pub fn get(&self, owner: &str, dataset: &str, id: &str) -> Result<Bookmark, String> {
        let value = self
            .bookmarks
            .lock()
            .map_err(|_| "bookmark store is unavailable")?
            .get(id)
            .cloned()
            .ok_or("bookmark does not exist")?;
        authorize(&value, owner, dataset)?;
        Ok(value)
    }

    pub fn create(
        &self,
        owner: &str,
        dataset: &str,
        dataset_revision: Option<String>,
        request: BookmarkCreate,
    ) -> Result<Bookmark, String> {
        request.snapshot.validate()?;
        let name = checked_name(&request.name)?;
        let now = now_ms()?;
        let value = Bookmark {
            id: Uuid::new_v4().to_string(),
            owner: owner.into(),
            name,
            revision: 1,
            dataset_id: dataset.into(),
            dataset_revision,
            snapshot: request.snapshot,
            created_at_ms: now,
            updated_at_ms: now,
        };
        self.persist_bookmark(&value)?;
        self.bookmarks
            .lock()
            .map_err(|_| "bookmark store is unavailable")?
            .insert(value.id.clone(), value.clone());
        Ok(value)
    }

    pub fn update(
        &self,
        owner: &str,
        dataset: &str,
        id: &str,
        request: BookmarkUpdate,
    ) -> Result<Bookmark, BookmarkUpdateError> {
        request
            .snapshot
            .validate()
            .map_err(BookmarkUpdateError::Invalid)?;
        let name = checked_name(&request.name).map_err(BookmarkUpdateError::Invalid)?;
        let mut values = self
            .bookmarks
            .lock()
            .map_err(|_| BookmarkUpdateError::Invalid("bookmark store is unavailable".into()))?;
        let current = values
            .get(id)
            .cloned()
            .ok_or_else(|| BookmarkUpdateError::Invalid("bookmark does not exist".into()))?;
        authorize(&current, owner, dataset).map_err(BookmarkUpdateError::Invalid)?;
        if current.revision != request.expected_revision {
            return Err(BookmarkUpdateError::Conflict(format!(
                "bookmark revision changed: expected {}, current {}",
                request.expected_revision, current.revision
            )));
        }
        let revision = next_durable_revision(current.revision)
            .map_err(|error| BookmarkUpdateError::Invalid(error.to_string()))?;
        let value = Bookmark {
            name,
            revision,
            snapshot: request.snapshot,
            updated_at_ms: now_ms().map_err(BookmarkUpdateError::Invalid)?,
            ..current
        };
        self.persist_bookmark(&value)
            .map_err(BookmarkUpdateError::Invalid)?;
        values.insert(id.into(), value.clone());
        Ok(value)
    }

    pub fn delete(&self, owner: &str, dataset: &str, id: &str) -> Result<(), String> {
        let mut values = self
            .bookmarks
            .lock()
            .map_err(|_| "bookmark store is unavailable")?;
        let value = values.get(id).cloned().ok_or("bookmark does not exist")?;
        authorize(&value, owner, dataset)?;
        if let Some(root) = &self.root {
            remove_if_present(&root.join("bookmarks").join(format!("{id}.json")))?;
        }
        values.remove(id);
        Ok(())
    }

    pub fn share_bookmark(
        &self,
        owner: &str,
        dataset: &str,
        id: &str,
    ) -> Result<ShareLink, String> {
        let bookmark = self.get(owner, dataset, id)?;
        self.create_share(
            owner,
            dataset,
            bookmark.dataset_revision,
            bookmark.snapshot,
            Some(id.into()),
        )
    }

    pub fn share_current(
        &self,
        owner: &str,
        dataset: &str,
        dataset_revision: Option<String>,
        request: ShareCurrentView,
    ) -> Result<ShareLink, String> {
        request.snapshot.validate()?;
        self.create_share(owner, dataset, dataset_revision, request.snapshot, None)
    }

    fn create_share(
        &self,
        owner: &str,
        dataset: &str,
        dataset_revision: Option<String>,
        snapshot: newvolim_protocol::ViewerSnapshot,
        source_bookmark_id: Option<String>,
    ) -> Result<ShareLink, String> {
        let token = format!("sv_{}", Uuid::new_v4().simple());
        let stored = StoredShare {
            owner: owner.into(),
            source_bookmark_id,
            view: SharedView {
                token: token.clone(),
                dataset_id: dataset.into(),
                dataset_revision,
                snapshot,
                created_at_ms: now_ms()?,
            },
        };
        self.persist_share(&stored)?;
        self.shares
            .lock()
            .map_err(|_| "shared-view store is unavailable")?
            .insert(token.clone(), stored);
        Ok(ShareLink {
            relative_url: format!("/?sharedView={token}"),
            token,
        })
    }

    pub fn shared(&self, token: &str) -> Result<SharedView, String> {
        self.shares
            .lock()
            .map_err(|_| "shared-view store is unavailable")?
            .get(token)
            .map(|v| v.view.clone())
            .ok_or_else(|| "shared view does not exist".into())
    }

    pub fn list_shares(
        &self,
        owner: &str,
        dataset: &str,
    ) -> Result<Vec<SharedViewSummary>, String> {
        let mut values = self
            .shares
            .lock()
            .map_err(|_| "shared-view store is unavailable")?
            .values()
            .filter(|value| value.owner == owner && value.view.dataset_id == dataset)
            .map(|value| SharedViewSummary {
                token: value.view.token.clone(),
                source_bookmark_id: value.source_bookmark_id.clone(),
                created_at_ms: value.view.created_at_ms,
            })
            .collect::<Vec<_>>();
        values.sort_by_key(|value| std::cmp::Reverse(value.created_at_ms));
        Ok(values)
    }

    pub fn revoke(&self, owner: &str, token: &str) -> Result<(), String> {
        let mut values = self
            .shares
            .lock()
            .map_err(|_| "shared-view store is unavailable")?;
        let value = values.get(token).ok_or("shared view does not exist")?;
        if value.owner != owner {
            return Err("shared view belongs to another user".into());
        }
        if let Some(root) = &self.root {
            remove_if_present(&root.join("shares").join(format!("{token}.json")))?;
        }
        values.remove(token);
        Ok(())
    }

    fn persist_bookmark(&self, value: &Bookmark) -> Result<(), String> {
        if let Some(root) = &self.root {
            write_json_atomic(
                &root.join("bookmarks").join(format!("{}.json", value.id)),
                value,
            )?;
        }
        Ok(())
    }
    fn persist_share(&self, value: &StoredShare) -> Result<(), String> {
        if let Some(root) = &self.root {
            write_json_atomic(
                &root
                    .join("shares")
                    .join(format!("{}.json", value.view.token)),
                value,
            )?;
        }
        Ok(())
    }
}

fn authorize(value: &Bookmark, owner: &str, dataset: &str) -> Result<(), String> {
    if value.owner != owner {
        Err("bookmark belongs to another user".into())
    } else if value.dataset_id != dataset {
        Err("bookmark belongs to another dataset".into())
    } else {
        Ok(())
    }
}
fn checked_name(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() || value.len() > 200 {
        Err("bookmark name must contain 1 to 200 characters".into())
    } else {
        Ok(value.into())
    }
}
fn now_ms() -> Result<u64, String> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_millis() as u64)
}
fn json_files(root: PathBuf) -> Result<Vec<PathBuf>, String> {
    Ok(fs::read_dir(root)
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|v| v.to_str()) == Some("json"))
        .collect())
}
fn read_json<T: for<'de> Deserialize<'de>>(path: &PathBuf) -> Result<T, String> {
    serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
        .map_err(|e| format!("read {}: {e}", path.display()))
}
fn write_json_atomic<T: Serialize>(path: &PathBuf, value: &T) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    fs::write(
        &tmp,
        serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    fs::rename(tmp, path).map_err(|e| e.to_string())
}
fn remove_if_present(path: &PathBuf) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_protocol::{
        BookmarkCreate, BookmarkUpdate, MovieCamera, MovieOverlayState, MovieProjection,
        SceneSnapshot, ViewerSnapshot, WorkspaceView, VIEWER_SNAPSHOT_VERSION,
    };

    fn snapshot() -> ViewerSnapshot {
        ViewerSnapshot {
            schema_version: VIEWER_SNAPSHOT_VERSION,
            instance_overlays: Vec::new(),
            scene: SceneSnapshot {
                camera: MovieCamera {
                    orientation: [0.0, 0.0, 0.0, 1.0],
                    focus_xyz: [4.0, 5.0, 6.0],
                    zoom: 2.0,
                    projection: MovieProjection::Orthographic,
                },
                timepoint: 0,
                channels: Vec::new(),
                layers: Vec::new(),
                label_styles: Vec::new(),
                object_overlays: Vec::new(),
                slices_xyz: [4.0, 5.0, 6.0],
                depth_scale: 1.0,
                overlays: MovieOverlayState::default(),
            },
            workspace: WorkspaceView::default(),
            slice_channel_windows: Vec::new(),
            image_instances: Vec::new(),
            analysis: None,
            fittings: Vec::new(),
        }
    }

    #[test]
    fn bookmark_and_frozen_share_survive_reopen_and_revoke() {
        let root = tempfile::tempdir().unwrap();
        let store = ViewStore::open(root.path().to_owned()).unwrap();
        let saved = store
            .create(
                "guest",
                "cells",
                Some("r1".into()),
                BookmarkCreate {
                    name: "Start".into(),
                    snapshot: snapshot(),
                },
            )
            .unwrap();
        let link = store.share_bookmark("guest", "cells", &saved.id).unwrap();
        let conflict = store
            .update(
                "guest",
                "cells",
                &saved.id,
                BookmarkUpdate {
                    expected_revision: 0,
                    name: "Start".into(),
                    snapshot: snapshot(),
                },
            )
            .unwrap_err();
        assert!(matches!(conflict, BookmarkUpdateError::Conflict(_)));
        assert_eq!(
            conflict.into_message(),
            "bookmark revision changed: expected 0, current 1"
        );
        let reopened = ViewStore::open(root.path().to_owned()).unwrap();
        assert_eq!(reopened.list("guest", "cells").unwrap().len(), 1);
        assert_eq!(reopened.list_shares("guest", "cells").unwrap().len(), 1);
        assert_eq!(
            reopened
                .shared(&link.token)
                .unwrap()
                .snapshot
                .scene
                .camera
                .zoom,
            2.0
        );
        reopened.revoke("guest", &link.token).unwrap();
        assert!(reopened.shared(&link.token).is_err());
    }
}
