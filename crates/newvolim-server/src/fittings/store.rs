//! Durable fitting documents.
//!
//! Layout under `<state>/fittings/`:
//! ```text
//! <id>/current.json            newest revision
//! <id>/revisions/<rev>.json    retained revisions (the newest RETAINED_REVISIONS), for views that pin one
//! ```
//! Every write (whole document or one part) validates the complete result, assigns the next revision and replaces
//! `current.json` atomically. One process-wide lock serialises writers; reads use the in-memory copy.

use newvolim_fitting::{
    api::{ArrangementList, FittingList, WriteReceipt},
    Arrangement, Author, Fitting, LinkSet,
};
use std::{
    collections::BTreeMap,
    fmt, fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

/// Revisions kept on disk per fitting (the newest ones).
pub(crate) const RETAINED_REVISIONS: u64 = 32;

#[derive(Debug)]
pub(crate) enum FittingError {
    NotFound(String),
    Invalid(String),
    Conflict(String),
    Internal(String),
}

impl fmt::Display for FittingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(m) | Self::Invalid(m) | Self::Conflict(m) | Self::Internal(m) => f.write_str(m),
        }
    }
}

type Result<T> = std::result::Result<T, FittingError>;

#[derive(Clone, Default)]
pub(crate) struct FittingStore {
    root: Option<Arc<PathBuf>>,
    values: Arc<Mutex<BTreeMap<String, Arc<Fitting>>>>,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn internal(error: impl fmt::Display) -> FittingError {
    FittingError::Internal(error.to_string())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(internal)?;
    }
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, bytes).map_err(internal)?;
    fs::rename(&temp, path).map_err(internal)
}

/// Whether a write may proceed at `current` (0: absent).
fn check_expected(expected: Option<u64>, current: u64) -> Result<()> {
    match expected {
        Some(expected) if expected != current => Err(FittingError::Conflict(format!(
            "fitting is at revision {current}, not the expected {expected}"
        ))),
        _ => Ok(()),
    }
}

impl FittingStore {
    /// Load every fitting below `root` (none: in memory only). Unreadable documents are skipped with a message.
    pub(crate) fn open(root: Option<PathBuf>) -> std::result::Result<Self, String> {
        let mut values = BTreeMap::new();
        if let Some(root) = &root {
            fs::create_dir_all(root).map_err(|e| format!("create {}: {e}", root.display()))?;
            for entry in fs::read_dir(root).map_err(|e| format!("read {}: {e}", root.display()))? {
                let Ok(entry) = entry else { continue };
                let file = entry.path().join("current.json");
                if !file.is_file() {
                    continue;
                }
                match fs::read(&file)
                    .map_err(|e| e.to_string())
                    .and_then(|b| serde_json::from_slice::<Fitting>(&b).map_err(|e| e.to_string()))
                    .and_then(|f| f.validate().map(|()| f))
                {
                    Ok(fitting) if entry.file_name().to_str() == Some(fitting.id.as_str()) => {
                        values.insert(fitting.id.clone(), Arc::new(fitting));
                    }
                    Ok(_) => eprintln!("fitting {} skipped: id does not match its directory", file.display()),
                    Err(error) => eprintln!("fitting {} skipped: {error}", file.display()),
                }
            }
        }
        Ok(Self { root: root.map(Arc::new), values: Arc::new(Mutex::new(values)) })
    }

    fn dir(&self, id: &str) -> Option<PathBuf> {
        self.root.as_ref().map(|root| root.join(id))
    }

    fn check_id(id: &str) -> Result<()> {
        if newvolim_fitting::valid_fitting_id(id) {
            Ok(())
        } else {
            Err(FittingError::Invalid(format!("invalid fitting id {id:?}")))
        }
    }

    pub(crate) fn list(&self, dataset: Option<&str>, search: Option<&str>) -> Result<FittingList> {
        let values = self.values.lock().map_err(|_| internal("fitting lock poisoned"))?;
        let fittings = values
            .values()
            .filter(|f| dataset.is_none_or(|d| f.members.iter().any(|m| m.dataset_id == d)))
            .filter(|f| search.is_none_or(|s| f.search.as_ref().is_some_and(|r| r.source == s)))
            .map(|f| f.summary())
            .collect();
        Ok(FittingList { fittings })
    }

    pub(crate) fn get(&self, id: &str, revision: Option<u64>) -> Result<Arc<Fitting>> {
        Self::check_id(id)?;
        let current = self
            .values
            .lock()
            .map_err(|_| internal("fitting lock poisoned"))?
            .get(id)
            .cloned()
            .ok_or_else(|| FittingError::NotFound(format!("no fitting {id:?}")))?;
        match revision {
            None => Ok(current),
            Some(r) if r == current.revision => Ok(current),
            Some(r) => {
                let file = self
                    .dir(id)
                    .map(|dir| dir.join("revisions").join(format!("{r}.json")))
                    .filter(|file| file.is_file())
                    .ok_or_else(|| FittingError::NotFound(format!("fitting {id:?} revision {r} is not retained")))?;
                let bytes = fs::read(file).map_err(internal)?;
                serde_json::from_slice(&bytes).map(Arc::new).map_err(internal)
            }
        }
    }

    pub(crate) fn arrangements(&self, id: &str, author: Option<Author>) -> Result<ArrangementList> {
        let fitting = self.get(id, None)?;
        Ok(ArrangementList {
            fitting: fitting.id.clone(),
            revision: fitting.revision,
            arrangements: fitting
                .arrangements
                .iter()
                .filter(|a| author.is_none_or(|author| a.author == author))
                .cloned()
                .collect(),
        })
    }

