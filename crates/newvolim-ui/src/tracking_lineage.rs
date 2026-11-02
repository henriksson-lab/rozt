//! Revision-guarded tracking/lineage annotation transitions.

use newvolim_protocol::{LineageAnnotationOperation, LineageAnnotationSnapshot};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LineageMutationSnapshot {
    pub value: LineageAnnotationSnapshot,
    pub request_generation: u64,
    pub saving: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LineageCommand {
    Begin {
        generation: u64,
    },
    Complete {
        generation: u64,
        value: Result<LineageAnnotationSnapshot, String>,
    },
    Refresh(LineageAnnotationSnapshot),
}

impl LineageMutationSnapshot {
    pub fn mutation(
        &self,
        change: LineageAnnotationOperation,
    ) -> newvolim_protocol::LineageAnnotationMutation {
        newvolim_protocol::LineageAnnotationMutation {
            expected_revision: self.value.revision,
            change,
        }
    }

    pub fn apply(&self, command: LineageCommand) -> Self {
        let mut next = self.clone();
        match command {
            LineageCommand::Begin { generation } => {
                next.request_generation = generation;
                next.saving = true;
                next.error = None;
            }
            LineageCommand::Complete { generation, value }
                if generation == next.request_generation =>
            {
                next.saving = false;
                match value {
                    Ok(value) => {
                        next.value = value;
                        next.error = None;
                    }
                    Err(error) => next.error = Some(error),
                }
            }
            LineageCommand::Refresh(value) if value.revision >= next.value.revision => {
                next.value = value
            }
            _ => {}
        }
        next
    }
}

pub fn accepts_completion(current_generation: u64, completion_generation: u64) -> bool {
    current_generation == completion_generation
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_lineage_completion_is_ignored() {
        let current = LineageMutationSnapshot::default()
            .apply(LineageCommand::Begin { generation: 1 })
            .apply(LineageCommand::Begin { generation: 2 });
        let old = LineageAnnotationSnapshot {
            revision: 4,
            ..Default::default()
        };
        let current = current.apply(LineageCommand::Complete {
            generation: 1,
            value: Ok(old),
        });
        assert!(current.saving);
        assert_eq!(current.value.revision, 0);
    }

    #[test]
    fn refresh_never_rolls_revision_back() {
        let state = LineageMutationSnapshot {
            value: LineageAnnotationSnapshot {
                revision: 8,
                ..Default::default()
            },
            ..Default::default()
        };
        let stale = LineageAnnotationSnapshot {
            revision: 7,
            ..Default::default()
        };
        assert_eq!(
            state.apply(LineageCommand::Refresh(stale)).value.revision,
            8
        );
    }
}
