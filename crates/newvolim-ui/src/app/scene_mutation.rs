//! Ordered authority for every persisted image-scene mutation in one dataset tab.

use crate::api::{
    ChannelEdit, ImageInstanceAddRequest, ImageInstanceDisplayStateRequest, ImageInstanceOrderEdit,
    ImageInstancePlacementEdit, RigidPlacement,
};
use std::collections::VecDeque;

#[derive(Clone, Debug, Eq, PartialEq)]
enum SceneMutationKey {
    Channel { layer: u64, channel: usize },
    Visibility { layer: u64 },
    Placement { layer: u64 },
    Structural,
    CompleteState,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum SceneMutation {
    Channel(ChannelEdit),
    Visibility {
        layer: u64,
        visible: bool,
    },
    Add(ImageInstanceAddRequest),
    AddCompanion {
        request: ImageInstanceAddRequest,
        default_enabled: bool,
    },
    Remove {
        layer: u64,
    },
    Order {
        layer: u64,
        edit: ImageInstanceOrderEdit,
    },
    Placement {
        layer: u64,
        edit: ImageInstancePlacementEdit,
        remember_previous: Option<(String, RigidPlacement)>,
    },
    CompleteState(ImageInstanceDisplayStateRequest),
}

impl SceneMutation {
    fn key(&self) -> SceneMutationKey {
        match self {
            Self::Channel(edit) => SceneMutationKey::Channel {
                layer: edit.layer_id,
                channel: edit.channel,
            },
            Self::Visibility { layer, .. } => SceneMutationKey::Visibility { layer: *layer },
            Self::Placement { layer, .. } => SceneMutationKey::Placement { layer: *layer },
            Self::CompleteState(_) => SceneMutationKey::CompleteState,
            Self::Add(_) | Self::AddCompanion { .. } | Self::Remove { .. } | Self::Order { .. } => {
                SceneMutationKey::Structural
            }
        }
    }

    pub(super) fn success_status(&self) -> &'static str {
        match self {
            Self::Channel(_) => "Channel settings applied",
            Self::Visibility { .. } => "Layer visibility applied",
            Self::Add(_) | Self::AddCompanion { .. } => "Layer added",
            Self::Remove { .. } => "Image removed",
            Self::Order { .. } => "Image order changed",
            Self::Placement { .. } => "Image placement applied; source unchanged",
            Self::CompleteState(_) => "Image display state applied",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct SceneMutationTicket {
    pub(super) revision: u64,
    pub(super) mutation: SceneMutation,
}

#[derive(Default)]
pub(super) struct SceneMutationCoordinator {
    next_revision: u64,
    inflight: Option<SceneMutationTicket>,
    queued: VecDeque<SceneMutationTicket>,
}

pub(super) struct SceneMutationCompletion {
    pub(super) publish_response: bool,
    pub(super) next: Option<SceneMutationTicket>,
}

impl SceneMutationCoordinator {
    pub(super) fn enqueue(&mut self, mutation: SceneMutation) -> Option<SceneMutationTicket> {
        self.next_revision = self.next_revision.wrapping_add(1).max(1);
        let ticket = SceneMutationTicket {
            revision: self.next_revision,
            mutation,
        };
        let key = ticket.mutation.key();
        if !matches!(key, SceneMutationKey::Structural) {
            self.queued.retain(|queued| queued.mutation.key() != key);
        }
        self.queued.push_back(ticket);
        self.start_next()
    }

    fn start_next(&mut self) -> Option<SceneMutationTicket> {
        if self.inflight.is_some() {
            return None;
        }
        let next = self.queued.pop_front()?;
        self.inflight = Some(next.clone());
        Some(next)
    }

    pub(super) fn complete(&mut self, revision: u64) -> Option<SceneMutationCompletion> {
        if self.inflight.as_ref().map(|ticket| ticket.revision) != Some(revision) {
            return None;
        }
        self.inflight = None;
        let publish_response = self.queued.is_empty();
        let next = self.start_next();
        Some(SceneMutationCompletion {
            publish_response,
            next,
        })
    }

    pub(super) fn busy(&self) -> bool {
        self.inflight.is_some() || !self.queued.is_empty()
    }

    pub(super) fn reset(&mut self) {
        self.next_revision = self.next_revision.wrapping_add(1).max(1);
        self.inflight = None;
        self.queued.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_semantic_keys_and_only_publishes_the_latest_projection() {
        let mut coordinator = SceneMutationCoordinator::default();
        let first = coordinator
            .enqueue(SceneMutation::Visibility {
                layer: 7,
                visible: false,
            })
            .unwrap();
        assert!(coordinator
            .enqueue(SceneMutation::Visibility {
                layer: 7,
                visible: true,
            })
            .is_none());
        assert!(coordinator
            .enqueue(SceneMutation::Visibility {
                layer: 7,
                visible: false,
            })
            .is_none());

        let first_completion = coordinator.complete(first.revision).unwrap();
        assert!(!first_completion.publish_response);
        let latest = first_completion.next.unwrap();
        assert!(matches!(
            latest.mutation,
            SceneMutation::Visibility {
                layer: 7,
                visible: false
            }
        ));
        let latest_completion = coordinator.complete(latest.revision).unwrap();
        assert!(latest_completion.publish_response);
        assert!(latest_completion.next.is_none());
    }

    #[test]
    fn completion_for_a_retired_revision_cannot_advance_the_queue() {
        let mut coordinator = SceneMutationCoordinator::default();
        let first = coordinator
            .enqueue(SceneMutation::Visibility {
                layer: 1,
                visible: true,
            })
            .unwrap();
        coordinator.reset();
        assert!(coordinator.complete(first.revision).is_none());
        assert!(!coordinator.busy());
    }
}
