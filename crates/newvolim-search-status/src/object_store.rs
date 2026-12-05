//! A catalog in an object store (feature `object-store`, OpenDAL): the same status objects and decision inbox as
//! [`crate::files`], for catalogs that live on S3 (`s3://BUCKET/PREFIX`). Layout (the manager's
//! `evidence-catalog/2`):
//! ```text
//! status/latest.json                 newest snapshot          status/runs/<run>/snapshot.json   per run
//! status/events.jsonl                event log (filesystem)   status/events/<run>-<n>.jsonl     chunks (S3)
//! decisions/inbox/<key>.json         one object per decision, written here with If-None-Match (never overwrites)
//! decisions/ingested/<key>.json      after the manager ingested it
//! ```
//! No renames and no appends. Calls block (`pollster`, as newvolim-io's S3 reader): call them from blocking
//! threads inside the server's runtime.
//!
//! S3 locations take the environment of the AWS SDK: `AWS_PROFILE`, `AWS_REGION` (default `us-east-1`), credentials,
//! and `ASM_S3_ENDPOINT` / `AWS_ENDPOINT_URL` for an S3-compatible endpoint.

use crate::api::{EventPage, EventQuery, SubmittedDecision};
use crate::decision::Decision;
use crate::files::{check_name, event_page, parse_decision, resolve_decisions, MAX_EVENT_LOG_READ};
use crate::status::StatusDoc;
use opendal::options::{ListOptions, WriteOptions};
use opendal::{ErrorKind, Operator};
use std::io;

/// A catalog root in an object store.
#[derive(Clone, Debug)]
pub struct ObjectCatalog {
    op: Operator,
    location: String,
}

fn err(e: opendal::Error) -> io::Error {
    let kind = match e.kind() {
        ErrorKind::NotFound => io::ErrorKind::NotFound,
        ErrorKind::PermissionDenied => io::ErrorKind::PermissionDenied,
        ErrorKind::AlreadyExists | ErrorKind::ConditionNotMatch => io::ErrorKind::AlreadyExists,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, e.to_string())
}

fn invalid(e: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.to_string())
}

/// `s3://bucket/prefix` -> (bucket, prefix).
pub fn parse_s3(location: &str) -> Option<(String, String)> {
    let rest = location.strip_prefix("s3://")?;
    let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
    (!bucket.is_empty()).then(|| (bucket.to_string(), prefix.trim_matches('/').to_string()))
}

