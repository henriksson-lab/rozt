//! `dataset.build-pyramid`: append coarser intensity levels to a dataset's image group, in
//! place, with Blockflow's out-of-core builder (`blockflow::intensity_pyramid`).
//!
//! The levels are written so that this viewer can render them, which is the point of the job:
//! the renderers treat a Zarr v3 shard as one chunk and a 3D chunk must fit one GPU page
//! (`newvolim_portable::render_budget`), so new levels are **unsharded**, with level 0's inner
//! chunk when that fits a page and otherwise the render budget's suggested chunk. Compression is
//! level 0's. Levels are added until the coarsest one fits a whole-volume 3D overview.
//!
//! Safety of the in-place write, in the order it happens:
//! * existing level data and metadata are only read; new levels go to the next free numeric
//!   paths, and an unlisted directory at such a path makes the job refuse rather than replace;
//! * the job records what it is about to write in its own job directory ([`ATTEMPT_FILE`]) and
//!   takes an exclusive lock file in the image group ([`LOCK_FILE`]), so two builds never write
//!   the same group and cancellation cleanup knows exactly which directories it may remove;
//! * the group's `multiscales[0].datasets` list is extended last, by an atomic rename, so a
//!   reader sees either the old pyramid or the complete new one;
//! * on failure the runner removes the unlisted directories it created; on cancellation (the
//!   process is killed) the server does the same through [`cleanup_attempt`].

#![allow(dead_code)]

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use blockflow::intensity_pyramid::{
    build_pyramid, plan_pyramid, Downsample, PlannedLevel, PyramidOptions, PyramidPlan,
    PyramidProgress, ShardChoice,
};
use blockflow_progress::StreamWriter;
use newvolim_portable::render_budget::{
    suggested_chunk_xyz, LevelGeometry, GPU_PAGE_COUNT, GPU_PAGE_VOXELS,
};
use newvolim_protocol::{BuildPyramidJobPayload, JobManifest, PyramidDownsampleMethod};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Exclusive per-image-group lock, holding the [`PyramidAttempt`] of the job that owns it.
pub const LOCK_FILE: &str = ".rozt-pyramid.lock";
/// The attempt record in the job directory, written before the lock is taken.
pub const ATTEMPT_FILE: &str = "launch/pyramid-attempt.json";
const DEFAULT_TARGET_SIZE: usize = 256;
const MINIMUM_TARGET_SIZE: usize = 16;
pub const MINIMUM_PAYLOAD_TARGET_SIZE: u32 = 16;
pub const MAXIMUM_PAYLOAD_TARGET_SIZE: u32 = 65_536;

/// What one attempt writes: enough for cleanup to remove exactly its own directories.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PyramidAttempt {
    pub job_id: String,
    pub image_group: PathBuf,
    pub levels: Vec<String>,
}

pub struct Outcome {
    pub image_group: PathBuf,
    pub added: Vec<String>,
    pub levels: usize,
    pub layout: String,
    pub bytes: u64,
}

pub struct RunContext<'a> {
    pub job_dir: &'a Path,
    pub progress_path: &'a Path,
    pub manifest: &'a JobManifest,
    pub input_root: &'a Path,
}

pub fn validate_payload(payload: &BuildPyramidJobPayload) -> Result<(), String> {
    if payload.target_size.is_some_and(|size| {
        !(MINIMUM_PAYLOAD_TARGET_SIZE..=MAXIMUM_PAYLOAD_TARGET_SIZE).contains(&size)
    }) {
        return Err(format!(
            "pyramid target size must be between {MINIMUM_PAYLOAD_TARGET_SIZE} and {MAXIMUM_PAYLOAD_TARGET_SIZE}"
        ));
    }
    Ok(())
}

