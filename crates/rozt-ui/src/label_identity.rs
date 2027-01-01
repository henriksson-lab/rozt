//! Label identity and multi-selection reducer shared by all panes.

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LabelSelectionSnapshot {
    /// Most recently selected identity. Rendering may treat this as the primary selection.
    pub primary: Option<u64>,
    /// Older identities, in deterministic selection order.
    pub additional: Vec<u64>,
    pub toggled_only: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LabelSelectionCommand {
    Select { id: u64, additive: bool },
    Clear,
    SetToggledOnly(bool),
}

/// Apply the canonical identity transition while retaining the caller's immutable payloads.
/// This lets UI stores keep `LabelInspection` metadata without reimplementing selection rules.
pub fn transition_payload<T: Clone>(
    primary: &mut Option<T>,
    additional: &mut Vec<T>,
    value: T,
    additive: bool,
    identity: impl Fn(&T) -> u64,
) {
    let id = identity(&value);
    if id == 0 {
        if !additive {
            *primary = None;
            additional.clear();
        }
    } else if !additive {
        *primary = Some(value);
        additional.clear();
    } else if primary.as_ref().is_some_and(|item| identity(item) == id) {
        *primary = additional.pop();
    } else if let Some(index) = additional.iter().position(|item| identity(item) == id) {
        additional.remove(index);
    } else if let Some(previous) = primary.replace(value) {
        additional.push(previous);
    }
}

impl LabelSelectionSnapshot {
    pub fn apply(&self, command: LabelSelectionCommand) -> Self {
        let mut next = self.clone();
        match command {
            LabelSelectionCommand::Clear => {
                next.primary = None;
                next.additional.clear();
            }
            LabelSelectionCommand::SetToggledOnly(value) => next.toggled_only = value,
            LabelSelectionCommand::Select { id: 0, additive } => {
                if !additive {
                    next.primary = None;
                    next.additional.clear();
                }
            }
            LabelSelectionCommand::Select {
                id,
                additive: false,
            } => {
                next.primary = Some(id);
                next.additional.clear();
            }
            LabelSelectionCommand::Select { id, additive: true } => {
                if next.primary == Some(id) {
                    next.primary = next.additional.pop();
                } else if let Some(index) = next.additional.iter().position(|value| *value == id) {
                    next.additional.remove(index);
                } else if let Some(previous) = next.primary.replace(id) {
                    next.additional.push(previous);
                }
            }
        }
        next
    }

    pub fn selected(&self) -> impl Iterator<Item = u64> + '_ {
        self.additional.iter().copied().chain(self.primary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn additive_selection_toggles_without_duplicates() {
        let state = LabelSelectionSnapshot::default()
            .apply(LabelSelectionCommand::Select {
                id: 2,
                additive: false,
            })
            .apply(LabelSelectionCommand::Select {
                id: 3,
                additive: true,
            })
            .apply(LabelSelectionCommand::Select {
                id: 2,
                additive: true,
            });
        assert_eq!(state.selected().collect::<Vec<_>>(), vec![3]);
    }

    #[test]
    fn toggled_only_is_independent_of_identity_selection() {
        let state = LabelSelectionSnapshot::default()
            .apply(LabelSelectionCommand::Select {
                id: 9,
                additive: false,
            })
            .apply(LabelSelectionCommand::SetToggledOnly(true));
        assert_eq!(state.primary, Some(9));
        assert!(state.toggled_only);
    }
}
