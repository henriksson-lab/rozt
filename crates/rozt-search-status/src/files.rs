//! Reading a catalog's status files and writing into its decision inbox.

use crate::api::{
    EventPage, EventQuery, KindCount, SubmittedDecision, DEFAULT_EVENT_PAGE, MAX_EVENT_PAGE,
};
use crate::decision::{Decision, RETRACT};
use crate::status::{Event, StatusDoc};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Event logs larger than this are read from the tail only.
pub const MAX_EVENT_LOG_READ: u64 = 64 << 20;

/// Paths of one status source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogPaths {
    pub catalog_root: PathBuf,
    pub status_dir: PathBuf,
}

impl CatalogPaths {
    /// Accept a catalog root (containing `status/`) or the `status/` directory itself.
    pub fn resolve(path: &Path) -> io::Result<CatalogPaths> {
        let path = fs::canonicalize(path)?;
        if !path.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not a directory", path.display()),
            ));
        }
        let looks_like_status = |p: &Path| {
            p.join("latest.json").is_file()
                || p.join("events.jsonl").is_file()
                || p.join("runs").is_dir()
        };
        if path.join("status").is_dir() || path.join("catalog.json").is_file() {
            return Ok(CatalogPaths {
                status_dir: path.join("status"),
                catalog_root: path,
            });
        }
        if looks_like_status(&path) {
            let root = path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| path.clone());
            return Ok(CatalogPaths {
                catalog_root: root,
                status_dir: path,
            });
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{} is neither a catalog (with status/ or catalog.json) nor a status directory",
                path.display()
            ),
        ))
    }

    pub fn latest(&self) -> PathBuf {
        self.status_dir.join("latest.json")
    }

    pub fn run_snapshot(&self, run_id: &str) -> io::Result<PathBuf> {
        check_name(run_id)?;
        Ok(self
            .status_dir
            .join("runs")
            .join(run_id)
            .join("snapshot.json"))
    }

    pub fn events(&self) -> PathBuf {
        self.status_dir.join("events.jsonl")
    }

    pub fn inbox(&self) -> PathBuf {
        self.catalog_root.join("decisions/inbox")
    }

    pub fn ingested(&self) -> PathBuf {
        self.catalog_root.join("decisions/ingested")
    }

    /// The decision inbox exists (the manager created the catalog's decision directories).
    pub fn has_inbox(&self) -> bool {
        self.inbox().is_dir()
    }
}

/// Run IDs and file stems: letters, digits, `-`, `_`, `.`, not starting with `.`.
pub fn check_name(s: &str) -> io::Result<()> {
    let ok = !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('.')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid name {s:?}"),
        ))
    }
}

fn invalid(e: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.to_string())
}

pub fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn mtime(path: &Path) -> f64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Read the newest snapshot, or the last snapshot of `run_id`. Returns the document and the file's mtime.
pub fn read_snapshot(paths: &CatalogPaths, run_id: Option<&str>) -> io::Result<(StatusDoc, f64)> {
    let p = match run_id {
        Some(r) => paths.run_snapshot(r)?,
        None => paths.latest(),
    };
    let text = fs::read_to_string(&p)?;
    let doc: StatusDoc =
        serde_json::from_str(&text).map_err(|e| invalid(format!("{}: {e}", p.display())))?;
    doc.check_schema().map_err(invalid)?;
    Ok((doc, mtime(&p)))
}

fn csv_set(s: &Option<String>) -> Option<BTreeSet<String>> {
    s.as_ref()
        .map(|s| {
            s.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect::<BTreeSet<_>>()
        })
        .filter(|s| !s.is_empty())
}

/// Read a page of the event log.
pub fn read_events(paths: &CatalogPaths, q: &EventQuery) -> io::Result<EventPage> {
    let p = paths.events();
    let mut f = match fs::File::open(&p) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(EventPage::default()),
        Err(e) => return Err(e),
    };
    let len = f.metadata()?.len();
    let truncated = len > MAX_EVENT_LOG_READ;
    let mut buf = Vec::new();
    if truncated {
        f.seek(SeekFrom::Start(len - MAX_EVENT_LOG_READ))?;
    }
    f.take(MAX_EVENT_LOG_READ).read_to_end(&mut buf)?;
    Ok(event_page(&String::from_utf8_lossy(&buf), truncated, q))
}

