//! Registered search status sources and their file-backed operations.
//!
//! A source is a catalog directory (or its `status/` directory) under an allowed search root, or (feature
//! `source-s3`, command line only) a catalog in an object store, `s3://bucket/prefix`. ROZT only reads the status
//! objects a search manager writes and drops decisions into the catalog's decision inbox; it never writes the
//! catalog index or status.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

use newvolim_io::LocalSourcePolicy;
use newvolim_search_status::{
    api::{
        decision_from_answer, retract_decision, AnswerRequest, DecisionReceipt, EventPage,
        EventQuery, QuestionQueue, RegisterSourceRequest, SnapshotResponse, SourceList,
        SourceSummary, WithdrawRequest,
    },
    files::{self, CatalogPaths},
    Decision, QuestionStatus,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SearchStatusError {
    NotFound(String),
    Invalid(String),
    Forbidden(String),
    Conflict(String),
    Internal(String),
}

impl std::fmt::Display for SearchStatusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(m)
            | Self::Invalid(m)
            | Self::Forbidden(m)
            | Self::Conflict(m)
            | Self::Internal(m) => f.write_str(m),
        }
    }
}

type Result<T> = std::result::Result<T, SearchStatusError>;

fn io_error(context: &str, error: std::io::Error) -> SearchStatusError {
    match error.kind() {
        std::io::ErrorKind::NotFound => SearchStatusError::NotFound(format!("{context}: {error}")),
        std::io::ErrorKind::InvalidInput => {
            SearchStatusError::Invalid(format!("{context}: {error}"))
        }
        std::io::ErrorKind::InvalidData => {
            SearchStatusError::Conflict(format!("{context}: {error}"))
        }
        _ => SearchStatusError::Internal(format!("{context}: {error}")),
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct SourceRecord {
    id: String,
    label: String,
    path: PathBuf,
    /// Given on the command line (not persisted, cannot be replaced over HTTP).
    #[serde(skip)]
    configured: bool,
}

/// Where a source's catalog lives.
enum CatalogAccess {
    Files(CatalogPaths),
    #[cfg(feature = "source-s3")]
    Object(newvolim_search_status::object_store::ObjectCatalog),
}

fn is_object_location(path: &Path) -> bool {
    path.to_string_lossy().starts_with("s3://")
}

impl CatalogAccess {
    fn open(path: &Path) -> std::io::Result<CatalogAccess> {
        if is_object_location(path) {
            #[cfg(feature = "source-s3")]
            return Ok(CatalogAccess::Object(
                newvolim_search_status::object_store::ObjectCatalog::open(&path.to_string_lossy())?,
            ));
            #[cfg(not(feature = "source-s3"))]
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "S3 catalogs need the server feature source-s3",
            ));
        }
        CatalogPaths::resolve(path).map(CatalogAccess::Files)
    }

    fn read_snapshot(
        &self,
        run: Option<&str>,
    ) -> std::io::Result<(newvolim_search_status::StatusDoc, f64)> {
        match self {
            CatalogAccess::Files(p) => files::read_snapshot(p, run),
            #[cfg(feature = "source-s3")]
            CatalogAccess::Object(o) => o.read_snapshot(run),
        }
    }

    fn read_events(&self, q: &EventQuery) -> std::io::Result<EventPage> {
        match self {
            CatalogAccess::Files(p) => files::read_events(p, q),
            #[cfg(feature = "source-s3")]
            CatalogAccess::Object(o) => o.read_events(q),
        }
    }

    fn list_decisions(&self) -> Vec<newvolim_search_status::api::SubmittedDecision> {
        match self {
            CatalogAccess::Files(p) => files::list_decisions(p),
            #[cfg(feature = "source-s3")]
            CatalogAccess::Object(o) => o.list_decisions().unwrap_or_default(),
        }
    }

    fn find_decision(
        &self,
        key: &str,
    ) -> std::io::Result<Option<newvolim_search_status::api::SubmittedDecision>> {
        match self {
            CatalogAccess::Files(p) => files::find_decision(p, key),
            #[cfg(feature = "source-s3")]
            CatalogAccess::Object(o) => o.find_decision(key),
        }
    }

    fn has_inbox(&self) -> bool {
        match self {
            CatalogAccess::Files(p) => p.has_inbox(),
            // an object store has no directories: the inbox is a key prefix and always writable
            #[cfg(feature = "source-s3")]
            CatalogAccess::Object(_) => true,
        }
    }

    fn catalog_root(&self) -> PathBuf {
        match self {
            CatalogAccess::Files(p) => p.catalog_root.clone(),
            #[cfg(feature = "source-s3")]
            CatalogAccess::Object(o) => PathBuf::from(o.location()),
        }
    }
}

