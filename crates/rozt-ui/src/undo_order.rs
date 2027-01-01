//! Order of undoable operations across features (the data model behind the app-wide Undo/Redo).
//! Entries only name *which* feature stack to step; the feature keeps its own snapshots.

/// Linear undo/redo order with a bounded undo length.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoOrder<T> {
    undo: Vec<T>,
    redo: Vec<T>,
    limit: usize,
}

impl<T: Clone> UndoOrder<T> {
    pub fn new(limit: usize) -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            limit: limit.max(1),
        }
    }

    /// A new edit: it becomes the newest undo entry and the redo branch is dropped.
    pub fn push(&mut self, entry: T) {
        self.undo.push(entry);
        if self.undo.len() > self.limit {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Take the newest entry to undo. Entries whose feature can redo move onto the redo stack.
    pub fn take_undo(&mut self, redoable: impl Fn(&T) -> bool) -> Option<T> {
        let entry = self.undo.pop()?;
        if redoable(&entry) {
            self.redo.push(entry.clone());
        }
        Some(entry)
    }

    /// Take the newest undone entry back onto the undo stack.
    pub fn take_redo(&mut self) -> Option<T> {
        let entry = self.redo.pop()?;
        self.undo.push(entry.clone());
        Some(entry)
    }

    pub fn undo_entries(&self) -> &[T] {
        &self.undo
    }

    pub fn redo_entries(&self) -> &[T] {
        &self.redo
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::UndoOrder;

    #[test]
    fn new_edits_drop_redo_and_undo_only_entries_are_not_redone() {
        let mut order = UndoOrder::new(3);
        let redoable = |entry: &&str| !entry.starts_with("annotation");
        order.push("move a");
        order.push("annotation b");
        assert_eq!(order.take_undo(redoable), Some("annotation b"));
        assert!(order.redo_entries().is_empty());
        assert_eq!(order.take_undo(redoable), Some("move a"));
        assert_eq!(order.redo_entries(), ["move a"]);
        assert_eq!(order.take_redo(), Some("move a"));
        assert_eq!(order.undo_entries(), ["move a"]);
        order.take_undo(redoable);
        order.push("deform c");
        assert!(order.redo_entries().is_empty());
        assert_eq!(order.take_redo(), None);
    }

    #[test]
    fn undo_length_is_bounded_oldest_first() {
        let mut order = UndoOrder::new(2);
        for entry in [1, 2, 3] {
            order.push(entry);
        }
        assert_eq!(order.undo_entries(), [2, 3]);
        order.clear();
        assert_eq!(order.take_undo(|_| true), None);
    }
}
