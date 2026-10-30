//! Generation-keyed asynchronous resource lifecycle.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RequestToken(pub u64);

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
            }
            | ResourcePhase::Failed {
                token: current,
                key: current_key,
                ..
            } => *current == token && current_key == key,
            ResourcePhase::Idle => false,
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
}
