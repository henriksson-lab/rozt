//! Explicit rotation pivots of layer pose editing, kept per image instance so that arming
//! another layer never reuses the previous layer's pivot.

use std::collections::HashMap;

/// Explicit pivots per image instance, in each layer's own frame (so they move with the
/// layer). Only finite points are stored; a layer without one rotates about its own centre.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PivotBook(HashMap<String, [f64; 3]>);

impl PivotBook {
    pub(crate) fn get(&self, instance: &str) -> Option<[f64; 3]> {
        self.0.get(instance).copied()
    }

    /// Set, or with `None` (or a non-finite point) clear, the pivot of `instance`.
    pub(crate) fn set(&mut self, instance: &str, pivot: Option<[f64; 3]>) {
        match pivot.filter(|p| p.iter().all(|v| v.is_finite())) {
            Some(pivot) => {
                self.0.insert(instance.to_owned(), pivot);
            }
            None => {
                self.0.remove(instance);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PivotBook;

    #[test]
    fn pivots_are_kept_per_layer() {
        let mut book = PivotBook::default();
        book.set("a", Some([1.0, 2.0, 3.0]));
        // Arming another layer: it has no pivot of its own (its centre is used) and does not
        // inherit the previous layer's.
        assert_eq!(book.get("b"), None);
        book.set("b", Some([4.0, 5.0, 6.0]));
        // Switching back restores the first layer's pivot.
        assert_eq!(book.get("a"), Some([1.0, 2.0, 3.0]));
        assert_eq!(book.get("b"), Some([4.0, 5.0, 6.0]));
        book.set("a", None);
        assert_eq!(book.get("a"), None);
        assert_eq!(book.get("b"), Some([4.0, 5.0, 6.0]));
        book.set("b", Some([f64::NAN, 0.0, 0.0]));
        assert_eq!(book.get("b"), None, "non-finite pivots are not stored");
    }
}
