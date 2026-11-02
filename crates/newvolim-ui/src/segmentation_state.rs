//! Leptos-free SAM prompt and correction history transitions.

use newvolim_protocol::{
    SamBoxPrompt, SamMaskStroke, SamPointPrompt, SamPromptSet, SamRleMask, SamWorkArea,
};

#[derive(Clone, Debug)]
pub enum PromptEdit {
    AddPoint(SamPointPrompt),
    AddBox(SamBoxPrompt),
    AddMaskStroke(SamMaskStroke),
    DeletePoint(usize),
    Clear,
}

#[derive(Clone, Debug)]
pub enum PromptCommand {
    Restore(SamPromptSet),
    Edit { z: u32, edit: PromptEdit },
    Undo,
    Redo,
    ClearHistory,
}

#[derive(Clone, Debug)]
pub struct PromptHistory {
    pub current: SamPromptSet,
    pub undo: Vec<SamPromptSet>,
    pub redo: Vec<SamPromptSet>,
}

impl PromptHistory {
    pub fn apply(&mut self, command: PromptCommand) {
        match command {
            PromptCommand::Restore(value) => self.current = value,
            PromptCommand::Edit { z, edit } => {
                self.undo.push(self.current.clone());
                if self.undo.len() > 100 {
                    self.undo.remove(0);
                }
                self.redo.clear();
                self.current.revision = self.current.revision.wrapping_add(1);
                self.current.z = z;
                match edit {
                    PromptEdit::AddPoint(value) => self.current.points.push(value),
                    PromptEdit::AddBox(value) => self.current.boxes.push(value),
                    PromptEdit::AddMaskStroke(value) => self.current.mask_strokes.push(value),
                    PromptEdit::DeletePoint(index) if index < self.current.points.len() => {
                        self.current.points.remove(index);
                    }
                    PromptEdit::DeletePoint(_) => {}
                    PromptEdit::Clear => {
                        self.current.points.clear();
                        self.current.boxes.clear();
                        self.current.mask_strokes.clear();
                    }
                }
            }
            PromptCommand::Undo => {
                if let Some(previous) = self.undo.pop() {
                    self.redo.push(self.current.clone());
                    self.current = previous;
                }
            }
            PromptCommand::Redo => {
                if let Some(next) = self.redo.pop() {
                    self.undo.push(self.current.clone());
                    self.current = next;
                }
            }
            PromptCommand::ClearHistory => {
                self.undo.clear();
                self.redo.clear();
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CorrectionHistory {
    pub applied: Vec<SamMaskStroke>,
    pub redo: Vec<SamMaskStroke>,
}
impl CorrectionHistory {
    pub fn add(&mut self, value: SamMaskStroke) {
        self.applied.push(value);
        self.redo.clear();
    }
    pub fn undo(&mut self) {
        if let Some(value) = self.applied.pop() {
            self.redo.push(value);
        }
    }
    pub fn redo(&mut self) {
        if let Some(value) = self.redo.pop() {
            self.applied.push(value);
        }
    }
    pub fn clear(&mut self) {
        self.applied.clear();
        self.redo.clear();
    }
}

pub fn upsert_work_area(areas: &mut Vec<SamWorkArea>, value: SamWorkArea) {
    if let Some(area) = areas.iter_mut().find(|area| area.id == value.id) {
        *area = value;
    } else {
        areas.push(value);
        areas.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    }
}

pub fn record_propagation_mask(
    items: &mut Vec<(u64, u32, SamRleMask)>,
    value: (u64, u32, SamRleMask),
) {
    items.retain(|(_, z, _)| *z != value.1);
    items.push(value);
    items.sort_unstable_by_key(|(_, z, _)| *z);
}

#[cfg(test)]
mod tests {
    use super::*;
    fn prompts() -> SamPromptSet {
        SamPromptSet {
            revision: 0,
            z: 0,
            points: vec![],
            boxes: vec![],
            mask_strokes: vec![],
            mask_session: None,
        }
    }
    #[test]
    fn prompt_history_round_trips_without_ui() {
        let mut state = PromptHistory {
            current: prompts(),
            undo: vec![],
            redo: vec![],
        };
        state.apply(PromptCommand::ClearHistory);
        state.apply(PromptCommand::Edit {
            z: 7,
            edit: PromptEdit::Clear,
        });
        assert_eq!(state.current.revision, 1);
        state.apply(PromptCommand::Undo);
        assert_eq!(state.current.revision, 0);
        state.apply(PromptCommand::Redo);
        assert_eq!(state.current.revision, 1);
    }
}