/// Positions of the X, Y and Z axes among the array's axes. Named axes win; otherwise the last
/// spatial axes are taken as X, then Y, then Z.
fn spatial_xyz(plan: &PyramidPlan) -> Result<[Option<usize>; 3], String> {
    let spatial: Vec<usize> = (0..plan.axes.len())
        .filter(|&axis| plan.axes[axis].spatial)
        .collect();
    if !(2..=3).contains(&spatial.len()) {
        return Err(format!(
            "an image pyramid needs two or three spatial axes; this image has {}",
            spatial.len()
        ));
    }
    let named = |name: &str| {
        spatial
            .iter()
            .copied()
            .find(|&axis| plan.axes[axis].name.eq_ignore_ascii_case(name))
    };
    let mut xyz = [named("x"), named("y"), named("z")];
    if xyz[0].is_none() || xyz[1].is_none() || (spatial.len() == 3 && xyz[2].is_none()) {
        let mut reversed = spatial.iter().rev().copied();
        xyz = [reversed.next(), reversed.next(), reversed.next()];
    }
    Ok(xyz)
}

fn pick_xyz(values: &[usize], xyz: [Option<usize>; 3]) -> [u64; 3] {
    xyz.map(|axis| axis.map_or(1, |axis| values[axis] as u64))
}

/// A level as the renderers see it: the shard (when sharded) is the chunk.
fn render_geometry(level: &PlannedLevel, xyz: [Option<usize>; 3]) -> LevelGeometry {
    LevelGeometry {
        shape_xyz: pick_xyz(&level.shape, xyz),
        chunk_xyz: pick_xyz(level.layout.write_unit(), xyz),
    }
}

/// Number of independently stored channels that the renderer may need at once. Time points are
/// selected one at a time, so only the C axis multiplies the page budget.
fn channel_count(plan: &PyramidPlan) -> u32 {
    plan.axes
        .iter()
        .position(|axis| axis.name.eq_ignore_ascii_case("c"))
        .and_then(|axis| plan.existing.first()?.shape.get(axis).copied())
        .unwrap_or(1)
        .max(1) as u32
}

/// The chunk for new levels, spatial axes in array order: level 0's inner chunk when it fits a
/// GPU page, else the render budget's suggested page-sized chunk derived from it.
fn renderable_chunk(plan: &PyramidPlan, xyz: [Option<usize>; 3]) -> Vec<usize> {
    let level0 = &plan.existing[0];
    let inner = LevelGeometry {
        shape_xyz: pick_xyz(&level0.shape, xyz),
        chunk_xyz: pick_xyz(&level0.layout.chunk, xyz),
    };
    let chunk_xyz = if inner.chunk_voxels() <= GPU_PAGE_VOXELS {
        inner.chunk_xyz
    } else {
        suggested_chunk_xyz(inner)
    };
    (0..plan.axes.len())
        .filter(|&axis| plan.axes[axis].spatial)
        .map(|axis| {
            let index = xyz.iter().position(|&candidate| candidate == Some(axis));
            index.map_or(1, |index| chunk_xyz[index].max(1) as usize)
        })
        .collect()
}

/// Plan the levels to add, with this viewer's layout and target size.
pub fn plan(
    image: &Path,
    payload: &BuildPyramidJobPayload,
    workers: usize,
    memory_budget: u64,
) -> Result<(PyramidPlan, PyramidOptions), String> {
    let mut options = PyramidOptions {
        method: match payload.method {
            PyramidDownsampleMethod::Mean => Downsample::Mean,
            PyramidDownsampleMethod::Max => Downsample::Max,
        },
        workers,
        memory_budget,
        ..PyramidOptions::default()
    };
    let probe = plan_pyramid(image, &options).map_err(|error| error.to_string())?;
    let xyz = spatial_xyz(&probe)?;
    let channels = channel_count(&probe);
    options.chunk = Some(renderable_chunk(&probe, xyz));
    options.shard = Some(ShardChoice::None);
    options.compression = None;
    let mut target = payload
        .target_size
        .map_or(DEFAULT_TARGET_SIZE, |size| size as usize);
    loop {
        options.target_size = target;
        let plan = plan_pyramid(image, &options).map_err(|error| error.to_string())?;
        let coarsest = plan
            .new_levels
            .last()
            .or(plan.existing.last())
            .expect("a plan has level 0");
        let overview = render_geometry(coarsest, xyz)
            .whole_level_pages_for_channels(channels)
            .is_some_and(|pages| pages <= GPU_PAGE_COUNT);
        // An explicit target is the caller's choice; otherwise keep halving it until the
        // coarsest level renders as a whole-volume 3D overview.
        if overview || payload.target_size.is_some() || target <= MINIMUM_TARGET_SIZE {
            return Ok((plan, options));
        }
        target /= 2;
    }
}

