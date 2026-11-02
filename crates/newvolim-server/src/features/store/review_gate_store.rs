use crate::features::FeatureMutationError;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use newvolim_protocol::GateDefinition;

use crate::features::model::{EvaluatedGate, ReviewDisk};

type ReviewKey = (PathBuf, String);

/// Owns the mutable review cache and short-lived evaluated-gate authority.
///
/// FeatureStore remains the dataset composition root. Locking, revision replacement, token
/// lifetime, and invalidation live here so those invariants cannot drift between feature APIs.
#[derive(Clone, Default)]
pub(in crate::features) struct ReviewGateStore {
    reviews: Arc<Mutex<HashMap<ReviewKey, ReviewDisk>>>,
    gates: Arc<Mutex<HashMap<String, EvaluatedGate>>>,
}

impl ReviewGateStore {
    pub(in crate::features) fn clear_gate_tokens(&self) -> Result<(), String> {
        self.gates
            .lock()
            .map_err(|_| "gate token lock was poisoned")?
            .clear();
        Ok(())
    }

    pub(in crate::features) fn retain_gate_tokens_for_roots(
        &self,
        roots: &std::collections::HashSet<PathBuf>,
    ) -> Result<(), String> {
        self.gates
            .lock()
            .map_err(|_| "gate token lock was poisoned")?
            .retain(|_, gate| !roots.contains(&gate.dataset));
        Ok(())
    }

    pub(in crate::features) fn invalidate_dataset(&self, root: &Path) -> Result<(), String> {
        self.reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?
            .retain(|(dataset, _), _| dataset != root);
        self.gates
            .lock()
            .map_err(|_| "gate token lock was poisoned")?
            .retain(|_, gate| gate.dataset != root);
        Ok(())
    }

    pub(in crate::features) fn review_or_load<F>(
        &self,
        root: &Path,
        name: &str,
        load: F,
    ) -> Result<ReviewDisk, String>
    where
        F: FnOnce() -> Result<ReviewDisk, String>,
    {
        let key = (root.to_owned(), name.to_owned());
        if let Some(review) = self
            .reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?
            .get(&key)
            .cloned()
        {
            return Ok(review);
        }
        let review = load()?;
        self.replace_review(key, review.clone())?;
        Ok(review)
    }

    pub(in crate::features) fn replace_review(
        &self,
        key: ReviewKey,
        review: ReviewDisk,
    ) -> Result<(), String> {
        self.reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?
            .insert(key, review);
        Ok(())
    }

    pub(in crate::features) fn update_review<M, P>(
        &self,
        key: ReviewKey,
        latest: ReviewDisk,
        expected_revision: u64,
        mutate: M,
        persist: P,
    ) -> Result<ReviewDisk, FeatureMutationError>
    where
        M: FnOnce(&mut ReviewDisk) -> Result<(), String>,
        P: FnOnce(&ReviewDisk) -> Result<(), String>,
    {
        let mut reviews = self
            .reviews
            .lock()
            .map_err(|_| "review lock was poisoned")?;
        reviews.insert(key.clone(), latest);
        let current = reviews.get_mut(&key).expect("review was inserted");
        if current.revision != expected_revision {
            return Err(FeatureMutationError::conflict(format!(
                "review revision conflict: expected {expected_revision}, current {}",
                current.revision
            )));
        }
        let mut next = current.clone();
        mutate(&mut next).map_err(FeatureMutationError::invalid)?;
        persist(&next).map_err(FeatureMutationError::invalid)?;
        *current = next.clone();
        Ok(next)
    }

    pub(in crate::features) fn issue_gate(
        &self,
        dataset: &Path,
        result: &str,
        review_revision: u64,
        gate: GateDefinition,
    ) -> Result<(String, u64), String> {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos();
        let token = format!("{:x}-{:x}", std::process::id(), nonce);
        let expires_in_seconds = 120;
        let evaluated = EvaluatedGate {
            dataset: dataset.to_owned(),
            result: result.to_owned(),
            review_revision,
            gate,
            expires: Instant::now() + Duration::from_secs(expires_in_seconds),
        };
        let mut gates = self
            .gates
            .lock()
            .map_err(|_| "gate token lock was poisoned")?;
        gates.retain(|_, gate| gate.expires > Instant::now());
        gates.insert(token.clone(), evaluated);
        Ok((token, expires_in_seconds))
    }

    pub(in crate::features) fn resolve_gate(
        &self,
        token: &str,
        dataset: &Path,
        result: &str,
        expected_revision: u64,
    ) -> Result<GateDefinition, FeatureMutationError> {
        let evaluated = self
            .gates
            .lock()
            .map_err(|_| "gate token lock was poisoned")?
            .get(token)
            .cloned()
            .ok_or_else(|| FeatureMutationError::conflict("gate token is unknown or expired"))?;
        if evaluated.expires <= Instant::now() {
            return Err(FeatureMutationError::conflict(
                "gate token is unknown or expired",
            ));
        }
        if evaluated.dataset != dataset || evaluated.result != result {
            return Err(FeatureMutationError::invalid(
                "gate token belongs to another segmentation result",
            ));
        }
        if evaluated.review_revision != expected_revision {
            return Err(FeatureMutationError::conflict(
                "gate token is stale; evaluate the gate again",
            ));
        }
        Ok(evaluated.gate)
    }
}