/// A page of events from the text of an event log (`truncated`: the text starts mid-log, its first line is
/// dropped as probably partial). Shared by the file and object-store readers.
pub(crate) fn event_page(text: &str, truncated: bool, q: &EventQuery) -> EventPage {
    let mut lines: Vec<&str> = text.lines().collect();
    if truncated && !lines.is_empty() {
        lines.remove(0); // probably a partial line
    }
    let levels = csv_set(&q.level);
    let kinds = csv_set(&q.kind);
    let needle = q
        .text
        .as_ref()
        .map(|t| t.to_lowercase())
        .filter(|t| !t.is_empty());
    let limit = q
        .limit
        .unwrap_or(DEFAULT_EVENT_PAGE)
        .clamp(1, MAX_EVENT_PAGE) as usize;
    let mut kind_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut matching: Vec<Event> = Vec::new();
    let mut skipped = 0u64;
    let mut newest: Option<u64> = None;
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let e: Event = match serde_json::from_str(line) {
            Ok(e) => e,
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        newest = Some(newest.map_or(e.seq, |n| n.max(e.seq)));
        *kind_counts.entry(e.kind.clone()).or_default() += 1;
        if levels.as_ref().is_some_and(|l| !l.contains(&e.level))
            || kinds.as_ref().is_some_and(|k| !k.contains(&e.kind))
            || q.run_id
                .as_ref()
                .is_some_and(|r| !r.is_empty() && *r != e.run_id)
            || needle.as_ref().is_some_and(|n| {
                !e.subject.to_lowercase().contains(n) && !e.message.to_lowercase().contains(n)
            })
        {
            continue;
        }
        matching.push(e);
    }
    let n_matching = matching.len() as u64;
    // newest first; the log is append-only so seq is increasing, but sort to be safe
    matching.sort_by(|a, b| b.seq.cmp(&a.seq));
    let mut page: Vec<Event> = matching
        .into_iter()
        .filter(|e| q.before.is_none_or(|b| e.seq < b) && q.after.is_none_or(|a| e.seq > a))
        .take(limit + 1)
        .collect();
    let more = page.len() > limit;
    page.truncate(limit);
    let next_before = if more {
        page.last().map(|e| e.seq)
    } else {
        None
    };
    let mut kinds: Vec<KindCount> = kind_counts
        .into_iter()
        .map(|(kind, count)| KindCount { kind, count })
        .collect();
    kinds.sort_by(|a, b| b.count.cmp(&a.count).then(a.kind.cmp(&b.kind)));
    EventPage {
        events: page,
        next_before,
        newest_seq: newest,
        matching: n_matching,
        kinds,
        skipped_lines: skipped,
        truncated,
    }
}

/// Write `bytes` to `path` atomically (temporary dot-file in the same directory, then rename); readers skip
/// dot-files.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| invalid("no parent directory"))?;
    let name = path
        .file_name()
        .ok_or_else(|| invalid("no file name"))?
        .to_string_lossy()
        .to_string();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)
}

/// Write a decision into the inbox as `<key>.json`. Returns the key. Writing the same decision twice is a no-op.
pub fn submit_decision(paths: &CatalogPaths, d: &Decision) -> io::Result<String> {
    let key = d.key().map_err(invalid)?;
    let inbox = paths.inbox();
    if !inbox.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("no decision inbox at {}", inbox.display()),
        ));
    }
    let path = inbox.join(format!("{key}.json"));
    if path.exists() || paths.ingested().join(format!("{key}.json")).exists() {
        return Ok(key);
    }
    let bytes = serde_json::to_vec_pretty(d).map_err(invalid)?;
    write_atomic(&path, &bytes)?;
    Ok(key)
}

fn read_decision_dir(dir: &Path, ingested: bool, out: &mut Vec<SubmittedDecision>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Some(name) = p.file_name().map(|n| n.to_string_lossy().to_string()) else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(".json") {
            continue;
        }
        let Ok(bytes) = fs::read(&p) else {
            continue;
        };
        out.extend(parse_decision(&bytes, ingested));
    }
}

/// A decision file's content as a submitted decision (`None`: not a decision).
pub(crate) fn parse_decision(bytes: &[u8], ingested: bool) -> Option<SubmittedDecision> {
    let d = serde_json::from_slice::<Decision>(bytes).ok()?;
    let key = d.key().ok()?;
    Some(SubmittedDecision {
        key,
        decision: d,
        ingested,
        withdrawn: false,
    })
}

/// Decisions in the inbox and the ingested directory, newest first, with `withdrawn` set for those a retract names.
pub fn list_decisions(paths: &CatalogPaths) -> Vec<SubmittedDecision> {
    let mut all = Vec::new();
    read_decision_dir(&paths.ingested(), true, &mut all);
    read_decision_dir(&paths.inbox(), false, &mut all);
    resolve_decisions(all)
}

/// Deduplicate (ingested first), mark withdrawn ones, newest first.
pub(crate) fn resolve_decisions(mut all: Vec<SubmittedDecision>) -> Vec<SubmittedDecision> {
    let mut seen = BTreeSet::new();
    all.retain(|d| seen.insert(d.key.clone()));
    let retracted: BTreeSet<String> = all
        .iter()
        .filter(|d| d.decision.kind == RETRACT)
        .filter_map(|d| d.decision.supersedes.clone())
        .collect();
    for d in &mut all {
        d.withdrawn = retracted.contains(&d.key);
    }
    all.sort_by(|a, b| {
        b.decision
            .time
            .partial_cmp(&a.decision.time)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    all
}

/// Find a decision by key in the inbox or the ingested directory.
pub fn find_decision(paths: &CatalogPaths, key: &str) -> io::Result<Option<SubmittedDecision>> {
    check_name(key)?;
    for (dir, ingested) in [(paths.inbox(), false), (paths.ingested(), true)] {
        let p = dir.join(format!("{key}.json"));
        if let Ok(text) = fs::read_to_string(&p) {
            let d: Decision = serde_json::from_str(&text).map_err(invalid)?;
            return Ok(Some(SubmittedDecision {
                key: key.into(),
                decision: d,
                ingested,
                withdrawn: false,
            }));
        }
    }
    Ok(list_decisions(paths).into_iter().find(|d| d.key == key))
}
