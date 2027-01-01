//! Domain-neutral compare-and-swap decision for revisioned documents.
//!
//! Storage locking, atomic replacement, revision generation, and scientific validation remain
//! domain responsibilities. This type owns only the semantics that are genuinely shared: an
//! expected revision must match the observed document before mutation, and a completed write is
//! classified from its authoritative before/after revisions.

use std::fmt;

/// A durable compare-and-swap revision has exhausted its finite wire/storage domain.
///
/// Reusing zero after wrapping (or repeating `u64::MAX` through saturation) would make an old
/// mutation witness valid again.  Callers must reject the write instead.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RevisionExhausted {
    pub(crate) current: u64,
}

impl fmt::Display for RevisionExhausted {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "durable revision {} cannot be advanced without reusing a prior value",
            self.current
        )
    }
}

impl std::error::Error for RevisionExhausted {}

/// Advance a persisted/CAS revision without permitting ABA through overflow.
pub(crate) const fn next_durable_revision(current: u64) -> Result<u64, RevisionExhausted> {
    match current.checked_add(1) {
        Some(next) => Ok(next),
        None => Err(RevisionExhausted { current }),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RevisionConflict<R> {
    pub(crate) expected: R,
    pub(crate) current: R,
}

impl<R: fmt::Display> fmt::Display for RevisionConflict<R> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "revision conflict: expected {}, current {}",
            self.expected, self.current
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VersionedDocument<R, D> {
    pub(crate) revision: R,
    pub(crate) document: D,
}

impl<R, D> VersionedDocument<R, D> {
    pub(crate) const fn new(revision: R, document: D) -> Self {
        Self { revision, document }
    }
}

impl<R: Clone + Eq, D> VersionedDocument<R, D> {
    /// Produce a witness which can classify a later authoritative commit. Callers cannot obtain
    /// this witness for a stale expected revision.
    pub(crate) fn verify_expected(
        &self,
        expected: &R,
    ) -> Result<RevisionWitness<R>, RevisionConflict<R>> {
        if expected == &self.revision {
            Ok(RevisionWitness {
                previous: self.revision.clone(),
            })
        } else {
            Err(RevisionConflict {
                expected: expected.clone(),
                current: self.revision.clone(),
            })
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RevisionWitness<R> {
    previous: R,
}

impl<R: Eq> RevisionWitness<R> {
    pub(crate) fn commit<D>(self, next: VersionedDocument<R, D>) -> VersionedCommit<R, D> {
        if self.previous == next.revision {
            VersionedCommit::Unchanged(next)
        } else {
            VersionedCommit::Updated(next)
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum VersionedCommit<R, D> {
    Unchanged(VersionedDocument<R, D>),
    Updated(VersionedDocument<R, D>),
}

impl<R, D> VersionedCommit<R, D> {
    pub(crate) const fn changed(&self) -> bool {
        matches!(self, Self::Updated(_))
    }

    pub(crate) fn into_document(self) -> VersionedDocument<R, D> {
        match self {
            Self::Unchanged(document) | Self::Updated(document) => document,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_revision_cannot_produce_a_commit_witness() {
        let document = VersionedDocument::new(7_u64, "current");
        assert_eq!(
            document.verify_expected(&6).unwrap_err(),
            RevisionConflict {
                expected: 6,
                current: 7
            }
        );
    }

    #[test]
    fn authoritative_revision_classifies_noop_and_update() {
        let document = VersionedDocument::new("r1", "current");
        let witness = document.verify_expected(&"r1").unwrap();
        assert!(!witness
            .clone()
            .commit(VersionedDocument::new("r1", "same"))
            .changed());
        assert!(witness
            .commit(VersionedDocument::new("r2", "next"))
            .changed());
    }

    #[test]
    fn durable_revision_exhaustion_is_explicit_instead_of_reusing_a_value() {
        assert_eq!(next_durable_revision(0), Ok(1));
        assert_eq!(
            next_durable_revision(u64::MAX),
            Err(RevisionExhausted { current: u64::MAX })
        );
    }
}
