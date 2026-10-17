//! Proofreading: a label layer's fragment -> segment map (`ngff-label-map`).
//!
//! A label group may declare a segment map (`attributes.segment_map` in its `zarr.json`). Its
//! tiles and inspection then show segment ids, and merges and undos edit only the map.
//!
//! Storage mirrors label review state: with a server state root, edits live in
//! `<state>/<dataset hash>/label--<name>/segment-map`, created on the first edit as a copy of
//! the dataset's map (or empty, when the label has none), so read-only datasets can be
//! proofread. Without a state root, edits go to the map inside the dataset; a label without
//! one gets `labels/<name>/segment-map` and the attribute on its first edit.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ngff_label_map::store::{self, SegmentMapStore};
use ngff_label_map::{EditMeta, EditRecord, LoadedSegmentMap, SegmentMap, SegmentMapState};
use serde::{Deserialize, Serialize};

use super::{FeatureStore, LabelLayer};

type Slot = Arc<Mutex<Option<CachedMap>>>;

/// Loaded maps by `(dataset root, label name)`. Each map has its own lock, so tiles of
/// different labels never wait for each other; tiles of one label hold it only to refresh
/// (one `stat` when nothing changed) and remap their distinct ids.
#[derive(Clone, Default)]
pub(super) struct SegmentMapCache {
    slots: Arc<Mutex<HashMap<(PathBuf, String), Slot>>>,
}

struct CachedMap {
    dir: PathBuf,
    loaded: LoadedSegmentMap,
}

impl SegmentMapCache {
    pub(super) fn clear(&self) -> Result<(), String> {
        self.slots
            .lock()
            .map_err(|_| "segment map cache lock was poisoned")?
            .clear();
        Ok(())
    }

