//! Typed admission for asynchronous work where exactly one keyed request may remain current.
//!
//! This intentionally models less than [`crate::lifecycle::ResourceLifecycle`]: there are no
//! presentation/refinement phases, cache leases, retries, or backend transitions.  Issuing a new
//! claim cancels the previous claim, including a previous claim for the same semantic key.

use crate::lifecycle::{CancellationSource, CancellationToken};
use std::borrow::Borrow;

#[derive(Clone, Debug)]
pub struct LatestRequestTicket<K> {
    generation: u64,
    key: K,
    cancellation: CancellationToken,
}

impl<K> LatestRequestTicket<K> {
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub const fn key(&self) -> &K {
        &self.key
    }

    pub fn cancelled(&self) -> bool {
        self.cancellation.cancelled()
    }
}

#[derive(Clone, Debug)]
struct ActiveRequest<K> {
    generation: u64,
    key: K,
    cancellation: CancellationSource,
}

/// Monotonic, typed authority for one latest-only request slot.
#[derive(Clone, Debug)]
pub struct LatestRequestAuthority<K> {
    next_generation: u64,
    active: Option<ActiveRequest<K>>,
}

impl<K> Default for LatestRequestAuthority<K> {
    fn default() -> Self {
        Self {
            next_generation: 0,
            active: None,
        }
    }
}

impl<K: Clone + Eq> LatestRequestAuthority<K> {
    pub fn issue(&mut self, key: K) -> LatestRequestTicket<K> {
        self.cancel();
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        let cancellation = CancellationSource::new();
        let ticket = LatestRequestTicket {
            generation: self.next_generation,
            key: key.clone(),
            cancellation: cancellation.token(),
        };
        self.active = Some(ActiveRequest {
            generation: ticket.generation,
            key,
            cancellation,
        });
        ticket
    }

    pub fn accepts(&self, ticket: &LatestRequestTicket<K>) -> bool {
        !ticket.cancelled()
            && self.active.as_ref().is_some_and(|active| {
                !active.cancellation.token().cancelled()
                    && active.generation == ticket.generation
                    && active.key == ticket.key
            })
    }

    /// Admission helper for owners which retain their semantic key and generation separately.
    pub fn accepts_parts<Q>(&self, generation: u64, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Eq + ?Sized,
    {
        self.active.as_ref().is_some_and(|active| {
            !active.cancellation.token().cancelled()
                && active.generation == generation
                && active.key.borrow() == key
        })
    }

    /// Admission helper for an epoch whose semantic key is checked by an enclosing authority.
    pub fn accepts_generation(&self, generation: u64) -> bool {
        self.active.as_ref().is_some_and(|active| {
            !active.cancellation.token().cancelled() && active.generation == generation
        })
    }

    pub fn current_generation(&self) -> u64 {
        self.active.as_ref().map_or(0, |active| active.generation)
    }

    pub fn current_key(&self) -> Option<&K> {
        self.active.as_ref().map(|active| &active.key)
    }

    pub fn finish(&mut self, ticket: &LatestRequestTicket<K>) -> bool {
        if !self.accepts(ticket) {
            return false;
        }
        self.cancel();
        true
    }

    pub fn cancel(&mut self) {
        if let Some(active) = self.active.take() {
            active.cancellation.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takeover_cancels_old_ticket_even_for_same_key() {
        let mut authority = LatestRequestAuthority::default();
        let old = authority.issue("dataset-a");
        let current = authority.issue("dataset-a");
        assert!(old.cancelled());
        assert!(!authority.accepts(&old));
        assert!(authority.accepts(&current));
    }

    #[test]
    fn stale_generation_or_semantic_key_is_rejected() {
        let mut authority = LatestRequestAuthority::default();
        let old = authority.issue(("server-a", "catalog"));
        let current = authority.issue(("server-b", "catalog"));
        assert!(!authority.accepts_parts(old.generation(), old.key()));
        assert!(!authority.accepts_parts(current.generation(), old.key()));
        assert!(authority.accepts_parts(current.generation(), current.key()));
    }

    #[test]
    fn finish_and_explicit_cancel_revoke_admission() {
        let mut authority = LatestRequestAuthority::default();
        let finished = authority.issue("job-1");
        assert!(authority.finish(&finished));
        assert!(finished.cancelled());
        assert!(!authority.accepts(&finished));

        let cancelled = authority.issue("job-2");
        authority.cancel();
        assert!(cancelled.cancelled());
        assert!(!authority.accepts(&cancelled));
    }

    #[test]
    fn richer_resource_owners_are_deliberately_not_flattened() {
        let request_store = include_str!("request_store.rs");
        let plane_loading = include_str!("plane_loading.rs");
        let resource_cache = include_str!("resource_cache.rs");
        let render_store = include_str!("app/services/render_store.rs");
        let measurement_store = include_str!("app/services/measurement_store.rs");
        for source in [
            plane_loading,
            resource_cache,
            render_store,
            measurement_store,
        ] {
            assert!(!source.contains("LatestRequestAuthority"));
        }
        assert!(request_store.contains("ResourceLifecycle"));
        assert!(plane_loading.contains("FetchClaim"));
        assert!(render_store.contains("ResourceLifecycle"));
        assert!(measurement_store.contains("RequestScheduled"));
    }

    #[test]
    fn matching_ui_owners_cannot_regrow_parallel_generation_fields() {
        let browser = include_str!("app/core/request_authority.rs");
        let session = include_str!("app/application/session/lifecycle/requests.rs");
        let jobs = include_str!("app/services/job_store.rs");
        assert!(browser.contains("LatestRequestAuthority<K>"));
        assert!(session.matches("LatestRequestAuthority<").count() >= 3);
        assert!(!session.contains("StoredValue<u64"));
        assert!(jobs.matches("LatestRequestAuthority<").count() >= 2);
        for retired_field in [
            "selected_generation:",
            "selected_target:",
            "model_mutation_generation:",
        ] {
            assert!(!jobs.contains(retired_field));
        }
    }
}
