//! Durable, identity-scoped movie projects with optimistic revision checks.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use newvolim_protocol::{
    MovieProject, MovieProjectCreate, MovieProjectSummary, MovieProjectUpdate, MovieSceneKeyframe,
    MOVIE_SCHEMA_VERSION,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::versioned_document::next_durable_revision;

#[derive(Clone, Default)]
pub struct MovieStore {
    root: Option<Arc<PathBuf>>,
    projects: Arc<Mutex<HashMap<String, StoredMovie>>>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredMovie {
    project: MovieProject,
}

#[derive(Debug)]
pub(crate) enum MovieUpdateError {
    Conflict(String),
    NotFound(String),
    Invalid(String),
}

impl MovieUpdateError {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::Conflict(message) | Self::NotFound(message) | Self::Invalid(message) => message,
        }
    }
}

impl MovieStore {
    pub fn open(root: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&root).map_err(|error| format!("create movie directory: {error}"))?;
        let mut projects = HashMap::new();
        for entry in fs::read_dir(&root).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            if !entry
                .file_type()
                .map_err(|error| error.to_string())?
                .is_file()
                || entry.path().extension().and_then(|value| value.to_str()) != Some("json")
            {
                continue;
            }
            let stored: StoredMovie =
                serde_json::from_slice(&fs::read(entry.path()).map_err(|error| error.to_string())?)
                    .map_err(|error| format!("read movie {}: {error}", entry.path().display()))?;
            stored
                .project
                .validate()
                .map_err(|error| format!("invalid movie {}: {error}", entry.path().display()))?;
            if entry.path().file_stem().and_then(|value| value.to_str())
                != Some(stored.project.id.as_str())
            {
                return Err(format!(
                    "movie filename disagrees with its ID: {}",
                    entry.path().display()
                ));
            }
            projects.insert(stored.project.id.clone(), stored);
        }
        Ok(Self {
            root: Some(Arc::new(root)),
            projects: Arc::new(Mutex::new(projects)),
        })
    }

    pub fn create(
        &self,
        owner: &str,
        dataset: &str,
        dataset_revision: String,
        request: MovieProjectCreate,
    ) -> Result<MovieProject, String> {
        if request.name.trim().is_empty() {
            return Err("movie name cannot be empty".into());
        }
        let now = now_ms()?;
        let id = Uuid::new_v4().to_string();
        let project = MovieProject {
            id: id.clone(),
            name: request.name.trim().to_owned(),
            owner: owner.to_owned(),
            schema_version: MOVIE_SCHEMA_VERSION,
            revision: 1,
            dataset_id: dataset.to_owned(),
            dataset_revision,
            duration_seconds: request.duration_seconds,
            scene_keyframes: vec![MovieSceneKeyframe {
                id: Uuid::new_v4().to_string(),
                at_seconds: 0.0,
                easing_to_next: Default::default(),
                scene: request.initial_scene,
            }],
            tracks: Vec::new(),
            default_render: request.default_render,
            created_at_ms: now,
            updated_at_ms: now,
        };
        project.validate().map_err(|error| error.to_string())?;
        let stored = StoredMovie {
            project: project.clone(),
        };
        self.persist(&stored)?;
        self.projects
            .lock()
            .map_err(|_| "movie store is unavailable".to_owned())?
            .insert(id, stored);
        Ok(project)
    }

    pub fn list(&self, owner: &str, dataset: &str) -> Result<Vec<MovieProjectSummary>, String> {
        let mut values = self
            .projects
            .lock()
            .map_err(|_| "movie store is unavailable".to_owned())?
            .values()
            .filter(|stored| stored.project.owner == owner && stored.project.dataset_id == dataset)
            .map(|stored| MovieProjectSummary::from(&stored.project))
            .collect::<Vec<_>>();
        values.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
        Ok(values)
    }

    pub fn get(&self, owner: &str, dataset: &str, id: &str) -> Result<MovieProject, String> {
        let projects = self
            .projects
            .lock()
            .map_err(|_| "movie store is unavailable".to_owned())?;
        let project = &projects
            .get(id)
            .ok_or_else(|| "movie does not exist".to_owned())?
            .project;
        authorize(project, owner, dataset)?;
        Ok(project.clone())
    }

    pub fn update(
        &self,
        owner: &str,
        dataset: &str,
        id: &str,
        request: MovieProjectUpdate,
    ) -> Result<MovieProject, MovieUpdateError> {
        let mut projects = self
            .projects
            .lock()
            .map_err(|_| MovieUpdateError::Invalid("movie store is unavailable".to_owned()))?;
        let old = &projects
            .get(id)
            .ok_or_else(|| MovieUpdateError::NotFound("movie does not exist".to_owned()))?
            .project;
        authorize(old, owner, dataset).map_err(MovieUpdateError::Invalid)?;
        if old.revision != request.expected_revision {
            return Err(MovieUpdateError::Conflict(format!(
                "movie revision changed: expected {}, current {}",
                request.expected_revision, old.revision
            )));
        }
        if request.name.trim().is_empty() {
            return Err(MovieUpdateError::Invalid(
                "movie name cannot be empty".into(),
            ));
        }
        let mut project = old.clone();
        project.name = request.name.trim().to_owned();
        project.duration_seconds = request.duration_seconds;
        project.scene_keyframes = request.scene_keyframes;
        project.tracks = request.tracks;
        project.default_render = request.default_render;
        project.revision = next_durable_revision(project.revision)
            .map_err(|error| MovieUpdateError::Invalid(error.to_string()))?;
        project.updated_at_ms = now_ms().map_err(MovieUpdateError::Invalid)?;
        project
            .validate()
            .map_err(|error| MovieUpdateError::Invalid(error.to_string()))?;
        let stored = StoredMovie {
            project: project.clone(),
        };
        self.persist(&stored).map_err(MovieUpdateError::Invalid)?;
        projects.insert(id.to_owned(), stored);
        Ok(project)
    }

    pub fn delete(&self, owner: &str, dataset: &str, id: &str) -> Result<(), String> {
        let mut projects = self
            .projects
            .lock()
            .map_err(|_| "movie store is unavailable".to_owned())?;
        let stored = projects
            .get(id)
            .ok_or_else(|| "movie does not exist".to_owned())?;
        authorize(&stored.project, owner, dataset)?;
        if let Some(root) = &self.root {
            let path = root.join(format!("{id}.json"));
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.to_string()),
            }
            let thumbnails = root.join("thumbnails").join(id);
            if thumbnails.exists() {
                fs::remove_dir_all(thumbnails).map_err(|error| error.to_string())?;
            }
        }
        projects.remove(id);
        Ok(())
    }

    pub fn thumbnail(
        &self,
        id: &str,
        keyframe: &str,
        revision: u64,
    ) -> Result<Option<Vec<u8>>, String> {
        let Some(root) = &self.root else {
            return Ok(None);
        };
        let path = root
            .join("thumbnails")
            .join(id)
            .join(format!("{revision}-{keyframe}.png"));
        match fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    pub fn store_thumbnail(
        &self,
        id: &str,
        keyframe: &str,
        revision: u64,
        png: &[u8],
    ) -> Result<(), String> {
        let Some(root) = &self.root else {
            return Ok(());
        };
        let directory = root.join("thumbnails").join(id);
        fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        atomic_write(&directory.join(format!("{revision}-{keyframe}.png")), png)
    }

    fn persist(&self, stored: &StoredMovie) -> Result<(), String> {
        let Some(root) = &self.root else {
            return Ok(());
        };
        let path = root.join(format!("{}.json", stored.project.id));
        atomic_write(
            &path,
            &serde_json::to_vec_pretty(stored).map_err(|error| error.to_string())?,
        )
    }
}

fn authorize(project: &MovieProject, owner: &str, dataset: &str) -> Result<(), String> {
    if project.owner != owner || project.dataset_id != dataset {
        Err("movie does not exist".into())
    } else {
        Ok(())
    }
}

fn now_ms() -> Result<u64, String> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_millis() as u64)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temporary = path.with_extension(format!("tmp-{}", Uuid::new_v4()));
    fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(error.to_string());
    }
    Ok(())
}