    fn slot(&self, root: &Path, name: &str) -> Result<Slot, String> {
        Ok(self
            .slots
            .lock()
            .map_err(|_| "segment map cache lock was poisoned")?
            .entry((root.to_owned(), name.to_owned()))
            .or_default()
            .clone())
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentMapStatus {
    /// Whether a map exists (in the dataset or the state directory).
    pub present: bool,
    /// Number of applied edits; send it back as `expectedRevision`.
    pub revision: u64,
    pub can_undo: bool,
    /// The revision an undo would revert.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub undo_revision: Option<u64>,
    /// Fragments with an explicit entry.
    pub fragments: usize,
    /// `dataset`, `state` or `none`: where the map in use lives.
    pub storage: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_edit: Option<SegmentMapEdit>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentMapEdit {
    pub revision: u64,
    pub op: ngff_label_map::EditOp,
    /// Merge: `[survivor, absorbed]`; assign: `[target]`; undo: those of the reverted edit.
    pub segments: Vec<u64>,
    pub moved_fragments: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub undoes: Option<u64>,
}

impl From<&EditRecord> for SegmentMapEdit {
    fn from(record: &EditRecord) -> Self {
        Self {
            revision: record.revision,
            op: record.op,
            segments: record.segments.clone(),
            moved_fragments: record.moves.len(),
            undoes: record.undoes,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentMergeRequest {
    pub expected_revision: u64,
    /// Segment ids as shown (for example from label inspection). The smaller segment takes the
    /// larger one's id.
    pub a: u64,
    pub b: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentUndoRequest {
    pub expected_revision: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentMapEditResponse {
    pub edit: SegmentMapEdit,
    pub status: SegmentMapStatus,
}

impl FeatureStore {
    /// The writable location in the state root (when configured).
    fn state_segment_map(&self, root: &Path, label: &LabelLayer) -> Option<SegmentMapStore> {
        self.state_dataset_dir(root).map(|dir| {
            SegmentMapStore::new(
                dir.join(Self::label_review_name(&label.name))
                    .join(store::DEFAULT_DIR),
            )
        })
    }

    /// The map tiles are drawn with: the state copy once one exists, else the dataset's.
    fn active_segment_map(
        &self,
        root: &Path,
        label: &LabelLayer,
    ) -> Option<(SegmentMapStore, &'static str)> {
        if let Some(state) = self.state_segment_map(root, label) {
            if state.exists() {
                return Some((state, "state"));
            }
        }
        let dataset = SegmentMapStore::new(label.segment_map.clone()?);
        dataset.exists().then_some((dataset, "dataset"))
    }

    /// Run `f` on the label's current segment map; `None` when it has none.
    pub(super) fn with_segment_map<R>(
        &self,
        root: &Path,
        label: &LabelLayer,
        f: impl FnOnce(&LoadedSegmentMap) -> R,
    ) -> Result<Option<R>, String> {
        let Some((store, _)) = self.active_segment_map(root, label) else {
            return Ok(None);
        };
        let slot = self.segment_maps.slot(root, &label.name)?;
        let mut cached = slot.lock().map_err(|_| "segment map lock was poisoned")?;
        let loaded = Self::current(&mut cached, &store)?;
        Ok(Some(f(loaded)))
    }

    /// The cached map for `store`, loaded or refreshed from disk.
    fn current<'a>(
        cached: &'a mut Option<CachedMap>,
        store: &SegmentMapStore,
    ) -> Result<&'a mut LoadedSegmentMap, String> {
        match cached {
            Some(entry) if entry.dir == store.dir() => {
                store
                    .refresh(&mut entry.loaded)
                    .map_err(|error| error.to_string())?;
            }
            _ => {
                *cached = Some(CachedMap {
                    dir: store.dir().to_owned(),
                    loaded: store.load().map_err(|error| error.to_string())?,
                });
            }
        }
        Ok(&mut cached.as_mut().expect("just filled").loaded)
    }

    fn label_layer(&self, root: &Path, name: &str) -> Result<LabelLayer, String> {
        Self::validate_feature_name(name)?;
        self.dataset(root)?
            .labels
            .iter()
            .find(|label| label.name == name)
            .cloned()
            .ok_or_else(|| "unknown label layer".into())
    }

    pub fn segment_map_status(&self, root: &Path, name: &str) -> Result<SegmentMapStatus, String> {
        let label = self.label_layer(root, name)?;
        let storage = self.active_segment_map(root, &label).map(|(_, s)| s);
        let status = self.with_segment_map(root, &label, |loaded| {
            Self::status_of(loaded.state(), storage.unwrap_or("none"))
        })?;
        Ok(status.unwrap_or(SegmentMapStatus {
            present: false,
            revision: 0,
            can_undo: false,
            undo_revision: None,
            fragments: 0,
            storage: "none",
            last_edit: None,
        }))
    }

    fn status_of(state: &SegmentMapState, storage: &'static str) -> SegmentMapStatus {
        SegmentMapStatus {
            present: true,
            revision: state.revision(),
            can_undo: state.can_undo(),
            undo_revision: state.undo_target(),
            fragments: state.map().len(),
            storage,
            last_edit: state.records().last().map(SegmentMapEdit::from),
        }
    }

    /// Merge two segments of label `name` if its map is at `expected_revision`.
    pub fn merge_segments(
        &self,
        root: &Path,
        name: &str,
        request: SegmentMergeRequest,
        author: Option<String>,
    ) -> Result<SegmentMapEditResponse, String> {
        self.edit_segment_map(root, name, request.expected_revision, author, |state| {
            state.plan_merge(request.a, request.b)
        })
    }

    /// Undo the latest live edit of label `name`'s map if it is at `expected_revision`.
    pub fn undo_segment_map(
        &self,
        root: &Path,
        name: &str,
        request: SegmentUndoRequest,
        author: Option<String>,
    ) -> Result<SegmentMapEditResponse, String> {
        self.edit_segment_map(
            root,
            name,
            request.expected_revision,
            author,
            SegmentMapState::plan_undo,
        )
    }

    /// The edit transaction shared by every map operation. A conflict reads
    /// "segment map revision conflict: ..." (answered with 409).
    fn edit_segment_map(
        &self,
        root: &Path,
        name: &str,
        expected_revision: u64,
        author: Option<String>,
        plan: impl FnOnce(&SegmentMapState) -> ngff_label_map::Result<EditRecord>,
    ) -> Result<SegmentMapEditResponse, String> {
        let label = self.label_layer(root, name)?;
        let (store, storage) = self.writable_segment_map(root, &label)?;
        let slot = self.segment_maps.slot(root, &label.name)?;
        let mut cached = slot.lock().map_err(|_| "segment map lock was poisoned")?;
        let loaded = Self::current(&mut cached, &store)?;
        let record = store
            .edit(
                loaded,
                expected_revision,
                EditMeta {
                    author,
                    time_ms: None,
                },
                plan,
            )
            .map_err(|error| error.to_string())?;
        Ok(SegmentMapEditResponse {
            edit: SegmentMapEdit::from(&record),
            status: Self::status_of(loaded.state(), storage),
        })
    }

    /// Where edits go, created on first use (see the module docs).
    fn writable_segment_map(
        &self,
        root: &Path,
        label: &LabelLayer,
    ) -> Result<(SegmentMapStore, &'static str), String> {
        let dataset = label.segment_map.clone().map(SegmentMapStore::new);
        if let Some(state) = self.state_segment_map(root, label) {
            match dataset.filter(SegmentMapStore::exists) {
                Some(dataset) => state.copy_if_missing(&dataset),
                None => state.create_if_missing(|| Ok(SegmentMap::new())),
            }
            .map_err(|error| error.to_string())?;
            return Ok((state, "state"));
        }
        if let Some(dataset) = dataset {
            dataset
                .create_if_missing(|| Ok(SegmentMap::new()))
                .map_err(|error| error.to_string())?;
            return Ok((dataset, "dataset"));
        }
        let created = SegmentMapStore::new(label.root.join(store::DEFAULT_DIR));
        created
            .create_if_missing(|| Ok(SegmentMap::new()))
            .and_then(|_| store::write_attribute(&label.root, store::DEFAULT_DIR))
            .map_err(|error| error.to_string())?;
        // The label's metadata now declares the map: rediscover so tiles and the manifest see it.
        self.datasets
            .lock()
            .map_err(|_| "feature cache lock was poisoned")?
            .remove(root);
        Ok((created, "dataset"))
    }
}

/// A 6 x 4 label of four fragments with a complete map grouping them into three segments:
///
/// ```text
/// fragments        segments
/// 1 1 1 2 2 2      10 10 10 10 10 10
/// 1 1 1 2 2 2      10 10 10 10 10 10
/// 1 1 1 2 2 2      10 10 10 10 10 10
/// 3 3 3 4 4 4      20 20 20 30 30 30
/// ```
///
/// With `with_map = false` the label declares no map.
#[cfg(test)]
pub(crate) fn fixture(with_map: bool) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let label = root.path().join("labels/frag");
    std::fs::create_dir_all(label.join("0")).unwrap();
    let mut attributes = serde_json::json!({
        "multiscales": [{"axes": [{"name": "y"}, {"name": "x"}], "datasets": [{"path": "0"}]}]
    });
    if with_map {
        attributes["segment_map"] = serde_json::json!({"version": 1, "path": "segment-map"});
        let map = SegmentMap::from_pairs([(1, 10), (2, 10), (3, 20), (4, 30)])
            .unwrap()
            .with_complete(true);
        SegmentMapStore::create(label.join("segment-map"), &map).unwrap();
    }
    std::fs::write(label.join(".zattrs"), attributes.to_string()).unwrap();
    std::fs::write(
        label.join("0/.zarray"),
        r#"{"zarr_format":2,"shape":[4,6],"chunks":[4,6],"dtype":"<u8","compressor":null,"fill_value":0,"order":"C","filters":null}"#,
    )
    .unwrap();
    let ids: [u64; 24] = [
        1, 1, 1, 2, 2, 2, //
        1, 1, 1, 2, 2, 2, //
        1, 1, 1, 2, 2, 2, //
        3, 3, 3, 4, 4, 4,
    ];
    std::fs::write(
        label.join("0/0.0"),
        ids.into_iter()
            .flat_map(u64::to_le_bytes)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    root
}

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_protocol::OrthogonalPlane;

    fn rgba(store: &FeatureStore, root: &Path, outline: bool) -> Vec<[u8; 4]> {
        let frame = store
            .label_plane_rgba_at(
                root,
                "frag",
                OrthogonalPlane::Xy,
                0,
                0,
                0,
                0,
                512,
                outline,
                None,
                1.0,
                0,
                None,
                None,
            )
            .unwrap();
        assert_eq!((frame.width(), frame.height()), (6, 4));
        frame.pixels().as_chunks::<4>().0.to_vec()
    }

    fn at(pixels: &[[u8; 4]], x: usize, y: usize) -> [u8; 4] {
        pixels[y * 6 + x]
    }

    #[test]
    fn tiles_colour_and_outline_segments_not_fragments() {
        let root = fixture(true);
        let store = FeatureStore::default();
        let filled = rgba(&store, root.path(), false);
        let colour = |id| super::super::hashed_color(id);
        assert_eq!(at(&filled, 0, 0), colour(10));
        assert_eq!(
            at(&filled, 5, 0),
            colour(10),
            "fragment 2 is drawn as segment 10"
        );
        assert_eq!(at(&filled, 0, 3), colour(20));
        assert_eq!(at(&filled, 5, 3), colour(30));
        // (2, 1) and (3, 1) sit on the fragment 1 | 2 seam inside segment 10: no outline.
        let outline = rgba(&store, root.path(), true);
        assert_eq!(at(&outline, 2, 1)[3], 0);
        assert_eq!(at(&outline, 3, 1)[3], 0);
        assert_ne!(
            at(&outline, 2, 2)[3],
            0,
            "segment 10 meets segment 20 below"
        );
        // Without a map the same seam is an outline between ids 1 and 2.
        let plain = fixture(false);
        let outline = rgba(&store, plain.path(), true);
        assert_ne!(at(&outline, 2, 1)[3], 0);
        assert_eq!(at(&rgba(&store, plain.path(), false), 5, 0), colour(2));
    }

    #[test]
    fn inspection_reports_fragment_and_segment() {
        let root = fixture(true);
        let store = FeatureStore::default();
        let picked = store.inspect_label(root.path(), "frag", 4, 1, 0).unwrap();
        assert_eq!(
            (picked.id, picked.fragment, picked.segment_map_revision),
            (10, Some(2), Some(0))
        );
        let plain = fixture(false);
        let picked = store.inspect_label(plain.path(), "frag", 4, 1, 0).unwrap();
        assert_eq!((picked.id, picked.fragment), (2, None));
        let manifest = store.manifest(root.path()).unwrap();
        assert!(manifest.labels[0].has_segment_map);
    }

    #[test]
    fn merge_conflict_and_undo_in_the_dataset_redraw_tiles() {
        let root = fixture(true);
        let store = FeatureStore::default();
        let status = store.segment_map_status(root.path(), "frag").unwrap();
        assert_eq!(
            (status.present, status.revision, status.storage),
            (true, 0, "dataset")
        );
        let before = rgba(&store, root.path(), true);
        let merged = store
            .merge_segments(
                root.path(),
                "frag",
                SegmentMergeRequest {
                    expected_revision: 0,
                    a: 20,
                    b: 30,
                },
                Some("tester".into()),
            )
            .unwrap();
        assert_eq!(merged.status.revision, 1);
        assert_eq!(merged.edit.moved_fragments, 1);
        let survivor = merged.edit.segments[0];
        let after = rgba(&store, root.path(), false);
        assert_eq!(at(&after, 0, 3), at(&after, 5, 3));
        assert_eq!(at(&after, 0, 3), super::super::hashed_color(survivor));
        assert_ne!(
            rgba(&store, root.path(), true),
            before,
            "the 20 | 30 outline is gone"
        );
        // A second client still at revision 0 is refused.
        let stale = store
            .merge_segments(
                root.path(),
                "frag",
                SegmentMergeRequest {
                    expected_revision: 0,
                    a: 10,
                    b: survivor,
                },
                None,
            )
            .unwrap_err();
        assert!(stale.contains("revision conflict"), "{stale}");
        let undone = store
            .undo_segment_map(
                root.path(),
                "frag",
                SegmentUndoRequest {
                    expected_revision: 1,
                },
                None,
            )
            .unwrap();
        assert_eq!(undone.status.revision, 2);
        assert!(!undone.status.can_undo);
        assert_eq!(rgba(&store, root.path(), true), before);
        // The edit is in the dataset's log, readable by a fresh process.
        let log = std::fs::read_to_string(root.path().join("labels/frag/segment-map/edits.jsonl"))
            .unwrap();
        assert_eq!(log.lines().count(), 2);
        assert!(log.contains("\"author\":\"tester\""));
        let fresh = FeatureStore::default();
        assert_eq!(
            fresh
                .segment_map_status(root.path(), "frag")
                .unwrap()
                .revision,
            2
        );
    }

    #[test]
    fn a_state_root_keeps_edits_out_of_the_dataset() {
        let root = fixture(true);
        let state = tempfile::tempdir().unwrap();
        let store = FeatureStore::with_state_root(Some(state.path().to_owned()));
        assert_eq!(
            store
                .segment_map_status(root.path(), "frag")
                .unwrap()
                .storage,
            "dataset"
        );
        store
            .merge_segments(
                root.path(),
                "frag",
                SegmentMergeRequest {
                    expected_revision: 0,
                    a: 10,
                    b: 20,
                },
                None,
            )
            .unwrap();
        let status = store.segment_map_status(root.path(), "frag").unwrap();
        assert_eq!((status.revision, status.storage), (1, "state"));
        let dataset_log =
            std::fs::read(root.path().join("labels/frag/segment-map/edits.jsonl")).unwrap();
        assert!(dataset_log.is_empty(), "the dataset map is untouched");
        let picked = store.inspect_label(root.path(), "frag", 0, 3, 0).unwrap();
        assert_eq!(
            picked.id, 10,
            "segment 20 merged into the larger segment 10"
        );
        // A server without the state root still sees the dataset's original map.
        let plain = FeatureStore::default();
        assert_eq!(
            plain
                .inspect_label(root.path(), "frag", 0, 3, 0)
                .unwrap()
                .id,
            20
        );
    }

    #[test]
    fn the_first_merge_on_a_plain_label_creates_its_map() {
        let root = fixture(false);
        let store = FeatureStore::default();
        let status = store.segment_map_status(root.path(), "frag").unwrap();
        assert_eq!((status.present, status.storage), (false, "none"));
        store
            .merge_segments(
                root.path(),
                "frag",
                SegmentMergeRequest {
                    expected_revision: 0,
                    a: 3,
                    b: 4,
                },
                None,
            )
            .unwrap();
        assert!(store::discover(&root.path().join("labels/frag"))
            .unwrap()
            .is_some());
        assert!(store.manifest(root.path()).unwrap().labels[0].has_segment_map);
        let picked = store.inspect_label(root.path(), "frag", 5, 3, 0).unwrap();
        assert_eq!((picked.id, picked.fragment), (3, Some(4)));
        assert!(store
            .merge_segments(
                root.path(),
                "frag",
                SegmentMergeRequest {
                    expected_revision: 1,
                    a: 0,
                    b: 4
                },
                None,
            )
            .unwrap_err()
            .contains("background"));
    }
}