/// Paths listed in the image group's `multiscales[0].datasets`, read fresh from disk.
pub fn listed_levels(image_group: &Path) -> Result<Vec<String>, String> {
    let path = image_group.join("zarr.json");
    let metadata: Value = serde_json::from_slice(
        &fs::read(&path).map_err(|error| format!("read {}: {error}", path.display()))?,
    )
    .map_err(|error| format!("parse {}: {error}", path.display()))?;
    let datasets = metadata
        .pointer("/attributes/ome/multiscales/0/datasets")
        .or_else(|| metadata.pointer("/attributes/multiscales/0/datasets"))
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{} has no multiscales datasets", path.display()))?;
    Ok(datasets
        .iter()
        .filter_map(|dataset| dataset.get("path").and_then(Value::as_str))
        .map(str::to_owned)
        .collect())
}

/// Remove the attempt's level directories that the group metadata does not list. Listed
/// levels are published data and are never removed.
pub fn remove_unlisted_levels(image_group: &Path, levels: &[String]) -> Result<(), String> {
    let listed = listed_levels(image_group)?;
    for level in levels {
        if level.is_empty() || !level.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(format!(
                "pyramid attempt names an invalid level path {level:?}"
            ));
        }
        if listed.contains(level) {
            continue;
        }
        let directory = image_group.join(level);
        if directory.is_dir() {
            fs::remove_dir_all(&directory).map_err(|error| {
                format!(
                    "remove unfinished pyramid level {}: {error}",
                    directory.display()
                )
            })?;
        }
    }
    Ok(())
}

fn lock_owner(lock: &Path) -> Result<Option<PyramidAttempt>, String> {
    match fs::read(lock) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| format!("parse pyramid lock {}: {error}", lock.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("read pyramid lock {}: {error}", lock.display())),
    }
}

/// Cancellation cleanup: remove the unlisted level directories of this job's attempt and its
/// lock. Nothing is done unless the image group's lock names this job, so a finished build, a
/// build that never started, or another job's build is left alone.
pub fn cleanup_attempt(job_dir: &Path, dataset_root: &Path, job_id: &str) -> Result<(), String> {
    let path = job_dir.join(ATTEMPT_FILE);
    let attempt: PyramidAttempt = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| format!("parse {}: {error}", path.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("read {}: {error}", path.display())),
    };
    if attempt.job_id != job_id {
        return Err("pyramid attempt record belongs to another job".into());
    }
    if !attempt.image_group.starts_with(dataset_root) {
        return Err("pyramid attempt names an image group outside its dataset".into());
    }
    let lock = attempt.image_group.join(LOCK_FILE);
    if lock_owner(&lock)?.is_none_or(|owner| owner.job_id != job_id) {
        return Ok(());
    }
    remove_unlisted_levels(&attempt.image_group, &attempt.levels)?;
    fs::remove_file(&lock)
        .map_err(|error| format!("remove pyramid lock {}: {error}", lock.display()))
}

