//! GUI-independent retained plane-renderer state and bounded upload admission.
//!
//! Browser bindings consume this reducer; network completion order and reactive component order
//! are deliberately absent from its authority model.

use std::collections::{BTreeSet, VecDeque};

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TileResourceId(pub u64);

/// The one production authority for semantic front/building transitions in a 2D pane. It owns no
/// pixels and performs no I/O: the controller presents a scene first, then commits it here. A
/// failed or superseded build may clear only `building`; it can never erase `front`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SemanticFrontBuilding<S> {
    front: Option<S>,
    building: Option<S>,
}

impl<S> Default for SemanticFrontBuilding<S> {
    fn default() -> Self {
        Self {
            front: None,
            building: None,
        }
    }
}

impl<S: Clone + Eq> SemanticFrontBuilding<S> {
    /// Selects the newest desired semantic scene. Returns true when a different admitted front is
    /// still being held while this desired scene builds.
    pub(crate) fn desire(&mut self, desired: S) -> bool {
        if self.front.as_ref() == Some(&desired) {
            self.building = None;
            return false;
        }
        self.building = Some(desired);
        self.front.is_some()
    }

    /// Whether the desired scene may be presented. The first scene never waits behind a threshold;
    /// a replacement must be explicitly admitted by the caller's geometry-aware coverage policy.
    pub(crate) fn can_present(&self, desired: &S, replacement_admitted: bool) -> bool {
        self.front.as_ref() == Some(desired)
            || (self.front.is_none() && self.building.as_ref() == Some(desired))
            || (replacement_admitted && self.building.as_ref() == Some(desired))
    }

    /// Commits only the currently desired building scene. A stale completion is a no-op.
    pub(crate) fn presented(&mut self, desired: &S) -> bool {
        if self.front.as_ref() == Some(desired) {
            return true;
        }
        if self.building.as_ref() != Some(desired) {
            return false;
        }
        self.front = self.building.take();
        true
    }

    pub(crate) fn failed(&mut self, desired: &S) {
        if self.building.as_ref() == Some(desired) {
            self.building = None;
        }
    }

    pub(crate) fn clear(&mut self) {
        self.front = None;
        self.building = None;
    }

    #[cfg(test)]
    fn front(&self) -> Option<&S> {
        self.front.as_ref()
    }

    #[cfg(test)]
    fn building(&self) -> Option<&S> {
        self.building.as_ref()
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

    #[test]
    fn replacement_cannot_displace_front_before_admission() {
        let mut state = SemanticFrontBuilding::default();
        assert!(!state.desire("cut-1"));
        assert!(state.can_present(&"cut-1", false));
        assert!(state.presented(&"cut-1"));

        assert!(state.desire("cut-2"));
        assert!(!state.can_present(&"cut-2", false));
        assert_eq!(state.front(), Some(&"cut-1"));
        assert_eq!(state.building(), Some(&"cut-2"));
        assert!(state.can_present(&"cut-2", true));
        assert!(state.presented(&"cut-2"));
        assert_eq!(state.front(), Some(&"cut-2"));
        assert!(state.building().is_none());
    }

    #[test]
    fn failed_build_keeps_front_and_clears_only_matching_building() {
        let mut state = SemanticFrontBuilding::default();
        state.desire("cut-1");
        state.presented(&"cut-1");
        state.desire("cut-2");
        state.failed(&"stale");
        assert_eq!(state.building(), Some(&"cut-2"));
        state.failed(&"cut-2");
        assert_eq!(state.front(), Some(&"cut-1"));
        assert!(state.building().is_none());
    }

    #[test]
    fn superseded_completion_cannot_commit_over_newer_building() {
        let mut state = SemanticFrontBuilding::default();
        state.desire("cut-1");
        state.presented(&"cut-1");
        state.desire("cut-2");
        state.desire("cut-3");
        assert!(!state.presented(&"cut-2"));
        assert_eq!(state.front(), Some(&"cut-1"));
        assert_eq!(state.building(), Some(&"cut-3"));
    }

    #[test]
    fn upload_queue_deduplicates_and_bounds_each_admission() {
        let mut queue = UploadQueue::default();
        assert!(queue.push(UploadJob {
            resource: TileResourceId(1),
            bytes: 8
        }));
        assert!(!queue.push(UploadJob {
            resource: TileResourceId(1),
            bytes: 8
        }));
        assert!(queue.push(UploadJob {
            resource: TileResourceId(2),
            bytes: 8
        }));
        assert!(queue.push(UploadJob {
            resource: TileResourceId(3),
            bytes: 40
        }));
        assert_eq!(
            queue
                .admit(UploadBudget {
                    bytes: 16,
                    items: 2
                })
                .len(),
            2
        );
        assert_eq!(queue.len(), 1);
        assert_eq!(
            queue.admit(UploadBudget {
                bytes: 16,
                items: 2
            })[0]
                .bytes,
            40
        );
    }
}