    /// Validate `edit`'s result, assign the next revision and persist it. `edit` receives the current document
    /// (`None` when absent).
    fn commit(
        &self,
        id: &str,
        expected: Option<u64>,
        edit: impl FnOnce(Option<&Fitting>) -> Result<Fitting>,
    ) -> Result<WriteReceipt> {
        Self::check_id(id)?;
        let mut values = self.values.lock().map_err(|_| internal("fitting lock poisoned"))?;
        let current = values.get(id).cloned();
        check_expected(expected, current.as_ref().map_or(0, |f| f.revision))?;
        let mut next = edit(current.as_deref())?;
        if next.id != id {
            return Err(FittingError::Invalid(format!("document id {:?} does not match the path id {id:?}", next.id)));
        }
        let now = now_ms();
        next.revision = current.as_ref().map_or(1, |f| f.revision + 1);
        next.updated_at_ms = now;
        for arrangement in &mut next.arrangements {
            if arrangement.created_at_ms == 0 {
                arrangement.created_at_ms = now;
            }
        }
        next.validate().map_err(FittingError::Invalid)?;
        if let Some(dir) = self.dir(id) {
            let bytes = serde_json::to_vec(&next).map_err(internal)?;
            write_atomic(&dir.join("revisions").join(format!("{}.json", next.revision)), &bytes)?;
            write_atomic(&dir.join("current.json"), &bytes)?;
            if next.revision > RETAINED_REVISIONS {
                let _ = fs::remove_file(dir.join("revisions").join(format!("{}.json", next.revision - RETAINED_REVISIONS)));
            }
        }
        let receipt = WriteReceipt { id: id.to_owned(), revision: next.revision, updated_at_ms: now };
        values.insert(id.to_owned(), Arc::new(next));
        Ok(receipt)
    }

    /// Replace the whole document. User-saved arrangements the new document does not mention are kept (their
    /// placements of members that no longer exist are dropped), so a producer's republish never loses a hand pose.
    pub(crate) fn put(&self, id: &str, expected: Option<u64>, fitting: Fitting) -> Result<WriteReceipt> {
        self.commit(id, expected, move |current| {
            let mut next = fitting;
            if let Some(current) = current {
                let members = next.member_ids().into_iter().map(str::to_owned).collect::<std::collections::HashSet<_>>();
                let carried: Vec<Arrangement> = current
                    .arrangements
                    .iter()
                    .filter(|a| a.author == Author::User && !next.arrangements.iter().any(|n| n.id == a.id))
                    .map(|a| {
                        let mut a = a.clone();
                        a.placements.retain(|p| members.contains(&p.member));
                        a
                    })
                    .collect();
                next.arrangements.extend(carried);
            }
            Ok(next)
        })
    }

    fn existing(current: Option<&Fitting>, id: &str) -> Result<Fitting> {
        current.cloned().ok_or_else(|| FittingError::NotFound(format!("no fitting {id:?}; publish it whole first")))
    }

    fn part_id(path_part: &str, body_id: &mut String) -> Result<()> {
        if body_id.is_empty() {
            *body_id = path_part.to_owned();
        }
        if body_id != path_part {
            return Err(FittingError::Invalid(format!("body id {body_id:?} does not match the path {path_part:?}")));
        }
        Ok(())
    }

    pub(crate) fn put_arrangement(
        &self,
        id: &str,
        part: &str,
        expected: Option<u64>,
        mut arrangement: Arrangement,
    ) -> Result<WriteReceipt> {
        Self::part_id(part, &mut arrangement.id)?;
        self.commit(id, expected, move |current| {
            let mut next = Self::existing(current, id)?;
            arrangement.created_at_ms = 0;
            match next.arrangements.iter_mut().find(|a| a.id == arrangement.id) {
                Some(slot) => *slot = arrangement,
                None => next.arrangements.push(arrangement),
            }
            Ok(next)
        })
    }

    pub(crate) fn delete_arrangement(&self, id: &str, part: &str, expected: Option<u64>) -> Result<WriteReceipt> {
        self.commit(id, expected, move |current| {
            let mut next = Self::existing(current, id)?;
            if next.questions.iter().any(|q| {
                q.arrangement.as_deref() == Some(part) || q.alternatives.iter().any(|a| a.arrangement == part)
            }) {
                return Err(FittingError::Conflict(format!("arrangement {part:?} is referenced by a question")));
            }
            let before = next.arrangements.len();
            next.arrangements.retain(|a| a.id != part);
            if next.arrangements.len() == before {
                return Err(FittingError::NotFound(format!("no arrangement {part:?}")));
            }
            Ok(next)
        })
    }

    pub(crate) fn put_link_set(&self, id: &str, part: &str, expected: Option<u64>, mut set: LinkSet) -> Result<WriteReceipt> {
        Self::part_id(part, &mut set.id)?;
        self.commit(id, expected, move |current| {
            let mut next = Self::existing(current, id)?;
            match next.link_sets.iter_mut().find(|s| s.id == set.id) {
                Some(slot) => *slot = set,
                None => next.link_sets.push(set),
            }
            Ok(next)
        })
    }

    pub(crate) fn delete_link_set(&self, id: &str, part: &str, expected: Option<u64>) -> Result<WriteReceipt> {
        self.commit(id, expected, move |current| {
            let mut next = Self::existing(current, id)?;
            let before = next.link_sets.len();
            next.link_sets.retain(|s| s.id != part);
            if next.link_sets.len() == before {
                return Err(FittingError::NotFound(format!("no link set {part:?}")));
            }
            Ok(next)
        })
    }
}