struct LockGuard(PathBuf);

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Build the planned levels. The caller writes `result.json`.
pub fn run(context: RunContext<'_>, payload: &BuildPyramidJobPayload) -> Result<Outcome, String> {
    validate_payload(payload)?;
    let resources = &context.manifest.resources;
    let workers = resources.cpus_per_node.max(1) as usize;
    // Blockflow's estimate covers the buffers it holds; leave the rest of the admitted memory
    // for decoding and the allocator.
    let memory_budget = (resources.maximum_memory_per_node / 2).max(256 * 1024 * 1024);
    let (plan, options) = plan(context.input_root, payload, workers, memory_budget)?;
    if !plan.source.starts_with(context.input_root) {
        return Err(format!(
            "image group {} is outside the input dataset",
            plan.source.display()
        ));
    }
    eprint!("{}", plan.describe());
    let started_ms = now_ms();
    let started = Instant::now();
    let unit_counts: Vec<u64> = plan
        .new_levels
        .iter()
        .map(|level| {
            level
                .shape
                .iter()
                .zip(level.layout.write_unit())
                .map(|(&extent, &unit)| extent.div_ceil(unit.max(1)) as u64)
                .product()
        })
        .collect();
    let phases: Vec<Value> = plan
        .new_levels
        .iter()
        .zip(&unit_counts)
        .enumerate()
        .map(|(index, (level, &units))| {
            json!({"phase":index,"grid":[units,1,1],"blocks":units,"ops":[{"slot":0,
                "name":format!("level {} {:?}", level.path, level.shape)}]})
        })
        .collect();
    let progress = StreamWriter::create(
        context.progress_path,
        json!({
            "type":"run_started","schema":blockflow_progress::SCHEMA,
            "version":blockflow_progress::VERSION,"level":"blocks","run":context.manifest.id,
            "t_unix_ms":started_ms,"strategy":"intensity-pyramid-local-process",
            "resources":context.manifest.resources,"volume":[1,1,1],
            "tasks":unit_counts.iter().sum::<u64>(),"phases":phases
        }),
    )
    .map_err(|error| format!("create Blockflow progress stream: {error}"))?;
    let finish = |progress: &mut StreamWriter, outcome: &str, done: &[u64]| {
        progress.write(
            &json!({"type":"run_finished","t_unix_ms":now_ms(),
                "elapsed_ms":started.elapsed().as_millis() as u64,"outcome":outcome,
                "tasks":unit_counts.iter().sum::<u64>(),"done":done,"events":0,
                "listener_faults":0}),
            true,
        )
    };
    let added: Vec<String> = plan
        .new_levels
        .iter()
        .map(|level| level.path.clone())
        .collect();
    let layout = plan
        .new_levels
        .first()
        .map(|level| level.layout.describe())
        .unwrap_or_default();
    let outcome = |added: Vec<String>| Outcome {
        image_group: plan.source.clone(),
        levels: plan.existing.len() + added.len(),
        added,
        layout: layout.clone(),
        bytes: plan
            .new_levels
            .iter()
            .map(|level| plan.level_bytes(level))
            .sum(),
    };
    if plan.new_levels.is_empty() {
        let mut progress = progress;
        finish(&mut progress, "ok", &[]).map_err(|error| error.to_string())?;
        return Ok(outcome(Vec::new()));
    }
    if !plan.conflicts.is_empty() {
        let mut progress = progress;
        let _ = finish(&mut progress, "failed", &vec![0; unit_counts.len()]);
        return Err(format!(
            "level directories {:?} already exist in {} but its multiscales metadata does not list them \
             (an interrupted build?); remove them, then run the job again",
            plan.conflicts,
            plan.source.display()
        ));
    }

    let attempt = PyramidAttempt {
        job_id: context.manifest.id.clone(),
        image_group: plan.source.clone(),
        levels: added.clone(),
    };
    let attempt_bytes = serde_json::to_vec_pretty(&attempt).map_err(|error| error.to_string())?;
    let attempt_path = context.job_dir.join(ATTEMPT_FILE);
    if let Some(parent) = attempt_path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    fs::write(&attempt_path, &attempt_bytes)
        .map_err(|error| format!("write {}: {error}", attempt_path.display()))?;
    let lock = plan.source.join(LOCK_FILE);
    let mut lock_file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let owner = lock_owner(&lock)
                .ok()
                .flatten()
                .map(|owner| format!(" (job {})", owner.job_id))
                .unwrap_or_default();
            return Err(format!(
                "another pyramid build holds {}{owner}; if no such job is running, remove the lock file",
                lock.display()
            ));
        }
        Err(error) => {
            return Err(format!(
                "cannot write into the dataset's image group {}: {error}",
                plan.source.display()
            ));
        }
    };
    let guard = LockGuard(lock.clone());
    lock_file
        .write_all(&attempt_bytes)
        .and_then(|()| lock_file.sync_all())
        .map_err(|error| format!("write pyramid lock {}: {error}", lock.display()))?;
    drop(lock_file);

    let state = Mutex::new((progress, vec![0_u64; unit_counts.len()], 0_u64));
    let report = |update: &PyramidProgress| {
        let Ok(mut state) = state.lock() else {
            return;
        };
        let (progress, done, sequence) = &mut *state;
        for (index, value) in done.iter_mut().enumerate() {
            let blocks = unit_counts[index];
            *value = if index < update.level {
                blocks
            } else if index == update.level {
                if update.units_total as u64 == blocks {
                    update.units_done as u64
                } else {
                    blocks * update.units_done as u64 / (update.units_total as u64).max(1)
                }
            } else {
                0
            };
        }
        *sequence += 1;
        let _ = progress.write(
            &json!({"type":"heartbeat","t_unix_ms":now_ms(),
                "elapsed_ms":started.elapsed().as_millis() as u64,"seq":*sequence,
                "phase":update.level,"admitted":done.clone(),"done":done.clone()}),
            false,
        );
        eprintln!(
            "level {}/{} (path {}): {}/{} units, {:.1} s",
            update.level + 1,
            update.levels,
            update.path,
            update.units_done,
            update.units_total,
            started.elapsed().as_secs_f64()
        );
    };
    let built = build_pyramid(&plan, &options, &report);
    let (mut progress, _, _) = state
        .into_inner()
        .map_err(|_| "pyramid progress lock was poisoned".to_owned())?;
    match built {
        Ok(written) => {
            drop(guard);
            finish(&mut progress, "ok", &unit_counts).map_err(|error| error.to_string())?;
            Ok(outcome(written))
        }
        Err(error) => {
            let cleanup = remove_unlisted_levels(&plan.source, &added);
            drop(guard);
            let _ = finish(&mut progress, "failed", &vec![0; unit_counts.len()]);
            Err(match cleanup {
                Ok(()) => format!("build pyramid: {error}"),
                Err(cleanup) => format!("build pyramid: {error}; cleanup also failed: {cleanup}"),
            })
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_level0(root: &Path, shape: [usize; 3], shard: [usize; 3], inner: [usize; 3]) {
        let level = root.join("0");
        fs::create_dir_all(&level).unwrap();
        fs::write(
            root.join("zarr.json"),
            serde_json::to_vec(&json!({
                "zarr_format":3,"node_type":"group","attributes":{"ome":{"version":"0.5",
                "multiscales":[{"axes":[
                    {"name":"z","type":"space","unit":"micrometer"},
                    {"name":"y","type":"space","unit":"micrometer"},
                    {"name":"x","type":"space","unit":"micrometer"}],
                "datasets":[{"path":"0","coordinateTransformations":[
                    {"type":"scale","scale":[6.0,5.0,5.0]}]}]}]}}
            }))
            .unwrap(),
        )
        .unwrap();
        let store = std::sync::Arc::new(zarrs::filesystem::FilesystemStore::new(root).unwrap());
        zarrs::array::ArrayBuilder::new(
            shape.map(|value| value as u64).to_vec(),
            zarrs::array::DataType::UInt16,
            shard.map(|value| value as u64).to_vec().try_into().unwrap(),
            zarrs::array::FillValue::from(0_u16),
        )
        .array_to_bytes_codec(std::sync::Arc::new(
            zarrs::array::codec::array_to_bytes::sharding::ShardingCodecBuilder::new(
                inner.map(|value| value as u64).to_vec().try_into().unwrap(),
            )
            .build(),
        ))
        .build(store, "/0")
        .unwrap()
        .store_metadata()
        .unwrap();
    }

    #[test]
    fn huge_shards_get_unsharded_page_sized_levels_down_to_an_overview() {
        let dir = tempfile::tempdir().unwrap();
        // Level 0: 160×640×640 shards (too large for a page) of 32×128×128 inner chunks.
        write_level0(dir.path(), [200, 900, 700], [160, 640, 640], [32, 128, 128]);
        let (plan, options) =
            plan(dir.path(), &BuildPyramidJobPayload::default(), 2, 1 << 30).unwrap();
        assert_eq!(options.chunk, Some(vec![32, 128, 128]));
        assert_eq!(options.shard, Some(ShardChoice::None));
        assert!(!plan.new_levels.is_empty());
        let xyz = spatial_xyz(&plan).unwrap();
        for level in &plan.new_levels {
            assert!(level.layout.shard.is_none(), "{level:?}");
            assert!(render_geometry(level, xyz).chunk_voxels() <= GPU_PAGE_VOXELS);
        }
        let coarsest = render_geometry(plan.new_levels.last().unwrap(), xyz);
        assert!(coarsest.whole_level_pages().unwrap() <= GPU_PAGE_COUNT);
        // The default half-voxel translation is kept.
        assert!(plan.new_levels[0].translation.is_some());
    }

    #[test]
    fn inner_chunks_larger_than_a_page_use_the_suggested_chunk() {
        let dir = tempfile::tempdir().unwrap();
        write_level0(
            dir.path(),
            [300, 2048, 2048],
            [256, 1024, 1024],
            [256, 512, 512],
        );
        let (_, options) =
            plan(dir.path(), &BuildPyramidJobPayload::default(), 1, 1 << 30).unwrap();
        let chunk = options.chunk.unwrap();
        assert!(
            chunk.iter().product::<usize>() as u64 <= GPU_PAGE_VOXELS,
            "{chunk:?}"
        );
        let expected = suggested_chunk_xyz(LevelGeometry {
            shape_xyz: [2048, 2048, 300],
            chunk_xyz: [512, 512, 256],
        });
        assert_eq!(
            chunk,
            vec![
                expected[2] as usize,
                expected[1] as usize,
                expected[0] as usize
            ]
        );
    }

    #[test]
    fn small_unrenderable_image_still_gets_a_level() {
        // Largest extent is under the default target, but the one shard holds the whole
        // 64×256×256 image (4 Mi voxels): more than a page, so a level must be added.
        let dir = tempfile::tempdir().unwrap();
        write_level0(dir.path(), [64, 256, 256], [64, 256, 256], [64, 256, 256]);
        let (plan, _) = plan(dir.path(), &BuildPyramidJobPayload::default(), 1, 1 << 30).unwrap();
        assert!(!plan.new_levels.is_empty());
    }

    #[test]
    fn cleanup_removes_only_this_jobs_unlisted_levels() {
        let dir = tempfile::tempdir().unwrap();
        let dataset = dir.path().join("image.zarr");
        fs::create_dir_all(&dataset).unwrap();
        write_level0(&dataset, [8, 32, 32], [8, 32, 32], [8, 32, 32]);
        fs::create_dir_all(dataset.join("1")).unwrap();
        let job_dir = dir.path().join("job");
        fs::create_dir_all(job_dir.join("launch")).unwrap();
        let attempt = PyramidAttempt {
            job_id: "job-1".into(),
            image_group: dataset.clone(),
            levels: vec!["0".into(), "1".into()],
        };
        fs::write(
            job_dir.join(ATTEMPT_FILE),
            serde_json::to_vec(&attempt).unwrap(),
        )
        .unwrap();
        // Another job's lock: nothing is touched.
        let other = PyramidAttempt {
            job_id: "job-2".into(),
            ..attempt.clone()
        };
        fs::write(dataset.join(LOCK_FILE), serde_json::to_vec(&other).unwrap()).unwrap();
        cleanup_attempt(&job_dir, &dataset, "job-1").unwrap();
        assert!(dataset.join("1").is_dir());
        // Our lock: the unlisted level goes, the listed level 0 stays.
        fs::write(
            dataset.join(LOCK_FILE),
            serde_json::to_vec(&attempt).unwrap(),
        )
        .unwrap();
        cleanup_attempt(&job_dir, &dataset, "job-1").unwrap();
        assert!(!dataset.join("1").exists());
        assert!(dataset.join("0/zarr.json").is_file());
        assert!(!dataset.join(LOCK_FILE).exists());
    }
}
