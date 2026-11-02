//! Generation-keyed asynchronous resource lifecycle.

use std::{cell::Cell, rc::Rc};

/// Whether a transport error carries the server's stable renderer-admission refusal.
pub fn is_unrenderable_message(message: &str) -> bool {
    message.contains("Cannot render 3D:") || message.contains("Cannot render 2D:")
}

#[derive(Clone, Debug)]
pub struct CancellationToken(Rc<Cell<bool>>);

impl PartialEq for CancellationToken {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for CancellationToken {}

impl CancellationToken {
    pub fn cancelled(&self) -> bool {
        self.0.get()
    }

    pub fn check(&self) -> Result<(), String> {
        if self.cancelled() {
            Err("render request was superseded".into())
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Debug)]
pub struct CancellationSource(CancellationToken);

impl CancellationSource {
    pub fn new() -> Self {
        Self(CancellationToken(Rc::new(Cell::new(false))))
    }

    pub fn token(&self) -> CancellationToken {
        self.0.clone()
    }

    pub fn cancel(&self) {
        self.0 .0.set(true);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RequestToken(pub u64);

/// A request generation scoped to the connection that created it.
///
/// Comparing the pair as one value prevents a reconnect from admitting an old completion merely
/// because the per-operation counter happens to have the same value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ConnectionRequestGeneration {
    pub(crate) connection: u64,
    pub(crate) request: u64,
}

impl ConnectionRequestGeneration {
    pub(crate) const fn is_current(self, captured: Self) -> bool {
        self.connection == captured.connection && self.request == captured.request
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResourcePhase<K> {
    Idle,
    Requested {
        token: RequestToken,
        key: K,
        backend: &'static str,
    },
    Presenting {
        token: RequestToken,
        key: K,
    },
    Refining {
        token: RequestToken,
        key: K,
    },
    Failed {
        token: RequestToken,
        key: K,
        error: String,
    },
}

#[derive(Clone, Debug)]
pub struct ResourceLifecycle<K> {
    next: u64,
    phase: ResourcePhase<K>,
}

impl<K> Default for ResourceLifecycle<K> {
    fn default() -> Self {
        Self {
            next: 0,
            phase: ResourcePhase::Idle,
        }
    }
}

impl<K: Clone + Eq> ResourceLifecycle<K> {
    pub fn request(&mut self, key: K, backend: &'static str) -> RequestToken {
        self.next = self.next.wrapping_add(1).max(1);
        let token = RequestToken(self.next);
        self.phase = ResourcePhase::Requested {
            token,
            key,
            backend,
        };
        token
    }

    pub fn accepts(&self, token: RequestToken, key: &K) -> bool {
        match &self.phase {
            ResourcePhase::Requested {
                token: current,
                key: current_key,
                ..
            }
            | ResourcePhase::Presenting {
                token: current,
                key: current_key,
            }
            | ResourcePhase::Refining {
                token: current,
                key: current_key,
            } => *current == token && current_key == key,
            ResourcePhase::Idle | ResourcePhase::Failed { .. } => false,
        }
    }

    pub fn presenting(&mut self, token: RequestToken, key: &K) -> bool {
        if !self.accepts(token, key) {
            return false;
        }
        self.phase = ResourcePhase::Presenting {
            token,
            key: key.clone(),
        };
        true
    }

    pub fn refining(&mut self, token: RequestToken, key: &K) -> bool {
        if !self.accepts(token, key) {
            return false;
        }
        self.phase = ResourcePhase::Refining {
            token,
            key: key.clone(),
        };
        true
    }

    pub fn fail(&mut self, token: RequestToken, key: &K, error: String) -> bool {
        if !self.accepts(token, key) {
            return false;
        }
        self.phase = ResourcePhase::Failed {
            token,
            key: key.clone(),
            error,
        };
        true
    }

    pub fn reset(&mut self) {
        self.phase = ResourcePhase::Idle;
    }
    pub fn phase(&self) -> &ResourcePhase<K> {
        &self.phase
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_generation_or_semantic_key_cannot_present() {
        let mut lifecycle = ResourceLifecycle::default();
        let first = lifecycle.request("old", "webgl");
        let current = lifecycle.request("new", "webgl");
        assert!(!lifecycle.presenting(first, &"old"));
        assert!(!lifecycle.presenting(current, &"old"));
        assert!(lifecycle.presenting(current, &"new"));
        assert!(matches!(
            lifecycle.phase(),
            ResourcePhase::Presenting { key: "new", .. }
        ));

        let same_key_old_generation = lifecycle.request("same", "server");
        let same_key_current_generation = lifecycle.request("same", "server");
        assert!(!lifecycle.presenting(same_key_old_generation, &"same"));
        assert!(lifecycle.presenting(same_key_current_generation, &"same"));
    }

    #[test]
    fn failure_is_terminal_until_a_new_request() {
        let mut lifecycle = ResourceLifecycle::default();
        let failed = lifecycle.request("same", "server");
        assert!(lifecycle.fail(failed, &"same", "broken".into()));
        assert!(!lifecycle.accepts(failed, &"same"));
        assert!(!lifecycle.presenting(failed, &"same"));
        assert!(!lifecycle.refining(failed, &"same"));

        let retry = lifecycle.request("same", "server");
        assert!(lifecycle.presenting(retry, &"same"));
    }

    #[test]
    fn cancellation_token_is_shared_and_monotonic() {
        let source = CancellationSource::new();
        let token = source.token();
        assert!(token.check().is_ok());
        source.cancel();
        assert!(token.cancelled());
        assert!(token.check().is_err());
    }

    #[test]
    fn connection_scoped_generation_rejects_stale_completion_headlessly() {
        let current = ConnectionRequestGeneration {
            connection: 5,
            request: 12,
        };
        assert!(current.is_current(current));
        assert!(!current.is_current(ConnectionRequestGeneration {
            connection: 5,
            request: 11,
        }));
        assert!(!current.is_current(ConnectionRequestGeneration {
            connection: 4,
            request: 12,
        }));
    }
}
