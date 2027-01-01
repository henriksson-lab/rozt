//! GUI-independent annotation mutation authority.

use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LayerRevision {
    pub edited: u64,
    pub saved: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AnnotationSnapshot {
    layers: BTreeMap<u64, LayerRevision>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnnotationCommand {
    Edited { layer: u64 },
    SaveCompleted { layer: u64, revision: u64 },
    Removed { layer: u64 },
}

impl AnnotationSnapshot {
    pub fn apply(&self, command: AnnotationCommand) -> Self {
        let mut next = self.clone();
        match command {
            AnnotationCommand::Edited { layer } => {
                let state = next.layers.entry(layer).or_default();
                state.edited = state.edited.wrapping_add(1).max(1);
            }
            AnnotationCommand::SaveCompleted { layer, revision } => {
                let state = next.layers.entry(layer).or_default();
                if revision == state.edited {
                    state.saved = revision;
                }
            }
            AnnotationCommand::Removed { layer } => {
                next.layers.remove(&layer);
            }
        }
        next
    }

    pub fn revision(&self, layer: u64) -> u64 {
        self.layers.get(&layer).map_or(0, |state| state.edited)
    }

    pub fn is_dirty(&self, layer: u64) -> bool {
        self.layers
            .get(&layer)
            .is_some_and(|state| state.edited != state.saved)
    }

    pub fn accepts_save(&self, layer: u64, revision: u64) -> bool {
        self.revision(layer) == revision
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_save_cannot_clear_a_newer_edit() {
        let state = AnnotationSnapshot::default()
            .apply(AnnotationCommand::Edited { layer: 7 })
            .apply(AnnotationCommand::Edited { layer: 7 });
        let stale = state.apply(AnnotationCommand::SaveCompleted {
            layer: 7,
            revision: 1,
        });
        assert!(stale.is_dirty(7));
        let saved = stale.apply(AnnotationCommand::SaveCompleted {
            layer: 7,
            revision: 2,
        });
        assert!(!saved.is_dirty(7));
    }
}
