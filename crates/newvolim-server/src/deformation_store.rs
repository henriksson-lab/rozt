//! Durable, view-scope-independent record of committed B-spline layer edits.
//!
//! Live layer state belongs to one browser view scope. A pipeline reading the user's edits must
//! not depend on that scope, so every accepted edit is also written to
//! `<state>/layer-deformations/<primary dataset>/<instance>.json` (atomic replace) and appended
//! to `history.jsonl` beside it.

use newvolim_protocol::{LayerDeformationExport, SavedLayerDeformation};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();

pub(crate) fn configure(state_root: Option<&Path>) {
    let _ = ROOT.set(state_root.map(|root| root.join("layer-deformations")));
}

fn root() -> Option<&'static PathBuf> {
    ROOT.get().and_then(Option::as_ref)
}

fn component(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_start_matches('.')
        .chars()
        .take(160)
        .collect()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn save(
    primary_dataset_id: &str,
    layer: LayerDeformationExport,
    reason: Option<String>,
) -> Result<(), String> {
    let Some(root) = root() else {
        return Ok(());
    };
    let folder = root.join(component(primary_dataset_id));
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    let record = SavedLayerDeformation {
        primary_dataset_id: primary_dataset_id.to_owned(),
        layer,
        saved_at_ms: now_ms(),
        reason,
    };
    let bytes = serde_json::to_vec_pretty(&record).map_err(|error| error.to_string())?;
    let target = folder.join(format!("{}.json", component(&record.layer.instance_id)));
    let temporary = target.with_extension("json.tmp");
    {
        let mut file = std::fs::File::create(&temporary).map_err(|error| error.to_string())?;
        file.write_all(&bytes).map_err(|error| error.to_string())?;
        file.sync_all().map_err(|error| error.to_string())?;
    }
    std::fs::rename(&temporary, &target).map_err(|error| error.to_string())?;
    let mut history = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(folder.join("history.jsonl"))
        .map_err(|error| error.to_string())?;
    let line = serde_json::to_string(&record).map_err(|error| error.to_string())?;
    writeln!(history, "{line}").map_err(|error| error.to_string())?;
    Ok(())
}

pub(crate) fn list(primary_dataset_id: &str) -> Vec<SavedLayerDeformation> {
    let Some(root) = root() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(root.join(component(primary_dataset_id))) else {
        return Vec::new();
    };
    let mut out = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .filter_map(|path| std::fs::read(path).ok())
        .filter_map(|bytes| serde_json::from_slice::<SavedLayerDeformation>(&bytes).ok())
        .collect::<Vec<_>>();
    out.sort_by(|left, right| left.layer.instance_id.cmp(&right.layer.instance_id));
    out
}