#[derive(Default)]
struct Inner {
    sources: RwLock<BTreeMap<String, SourceRecord>>,
    registry_file: Option<PathBuf>,
    policy: LocalSourcePolicy,
}

/// Registered search status sources. Cheap to clone.
#[derive(Clone, Default)]
pub(crate) struct SearchStatusStore {
    inner: Arc<Inner>,
}

pub(crate) fn valid_source_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Parse `ID=DIR` command-line values.
pub(crate) fn parse_source_args(
    values: &[String],
) -> std::result::Result<Vec<(String, PathBuf)>, String> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for value in values {
        let (id, path) = value
            .split_once('=')
            .ok_or_else(|| format!("--search-status expects ID=DIR, got {value:?}"))?;
        if !valid_source_id(id) {
            return Err(format!("invalid search status source ID {id:?}"));
        }
        if out.iter().any(|(existing, _)| existing == id) {
            return Err(format!("duplicate search status source ID {id:?}"));
        }
        out.push((id.to_owned(), PathBuf::from(path)));
    }
    Ok(out)
}

impl SearchStatusStore {
    /// `state_root`: where HTTP registrations persist (none: in memory only). `policy`: roots under which sources
    /// may live. `configured`: sources from the command line.
    pub(crate) fn open(
        state_root: Option<&Path>,
        policy: LocalSourcePolicy,
        configured: Vec<(String, PathBuf)>,
    ) -> std::result::Result<Self, String> {
        let registry_file = state_root.map(|root| root.join("search-status").join("sources.json"));
        let mut sources = BTreeMap::new();
        if let Some(file) = &registry_file {
            match fs::read(file) {
                Ok(bytes) => {
                    let records: Vec<SourceRecord> = serde_json::from_slice(&bytes)
                        .map_err(|error| format!("parse {}: {error}", file.display()))?;
                    for record in records {
                        // A persisted source whose directory left the allowed roots is dropped, not fatal.
                        match policy.authorize(&record.path) {
                            Ok(path) => {
                                sources.insert(record.id.clone(), SourceRecord { path, ..record });
                            }
                            Err(error) => {
                                eprintln!("search status source {} skipped: {error}", record.id)
                            }
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("read {}: {error}", file.display())),
            }
        }
        for (id, path) in configured {
            // an object-store catalog is outside the local roots by construction (command line only)
            let path = if is_object_location(&path) {
                path
            } else {
                policy
                    .authorize(&path)
                    .map_err(|error| format!("search status source {id}: {error}"))?
            };
            CatalogAccess::open(&path)
                .map_err(|error| format!("search status source {id}: {error}"))?;
            sources.insert(
                id.clone(),
                SourceRecord {
                    label: id.clone(),
                    id,
                    path,
                    configured: true,
                },
            );
        }
        Ok(Self {
            inner: Arc::new(Inner {
                sources: RwLock::new(sources),
                registry_file,
                policy,
            }),
        })
    }

    fn record(&self, id: &str) -> Result<SourceRecord> {
        self.inner
            .sources
            .read()
            .map_err(|_| {
                SearchStatusError::Internal("search status registry lock poisoned".into())
            })?
            .get(id)
            .cloned()
            .ok_or_else(|| SearchStatusError::NotFound(format!("no search status source {id:?}")))
    }

    fn paths(&self, id: &str) -> Result<(SourceRecord, CatalogAccess)> {
        let record = self.record(id)?;
        let paths = CatalogAccess::open(&record.path).map_err(|e| io_error("status source", e))?;
        Ok((record, paths))
    }

    /// The catalog root of a source, for a search job's input (`s3://...` for an object-store catalog).
    pub(crate) fn catalog_root(&self, id: &str) -> Result<PathBuf> {
        Ok(self.paths(id)?.1.catalog_root())
    }

    fn summary(record: &SourceRecord, paths: Option<&CatalogAccess>) -> SourceSummary {
        let mut s = SourceSummary {
            id: record.id.clone(),
            label: record.label.clone(),
            has_status: false,
            title: None,
            subject: None,
            run_id: None,
            state: None,
            updated: None,
            open_questions: 0,
            can_answer: paths.is_some_and(CatalogAccess::has_inbox),
            error: None,
        };
        let Some(paths) = paths else {
            s.error = Some("directory is not readable as a catalog".into());
            return s;
        };
        match paths.read_snapshot(None) {
            Ok((doc, _)) => {
                s.has_status = true;
                s.title = Some(doc.header.title.clone());
                s.subject = Some(doc.header.subject.clone());
                s.run_id = Some(doc.header.run_id.clone());
                s.state = Some(doc.header.state);
                s.updated = Some(doc.header.updated);
                s.open_questions = doc
                    .questions
                    .iter()
                    .filter(|q| q.status == QuestionStatus::Open)
                    .count() as u64;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => s.error = Some(error.to_string()),
        }
        s
    }

    pub(crate) fn list(&self) -> Result<SourceList> {
        let records: Vec<SourceRecord> = self
            .inner
            .sources
            .read()
            .map_err(|_| {
                SearchStatusError::Internal("search status registry lock poisoned".into())
            })?
            .values()
            .cloned()
            .collect();
        let sources = records
            .iter()
            .map(|r| {
                let paths = CatalogAccess::open(&r.path).ok();
                Self::summary(r, paths.as_ref())
            })
            .collect();
        Ok(SourceList { sources })
    }

    pub(crate) fn register(&self, request: RegisterSourceRequest) -> Result<SourceSummary> {
        if !valid_source_id(&request.id) {
            return Err(SearchStatusError::Invalid(format!(
                "invalid source ID {:?}",
                request.id
            )));
        }
        let path = self
            .inner
            .policy
            .authorize(&request.path)
            .map_err(|error| SearchStatusError::Forbidden(error.to_string()))?;
        let paths = CatalogAccess::open(&path).map_err(|e| io_error("status source", e))?;
        let label = if request.label.trim().is_empty() {
            request.id.clone()
        } else {
            request.label.trim().to_owned()
        };
        let record = SourceRecord {
            id: request.id.clone(),
            label,
            path,
            configured: false,
        };
        {
            let mut sources = self.inner.sources.write().map_err(|_| {
                SearchStatusError::Internal("search status registry lock poisoned".into())
            })?;
            if sources
                .get(&request.id)
                .is_some_and(|existing| existing.configured)
            {
                return Err(SearchStatusError::Conflict(format!(
                    "source {:?} is configured on the server command line",
                    request.id
                )));
            }
            sources.insert(record.id.clone(), record.clone());
            self.persist(&sources)?;
        }
        Ok(Self::summary(&record, Some(&paths)))
    }

    fn persist(&self, sources: &BTreeMap<String, SourceRecord>) -> Result<()> {
        let Some(file) = &self.inner.registry_file else {
            return Ok(());
        };
        let records: Vec<&SourceRecord> = sources.values().filter(|r| !r.configured).collect();
        let bytes = serde_json::to_vec_pretty(&records)
            .map_err(|e| SearchStatusError::Internal(e.to_string()))?;
        let dir = file.parent().expect("registry file has a parent");
        fs::create_dir_all(dir).map_err(|e| io_error("create search status registry", e))?;
        let tmp = dir.join(".sources.json.tmp");
        fs::write(&tmp, bytes).map_err(|e| io_error("write search status registry", e))?;
        fs::rename(&tmp, file).map_err(|e| io_error("publish search status registry", e))
    }

    pub(crate) fn snapshot(&self, id: &str, run: Option<&str>) -> Result<SnapshotResponse> {
        let (record, paths) = self.paths(id)?;
        let (doc, file_mtime) = paths
            .read_snapshot(run)
            .map_err(|e| io_error("status snapshot", e))?;
        Ok(SnapshotResponse {
            source: Self::summary(&record, Some(&paths)),
            doc,
            file_mtime,
            server_time: files::unix_now(),
        })
    }

    pub(crate) fn events(&self, id: &str, query: &EventQuery) -> Result<EventPage> {
        let (_, paths) = self.paths(id)?;
        paths
            .read_events(query)
            .map_err(|e| io_error("event log", e))
    }

    pub(crate) fn questions(&self, id: &str) -> Result<QuestionQueue> {
        let (_, paths) = self.paths(id)?;
        let (doc, _) = paths
            .read_snapshot(None)
            .map_err(|e| io_error("status snapshot", e))?;
        let mut questions = doc.questions;
        questions.sort_by(|a, b| {
            b.priority
                .partial_cmp(&a.priority)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let submitted = paths
            .list_decisions()
            .into_iter()
            .filter(|d| {
                d.decision.answers.is_some()
                    || d.decision.kind == newvolim_search_status::decision::RETRACT
            })
            .collect();
        Ok(QuestionQueue {
            run_id: doc.header.run_id,
            state: doc.header.state,
            updated: doc.header.updated,
            questions,
            submitted,
            can_answer: paths.has_inbox(),
        })
    }

    fn write_decision(&self, access: &CatalogAccess, decision: Decision) -> Result<DecisionReceipt> {
        let key = match access {
            CatalogAccess::Files(paths) => {
                // The inbox must stay inside the registered catalog (no symlink out of it).
                let inbox =
                    fs::canonicalize(paths.inbox()).map_err(|e| io_error("decision inbox", e))?;
                if !inbox.starts_with(&paths.catalog_root) {
                    return Err(SearchStatusError::Forbidden(
                        "decision inbox leaves the catalog directory".into(),
                    ));
                }
                files::submit_decision(paths, &decision)
                    .map_err(|e| io_error("write decision", e))?
            }
            #[cfg(feature = "source-s3")]
            CatalogAccess::Object(o) => o
                .submit_decision(&decision)
                .map_err(|e| io_error("write decision", e))?,
        };
        Ok(DecisionReceipt {
            inbox_file: format!("{key}.json"),
            key,
            decision,
        })
    }

    pub(crate) fn answer(
        &self,
        id: &str,
        actor: &str,
        request: AnswerRequest,
    ) -> Result<DecisionReceipt> {
        let (_, paths) = self.paths(id)?;
        let (doc, _) = paths
            .read_snapshot(None)
            .map_err(|e| io_error("status snapshot", e))?;
        let question = doc
            .questions
            .iter()
            .find(|q| q.id == request.question_id)
            .ok_or_else(|| {
                SearchStatusError::NotFound(format!(
                    "no question {:?} in the newest status",
                    request.question_id
                ))
            })?;
        let decision = decision_from_answer(question, &request, actor, files::unix_now())
            .map_err(SearchStatusError::Invalid)?;
        self.write_decision(&paths, decision)
    }

    pub(crate) fn withdraw(
        &self,
        id: &str,
        actor: &str,
        request: WithdrawRequest,
    ) -> Result<DecisionReceipt> {
        let (_, paths) = self.paths(id)?;
        let old = paths
            .find_decision(&request.key)
            .map_err(|e| io_error("decision", e))?
            .ok_or_else(|| SearchStatusError::NotFound(format!("no decision {}", request.key)))?;
        if old.decision.kind == newvolim_search_status::decision::RETRACT {
            return Err(SearchStatusError::Invalid(
                "a withdrawal cannot be withdrawn".into(),
            ));
        }
        let decision = retract_decision(
            &old.decision,
            &request.key,
            actor,
            files::unix_now(),
            &request.note,
        );
        self.write_decision(&paths, decision)
    }
}