impl ObjectCatalog {
    /// Open `s3://bucket/prefix`. Nothing is contacted until the first read.
    pub fn open(location: &str) -> io::Result<ObjectCatalog> {
        let (bucket, prefix) = parse_s3(location).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{location}: not an s3://bucket/prefix location"),
            )
        })?;
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let mut b = opendal::services::S3::default()
            .bucket(&bucket)
            .root(&format!("/{prefix}"))
            .region(
                &env("AWS_REGION")
                    .or_else(|| env("AWS_DEFAULT_REGION"))
                    .unwrap_or_else(|| "us-east-1".into()),
            );
        if let Some(e) = env("ASM_S3_ENDPOINT").or_else(|| env("AWS_ENDPOINT_URL")) {
            b = b.endpoint(&e);
        }
        if let Some(p) = env("AWS_PROFILE") {
            b = b.profile(&p);
        }
        let op = Operator::new(b).map_err(err)?;
        Ok(ObjectCatalog {
            op,
            location: location.to_string(),
        })
    }

    /// Any OpenDAL operator rooted at a catalog (tests use the memory service).
    pub fn from_operator(op: Operator, location: &str) -> ObjectCatalog {
        ObjectCatalog {
            op,
            location: location.to_string(),
        }
    }

    pub fn location(&self) -> &str {
        &self.location
    }

    /// An object and its modification time; `None` if it does not exist.
    fn read(&self, key: &str) -> io::Result<Option<(Vec<u8>, f64)>> {
        let meta = match pollster::block_on(self.op.stat(key)) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(err(e)),
        };
        let mtime = meta
            .last_modified()
            .map(|t| t.into_inner().as_millisecond() as f64 / 1000.0)
            .unwrap_or(0.0);
        match pollster::block_on(self.op.read(key)) {
            Ok(b) => Ok(Some((b.to_vec(), mtime))),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(err(e)),
        }
    }

    /// Keys under a prefix (recursive), sorted.
    fn list(&self, prefix: &str) -> io::Result<Vec<String>> {
        let entries = match pollster::block_on(self.op.list_options(
            prefix,
            ListOptions {
                recursive: true,
                ..Default::default()
            },
        )) {
            Ok(v) => v,
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(err(e)),
        };
        let mut keys: Vec<String> = entries
            .into_iter()
            .filter(|e| e.metadata().is_file())
            .map(|e| e.path().trim_start_matches('/').to_string())
            .collect();
        keys.sort();
        Ok(keys)
    }

    /// A status object exists (the manager has written at least one snapshot).
    pub fn has_status(&self) -> bool {
        matches!(pollster::block_on(self.op.stat("status/latest.json")), Ok(_))
    }

    /// The newest snapshot, or the last snapshot of `run_id`, and its modification time.
    pub fn read_snapshot(&self, run_id: Option<&str>) -> io::Result<(StatusDoc, f64)> {
        let key = match run_id {
            Some(r) => {
                check_name(r)?;
                format!("status/runs/{r}/snapshot.json")
            }
            None => "status/latest.json".to_string(),
        };
        let (bytes, mtime) = self.read(&key)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("{}/{key} not found", self.location),
            )
        })?;
        let doc: StatusDoc =
            serde_json::from_slice(&bytes).map_err(|e| invalid(format!("{key}: {e}")))?;
        doc.check_schema().map_err(invalid)?;
        Ok((doc, mtime))
    }

    /// A page of the event log: `status/events.jsonl`, else the chunk objects `status/events/*.jsonl` in order
    /// (the newest [`MAX_EVENT_LOG_READ`] bytes).
    pub fn read_events(&self, q: &EventQuery) -> io::Result<EventPage> {
        if let Some((b, _)) = self.read("status/events.jsonl")? {
            let truncated = b.len() as u64 > MAX_EVENT_LOG_READ;
            let start = b.len().saturating_sub(MAX_EVENT_LOG_READ as usize);
            return Ok(event_page(
                &String::from_utf8_lossy(&b[start..]),
                truncated,
                q,
            ));
        }
        let mut chunks = Vec::new();
        let mut total = 0u64;
        let mut truncated = false;
        for key in self.list("status/events/")?.into_iter().rev() {
            if total > MAX_EVENT_LOG_READ {
                truncated = true;
                break;
            }
            if let Some((b, _)) = self.read(&key)? {
                total += b.len() as u64;
                chunks.push(b);
            }
        }
        chunks.reverse();
        let text: String = chunks
            .iter()
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .collect::<Vec<_>>()
            .join("");
        Ok(event_page(&text, false, q)).map(|mut p| {
            p.truncated = truncated;
            p
        })
    }

    /// Put a decision into the inbox as `<key>.json` (If-None-Match: an existing object is never replaced).
    /// Returns the key; submitting the same decision twice is a no-op.
    pub fn submit_decision(&self, d: &Decision) -> io::Result<String> {
        let key = d.key().map_err(invalid)?;
        if self.read(&format!("decisions/ingested/{key}.json"))?.is_some() {
            return Ok(key);
        }
        let bytes = serde_json::to_vec_pretty(d).map_err(invalid)?;
        match pollster::block_on(self.op.write_options(
            &format!("decisions/inbox/{key}.json"),
            bytes,
            WriteOptions {
                if_not_exists: true,
                ..Default::default()
            },
        )) {
            Ok(_) => Ok(key),
            Err(e) if matches!(e.kind(), ErrorKind::ConditionNotMatch | ErrorKind::AlreadyExists) => {
                Ok(key)
            }
            Err(e) => Err(err(e)),
        }
    }

    /// Decisions in the inbox and the ingested prefix, newest first, `withdrawn` set for those a retract names.
    pub fn list_decisions(&self) -> io::Result<Vec<SubmittedDecision>> {
        let mut all = Vec::new();
        for (prefix, ingested) in [("decisions/ingested/", true), ("decisions/inbox/", false)] {
            for key in self.list(prefix)? {
                let name = key.rsplit('/').next().unwrap_or("");
                if name.starts_with('.') || !name.ends_with(".json") {
                    continue;
                }
                if let Some((b, _)) = self.read(&key)? {
                    all.extend(parse_decision(&b, ingested));
                }
            }
        }
        Ok(resolve_decisions(all))
    }

    /// A decision by key, in the inbox or ingested.
    pub fn find_decision(&self, key: &str) -> io::Result<Option<SubmittedDecision>> {
        check_name(key)?;
        for (prefix, ingested) in [("decisions/inbox/", false), ("decisions/ingested/", true)] {
            if let Some((b, _)) = self.read(&format!("{prefix}{key}.json"))? {
                return Ok(parse_decision(&b, ingested));
            }
        }
        Ok(self.list_decisions()?.into_iter().find(|d| d.key == key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decision::{AuthorKind, Strength};

    fn mem() -> ObjectCatalog {
        let op = Operator::new(opendal::services::Memory::default()).unwrap();
        ObjectCatalog::from_operator(op, "mem://test")
    }

    fn put(c: &ObjectCatalog, key: &str, bytes: &[u8]) {
        pollster::block_on(c.op.write(key, bytes.to_vec())).unwrap();
    }

    fn decision(subject: &str) -> Decision {
        Decision {
            subject: subject.into(),
            kind: "accept".into(),
            value: serde_json::Value::Null,
            author: "u".into(),
            author_kind: AuthorKind::User,
            time: 1.0,
            confidence: 1.0,
            strength: Strength::Hard,
            supersedes: None,
            answers: Some("Q-x".into()),
            note: String::new(),
        }
    }

    #[test]
    fn s3_locations() {
        assert_eq!(
            parse_s3("s3://b/p/q/"),
            Some(("b".to_string(), "p/q".to_string()))
        );
        assert_eq!(parse_s3("s3://b"), Some(("b".to_string(), String::new())));
        assert_eq!(parse_s3("/local/path"), None);
        // building the operator contacts nothing
        assert!(ObjectCatalog::open("s3://bucket/catalog/H2760").is_ok());
    }

    #[test]
    fn decisions_through_the_inbox() {
        let c = mem();
        let k = c.submit_decision(&decision("junction:1|2")).unwrap();
        assert_eq!(c.submit_decision(&decision("junction:1|2")).unwrap(), k, "idempotent");
        let l = c.list_decisions().unwrap();
        assert_eq!(l.len(), 1);
        assert!(!l[0].ingested);
        // the manager ingests it: copy to ingested, delete from the inbox
        let b = pollster::block_on(c.op.read(&format!("decisions/inbox/{k}.json")))
            .unwrap()
            .to_vec();
        put(&c, &format!("decisions/ingested/{k}.json"), &b);
        pollster::block_on(c.op.delete(&format!("decisions/inbox/{k}.json"))).unwrap();
        let f = c.find_decision(&k).unwrap().unwrap();
        assert!(f.ingested);
        assert_eq!(c.submit_decision(&decision("junction:1|2")).unwrap(), k);
        assert!(pollster::block_on(c.op.stat(&format!("decisions/inbox/{k}.json"))).is_err(), "not re-submitted after ingestion");
    }

    #[test]
    fn events_from_chunks() {
        let c = mem();
        let ev = |seq: u64| {
            format!(
                "{{\"seq\":{seq},\"t\":1.0,\"run_id\":\"r\",\"level\":\"info\",\"kind\":\"k\",\"message\":\"m{seq}\"}}\n"
            )
        };
        put(&c, "status/events/r-0000.jsonl", (1..=3).map(ev).collect::<String>().as_bytes());
        put(&c, "status/events/r-0001.jsonl", (4..=5).map(ev).collect::<String>().as_bytes());
        let p = c.read_events(&EventQuery::default()).unwrap();
        assert_eq!(p.events.len(), 5);
        assert_eq!(p.newest_seq, Some(5));
        assert_eq!(p.events[0].seq, 5);
    }
}
