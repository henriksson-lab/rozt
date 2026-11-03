//! GUI-independent retained plane-renderer state and bounded upload admission.
//!
//! Browser bindings consume this reducer; network completion order and reactive component order
//! are deliberately absent from its authority model.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PlaneSurfaceId(pub u64);

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TileResourceId(pub u64);

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SceneRevision(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Camera2d {
    pub frame: [u64; 6],
    pub backing_size: [u32; 2],
}

impl Camera2d {
    pub fn new(frame: [f64; 6], backing_size: [u32; 2]) -> Self {
        Self {
            frame: frame.map(f64::to_bits),
            backing_size,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetainedScene<S> {
    pub semantic: S,
    pub revision: SceneRevision,
    pub required: BTreeSet<TileResourceId>,
    pub available: BTreeSet<TileResourceId>,
}

impl<S> RetainedScene<S> {
    pub fn complete(&self) -> bool {
        self.required.is_subset(&self.available)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetainedSurface<S> {
    pub camera: Option<Camera2d>,
    pub front: Option<RetainedScene<S>>,
    pub building: Option<RetainedScene<S>>,
    pub camera_dirty: bool,
    pub scene_dirty: bool,
}

impl<S> Default for RetainedSurface<S> {
    fn default() -> Self {
        Self {
            camera: None,
            front: None,
            building: None,
            camera_dirty: false,
            scene_dirty: false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlaneRendererCommand<S> {
    CameraChanged {
        surface: PlaneSurfaceId,
        camera: Camera2d,
    },
    SceneDesired {
        surface: PlaneSurfaceId,
        semantic: S,
        revision: SceneRevision,
        required: BTreeSet<TileResourceId>,
        already_available: BTreeSet<TileResourceId>,
    },
    ResourceAvailable {
        resource: TileResourceId,
    },
    SurfaceRetired {
        surface: PlaneSurfaceId,
    },
}

/// One authority owns camera dirtiness and semantic front/building swaps for every pane. A newer
/// scene revision replaces older building work; immutable resource completion may still warm all
/// compatible current scenes.
pub struct PlaneRendererModel<S> {
    surfaces: BTreeMap<PlaneSurfaceId, RetainedSurface<S>>,
    frame_pending: bool,
}

impl<S: Clone + Eq> Default for PlaneRendererModel<S> {
    fn default() -> Self {
        Self {
            surfaces: BTreeMap::new(),
            frame_pending: false,
        }
    }
}

impl<S: Clone + Eq> PlaneRendererModel<S> {
    pub fn dispatch(&mut self, command: PlaneRendererCommand<S>) {
        match command {
            PlaneRendererCommand::CameraChanged { surface, camera } => {
                let state = self.surfaces.entry(surface).or_default();
                if state.camera != Some(camera) {
                    state.camera = Some(camera);
                    state.camera_dirty = true;
                    self.frame_pending = true;
                }
            }
            PlaneRendererCommand::SceneDesired {
                surface,
                semantic,
                revision,
                required,
                already_available,
            } => {
                let state = self.surfaces.entry(surface).or_default();
                if state
                    .building
                    .as_ref()
                    .is_some_and(|building| building.revision > revision)
                    || state
                        .front
                        .as_ref()
                        .is_some_and(|front| front.revision > revision)
                {
                    return;
                }
                let available = required
                    .intersection(&already_available)
                    .copied()
                    .collect();
                let candidate = RetainedScene {
                    semantic,
                    revision,
                    required,
                    available,
                };
                if candidate.complete() {
                    state.front = Some(candidate);
                    state.building = None;
                } else {
                    state.building = Some(candidate);
                }
                state.scene_dirty = true;
                self.frame_pending = true;
            }
            PlaneRendererCommand::ResourceAvailable { resource } => {
                for state in self.surfaces.values_mut() {
                    let Some(building) = state.building.as_mut() else {
                        continue;
                    };
                    if building.required.contains(&resource) {
                        building.available.insert(resource);
                        if building.complete() {
                            state.front = state.building.take();
                        }
                        state.scene_dirty = true;
                        self.frame_pending = true;
                    }
                }
            }
            PlaneRendererCommand::SurfaceRetired { surface } => {
                self.surfaces.remove(&surface);
            }
        }
    }

    pub fn surface(&self, surface: PlaneSurfaceId) -> Option<&RetainedSurface<S>> {
        self.surfaces.get(&surface)
    }

    /// Coalesces every command since the previous display frame into one ordered dirty-surface
    /// list. Calling it twice without new work returns an empty list.
    pub fn take_frame(&mut self) -> Vec<PlaneSurfaceId> {
        if !self.frame_pending {
            return Vec::new();
        }
        self.frame_pending = false;
        let mut dirty = Vec::new();
        for (id, state) in &mut self.surfaces {
            if state.camera_dirty || state.scene_dirty {
                dirty.push(*id);
                state.camera_dirty = false;
                state.scene_dirty = false;
            }
        }
        dirty
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UploadBudget {
    pub bytes: usize,
    pub items: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UploadJob {
    pub resource: TileResourceId,
    pub bytes: usize,
}

/// FIFO upload admission with exact identity deduplication. One oversized first item is admitted
/// alone so a legal texture cannot remain permanently queued behind a smaller per-frame budget.
#[derive(Default)]
pub struct UploadQueue {
    queued: BTreeSet<TileResourceId>,
    jobs: VecDeque<UploadJob>,
}

impl UploadQueue {
    pub fn push(&mut self, job: UploadJob) -> bool {
        if !self.queued.insert(job.resource) {
            return false;
        }
        self.jobs.push_back(job);
        true
    }

    pub fn admit(&mut self, budget: UploadBudget) -> Vec<UploadJob> {
        let mut admitted = Vec::new();
        let mut bytes = 0usize;
        while let Some(job) = self.jobs.front().copied() {
            let exceeds_items = admitted.len() >= budget.items;
            let exceeds_bytes = bytes.saturating_add(job.bytes) > budget.bytes;
            if !admitted.is_empty() && (exceeds_items || exceeds_bytes) {
                break;
            }
            if admitted.is_empty() && budget.items == 0 {
                break;
            }
            self.jobs.pop_front();
            self.queued.remove(&job.resource);
            bytes = bytes.saturating_add(job.bytes);
            admitted.push(job);
        }
        admitted
    }

    pub fn len(&self) -> usize {
        self.jobs.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resources(values: &[u64]) -> BTreeSet<TileResourceId> {
        values.iter().copied().map(TileResourceId).collect()
    }

    #[test]
    fn camera_updates_coalesce_without_touching_semantic_scenes() {
        let mut model = PlaneRendererModel::<&'static str>::default();
        let surface = PlaneSurfaceId(2);
        model.dispatch(PlaneRendererCommand::CameraChanged {
            surface,
            camera: Camera2d::new([0.0, 0.0, 1.0, 0.0, 0.0, 1.0], [800, 600]),
        });
        model.dispatch(PlaneRendererCommand::CameraChanged {
            surface,
            camera: Camera2d::new([2.0, 3.0, 1.0, 0.0, 0.0, 1.0], [800, 600]),
        });
        assert_eq!(model.take_frame(), vec![surface]);
        assert!(model.take_frame().is_empty());
        assert!(model.surface(surface).unwrap().front.is_none());
    }

    #[test]
    fn incomplete_replacement_keeps_front_until_every_required_resource_is_ready() {
        let mut model = PlaneRendererModel::default();
        let surface = PlaneSurfaceId(1);
        model.dispatch(PlaneRendererCommand::SceneDesired {
            surface,
            semantic: "cut-1",
            revision: SceneRevision(1),
            required: resources(&[1]),
            already_available: resources(&[1]),
        });
        model.dispatch(PlaneRendererCommand::SceneDesired {
            surface,
            semantic: "cut-2",
            revision: SceneRevision(2),
            required: resources(&[2, 3]),
            already_available: resources(&[2]),
        });
        let state = model.surface(surface).unwrap();
        assert_eq!(state.front.as_ref().unwrap().semantic, "cut-1");
        assert_eq!(state.building.as_ref().unwrap().semantic, "cut-2");
        model.dispatch(PlaneRendererCommand::ResourceAvailable {
            resource: TileResourceId(3),
        });
        let state = model.surface(surface).unwrap();
        assert_eq!(state.front.as_ref().unwrap().semantic, "cut-2");
        assert!(state.building.is_none());
    }

    #[test]
    fn stale_scene_revision_cannot_replace_newer_front() {
        let mut model = PlaneRendererModel::default();
        let surface = PlaneSurfaceId(1);
        for (semantic, revision) in [("new", 4), ("stale", 3)] {
            model.dispatch(PlaneRendererCommand::SceneDesired {
                surface,
                semantic,
                revision: SceneRevision(revision),
                required: resources(&[]),
                already_available: resources(&[]),
            });
        }
        assert_eq!(model.surface(surface).unwrap().front.as_ref().unwrap().semantic, "new");
    }

    #[test]
    fn upload_queue_deduplicates_and_bounds_each_admission() {
        let mut queue = UploadQueue::default();
        assert!(queue.push(UploadJob { resource: TileResourceId(1), bytes: 8 }));
        assert!(!queue.push(UploadJob { resource: TileResourceId(1), bytes: 8 }));
        assert!(queue.push(UploadJob { resource: TileResourceId(2), bytes: 8 }));
        assert!(queue.push(UploadJob { resource: TileResourceId(3), bytes: 40 }));
        assert_eq!(queue.admit(UploadBudget { bytes: 16, items: 2 }).len(), 2);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.admit(UploadBudget { bytes: 16, items: 2 })[0].bytes, 40);
    }
}
