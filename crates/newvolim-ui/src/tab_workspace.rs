//! Dataset-tab cache ownership and restoration lifecycle.
//!
//! The previous UI protocol counted two unrelated callbacks.  This store gives every open a
//! token and names the metadata which has completed, so a late response from an older open cannot
//! restore state into a newer workspace (including a newer open of the same dataset).

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct WorkspaceToken(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MetadataPart {
    Image,
    Features,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RestorePhase<S> {
    Idle,
    Opening {
        token: WorkspaceToken,
        dataset: String,
        snapshot: S,
        image_ready: bool,
        features_ready: bool,
    },
    MetadataReady {
        token: WorkspaceToken,
        dataset: String,
        snapshot: S,
    },
    Restoring {
        token: WorkspaceToken,
        dataset: String,
    },
    Ready {
        token: WorkspaceToken,
        dataset: String,
    },
}

pub struct TabWorkspaceStore<C, S> {
    cached: HashMap<String, C>,
    next_token: u64,
    phase: RestorePhase<S>,
}

impl<C, S> Default for TabWorkspaceStore<C, S> {
    fn default() -> Self {
        Self {
            cached: HashMap::new(),
            next_token: 0,
            phase: RestorePhase::Idle,
        }
    }
}

impl<C, S: Clone> TabWorkspaceStore<C, S> {
    /// Drop every cached workspace when its server authority changes.
    pub fn clear(&mut self) {
        self.cached.clear();
        self.next_token = self.next_token.wrapping_add(1);
        self.phase = RestorePhase::Idle;
    }

    pub fn cache(&mut self, dataset: String, workspace: C) {
        self.cached.insert(dataset, workspace);
    }

    pub fn take_cached(&mut self, dataset: &str) -> Option<C> {
        self.cached.remove(dataset)
    }

    pub fn remove_cached(&mut self, dataset: &str) {
        self.cached.remove(dataset);
    }

    /// Begin a new semantic open. A tab without a cached snapshot is immediately ready; it has
    /// no state to restore after metadata settles.
    pub fn begin_open(&mut self, dataset: String, snapshot: Option<S>) -> WorkspaceToken {
        self.next_token = self.next_token.wrapping_add(1).max(1);
        let token = WorkspaceToken(self.next_token);
        self.phase = match snapshot {
            Some(snapshot) => RestorePhase::Opening {
                token,
                dataset,
                snapshot,
                image_ready: false,
                features_ready: false,
            },
            None => RestorePhase::Ready { token, dataset },
        };
        token
    }

    pub fn token_for(&self, dataset: &str) -> Option<WorkspaceToken> {
        match &self.phase {
            RestorePhase::Opening {
                token,
                dataset: current,
                ..
            }
            | RestorePhase::MetadataReady {
                token,
                dataset: current,
                ..
            }
            | RestorePhase::Restoring {
                token,
                dataset: current,
            }
            | RestorePhase::Ready {
                token,
                dataset: current,
            } if current == dataset => Some(*token),
            _ => None,
        }
    }

    pub fn metadata_ready(
        &mut self,
        token: WorkspaceToken,
        dataset: &str,
        part: MetadataPart,
    ) -> bool {
        let RestorePhase::Opening {
            token: current,
            dataset: current_dataset,
            snapshot,
            image_ready,
            features_ready,
        } = &mut self.phase
        else {
            return false;
        };
        if *current != token || current_dataset != dataset {
            return false;
        }
        match part {
            MetadataPart::Image => *image_ready = true,
            MetadataPart::Features => *features_ready = true,
        }
        if *image_ready && *features_ready {
            self.phase = RestorePhase::MetadataReady {
                token,
                dataset: dataset.to_owned(),
                snapshot: snapshot.clone(),
            };
        }
        true
    }

    pub fn metadata_failed(
        &mut self,
        token: WorkspaceToken,
        dataset: &str,
        part: MetadataPart,
    ) -> bool {
        let RestorePhase::Opening {
            token: current,
            dataset: current_dataset,
            snapshot,
            image_ready,
            features_ready,
        } = &mut self.phase
        else {
            return false;
        };
        if *current != token || current_dataset != dataset {
            return false;
        }
        // A cached workspace is still useful when one independently loaded metadata family is
        // unavailable. Treat failure as settled for the restoration barrier; the caller keeps
        // the error visible and the successful family remains authoritative.
        match part {
            MetadataPart::Image => *image_ready = true,
            MetadataPart::Features => *features_ready = true,
        }
        if *image_ready && *features_ready {
            self.phase = RestorePhase::MetadataReady {
                token,
                dataset: dataset.to_owned(),
                snapshot: snapshot.clone(),
            };
        }
        true
    }

    pub fn take_metadata_ready(&mut self) -> Option<(WorkspaceToken, String, S)> {
        let RestorePhase::MetadataReady {
            token,
            dataset,
            snapshot,
        } = &self.phase
        else {
            return None;
        };
        let result = (*token, dataset.clone(), snapshot.clone());
        self.phase = RestorePhase::Restoring {
            token: *token,
            dataset: dataset.clone(),
        };
        Some(result)
    }

    pub fn restored(&mut self, token: WorkspaceToken, dataset: &str) -> bool {
        if !matches!(
            &self.phase,
            RestorePhase::Restoring { token: current, dataset: current_dataset }
                if *current == token && current_dataset == dataset
        ) {
            return false;
        }
        self.phase = RestorePhase::Ready {
            token,
            dataset: dataset.to_owned(),
        };
        true
    }

    pub fn cancel_restore(&mut self) {
        self.phase = RestorePhase::Idle;
    }

    pub fn phase(&self) -> &RestorePhase<S> {
        &self.phase
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_open_cannot_restore_into_new_open_of_same_dataset() {
        let mut tabs = TabWorkspaceStore::<(), &'static str>::default();
        let old = tabs.begin_open("cells".into(), Some("old"));
        let current = tabs.begin_open("cells".into(), Some("current"));
        assert!(!tabs.metadata_ready(old, "cells", MetadataPart::Image));
        assert!(tabs.metadata_ready(current, "cells", MetadataPart::Image));
        assert!(tabs.metadata_ready(current, "cells", MetadataPart::Features));
        assert_eq!(
            tabs.take_metadata_ready(),
            Some((current, "cells".into(), "current"))
        );
        assert!(tabs.restored(current, "cells"));
    }

    #[test]
    fn cache_and_lifecycle_have_one_owner() {
        let mut tabs = TabWorkspaceStore::<u32, ()>::default();
        tabs.cache("a".into(), 7);
        assert_eq!(tabs.take_cached("a"), Some(7));
        let token = tabs.begin_open("a".into(), None);
        assert!(matches!(
            tabs.phase(),
            RestorePhase::Ready { token: current, dataset } if *current == token && dataset == "a"
        ));
    }

    #[test]
    fn one_failed_metadata_part_does_not_discard_cached_restore() {
        let mut tabs = TabWorkspaceStore::<(), &'static str>::default();
        let token = tabs.begin_open("cells".into(), Some("cached"));
        assert!(tabs.metadata_failed(token, "cells", MetadataPart::Features));
        assert!(tabs.metadata_ready(token, "cells", MetadataPart::Image));
        assert_eq!(
            tabs.take_metadata_ready(),
            Some((token, "cells".into(), "cached"))
        );
    }

    #[test]
    fn authority_change_drops_cached_tabs_and_invalidates_restore_tokens() {
        let mut tabs = TabWorkspaceStore::<u32, &'static str>::default();
        tabs.cache("cells".into(), 7);
        let old = tabs.begin_open("cells".into(), Some("old server"));
        tabs.clear();
        assert_eq!(tabs.take_cached("cells"), None);
        assert!(!tabs.metadata_ready(old, "cells", MetadataPart::Image));
        assert!(matches!(tabs.phase(), RestorePhase::Idle));
    }
}
