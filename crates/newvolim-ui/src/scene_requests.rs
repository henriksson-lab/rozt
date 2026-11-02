//! GUI-independent ordering state machine for mutations of one dataset scene.

use newvolim_protocol::{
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
pub(crate) enum SceneMutation {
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

    pub(crate) fn success_status(&self) -> &'static str {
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
pub(crate) struct SceneMutationTicket {
    pub(crate) revision: u64,
    pub(crate) mutation: SceneMutation,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SceneMutationSnapshot {
    pub(crate) inflight_revision: Option<u64>,
    pub(crate) queued_revisions: Vec<u64>,
    pub(crate) latest_revision: u64,
}

#[derive(Clone, Debug)]
pub(crate) enum SceneMutationCommand {
    Enqueue(SceneMutation),
    Complete { revision: u64 },
    Reset,
}

#[derive(Default)]
pub(crate) struct SceneMutationCoordinator {
    next_revision: u64,
    inflight: Option<SceneMutationTicket>,
    queued: VecDeque<SceneMutationTicket>,
}

pub(crate) struct SceneMutationCompletion {
    pub(crate) publish_response: bool,
    pub(crate) next: Option<SceneMutationTicket>,
}

pub(crate) enum SceneMutationEffect {
    Started(Option<SceneMutationTicket>),
    Completed(Option<SceneMutationCompletion>),
    Reset,
}

impl SceneMutationCoordinator {
    pub(crate) fn apply(&mut self, command: SceneMutationCommand) -> SceneMutationEffect {
        match command {
            SceneMutationCommand::Enqueue(mutation) => {
                SceneMutationEffect::Started(self.enqueue(mutation))
            }
            SceneMutationCommand::Complete { revision } => {
                SceneMutationEffect::Completed(self.complete(revision))
            }
            SceneMutationCommand::Reset => {
                self.reset();
                SceneMutationEffect::Reset
            }
        }
    }

    pub(crate) fn enqueue(&mut self, mutation: SceneMutation) -> Option<SceneMutationTicket> {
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

    pub(crate) fn complete(&mut self, revision: u64) -> Option<SceneMutationCompletion> {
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

    pub(crate) fn busy(&self) -> bool {
        self.inflight.is_some() || !self.queued.is_empty()
    }

    pub(crate) fn reset(&mut self) {
        self.next_revision = self.next_revision.wrapping_add(1).max(1);
        self.inflight = None;
        self.queued.clear();
    }

    pub(crate) fn snapshot(&self) -> SceneMutationSnapshot {
        SceneMutationSnapshot {
            inflight_revision: self.inflight.as_ref().map(|ticket| ticket.revision),
            queued_revisions: self.queued.iter().map(|ticket| ticket.revision).collect(),
            latest_revision: self.next_revision,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_semantic_keys_and_only_publishes_latest_projection() {
        let mut coordinator = SceneMutationCoordinator::default();
        let first = coordinator
            .enqueue(SceneMutation::Visibility {
                layer: 7,
                visible: false,
            })
            .unwrap();
        coordinator.enqueue(SceneMutation::Visibility {
            layer: 7,
            visible: true,
        });
        coordinator.enqueue(SceneMutation::Visibility {
            layer: 7,
            visible: false,
        });
        assert_eq!(coordinator.snapshot().queued_revisions.len(), 1);
        let completion = coordinator.complete(first.revision).unwrap();
        assert!(!completion.publish_response);
        let latest = completion.next.unwrap();
        assert!(matches!(
            latest.mutation,
            SceneMutation::Visibility { visible: false, .. }
        ));
        assert!(
            coordinator
                .complete(latest.revision)
                .unwrap()
                .publish_response
        );
    }

    #[test]
    fn retired_revision_cannot_advance_queue() {
        let mut coordinator = SceneMutationCoordinator::default();
        let first = coordinator
            .enqueue(SceneMutation::Visibility {
                layer: 1,
                visible: true,
            })
            .unwrap();
        coordinator.apply(SceneMutationCommand::Reset);
        assert!(coordinator.complete(first.revision).is_none());
        assert!(!coordinator.busy());
    }
}
