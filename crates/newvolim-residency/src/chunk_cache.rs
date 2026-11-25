use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};

use futures::channel::oneshot;
use newvolim_cache::{BoundedCachePolicy, ClaimGuard, FetchFailure, FetchOutcome, PolicyClaim};
use newvolim_protocol::SourceIdentity;

use super::ChunkRequest;

/// Complete immutable identity of one decoded source chunk. Display recipes are intentionally
/// absent: LUT edits must reuse the same source values.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ChunkKey {
    pub source: SourceIdentity,
    pub level: u32,
    pub source_index: u32,
    pub scalar_encoding: u32,
    pub chunk_index: u32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ChunkCacheTelemetry {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub entries: usize,
    pub bytes: usize,
    pub pinned_bytes: usize,
    pub in_flight: usize,
}

/// Budget weight (in words) charged for a chunk whose words are all one value. Such chunks share
/// one allocation per (length, value), so each entry costs little more than its key. Sparse
/// layouts are mostly fill: a whole-organ view of 41 instances requested ~4,300 level-0 chunks,
/// ~98 % of them zero, which as separate 2 MiB copies evicted each other from the 256 MiB cache
/// and were fetched again on every pass.
const UNIFORM_CHUNK_WEIGHT: usize = 64;

/// One shared allocation per uniform chunk shape and value, while any entry still uses it.
#[derive(Debug, Default)]
struct UniformChunks {
    shared: HashMap<(usize, u32), Weak<[u32]>>,
}

impl UniformChunks {
    /// The words to retain and their budget weight. Uniform chunks are deduplicated.
    fn admit(&mut self, words: Vec<u32>) -> (Arc<[u32]>, usize) {
        let Some(&first) = words.first() else {
            return (words.into(), 0);
        };
        if words.len() <= UNIFORM_CHUNK_WEIGHT || words.iter().any(|&word| word != first) {
            let weight = words.len();
            return (words.into(), weight);
        }
        let key = (words.len(), first);
        if let Some(shared) = self.shared.get(&key).and_then(Weak::upgrade) {
            return (shared, UNIFORM_CHUNK_WEIGHT);
        }
        if self.shared.len() >= 1024 {
            self.shared.retain(|_, shared| shared.strong_count() > 0);
        }
        let shared: Arc<[u32]> = words.into();
        self.shared.insert(key, Arc::downgrade(&shared));
        (shared, UNIFORM_CHUNK_WEIGHT)
    }
}

#[derive(Debug)]
struct ChunkCacheInner {
    words: HashMap<ChunkKey, Arc<[u32]>>,
    uniform: UniformChunks,
    policy: BoundedCachePolicy<ChunkKey>,
    waiters: HashMap<ChunkKey, Vec<oneshot::Sender<FetchOutcome>>>,
    terminal_outcomes: HashMap<ChunkKey, FetchOutcome>,
    hits: u64,
    misses: u64,
}

impl Default for ChunkCacheInner {
    fn default() -> Self {
        Self {
            words: HashMap::new(),
            uniform: UniformChunks::default(),
            policy: BoundedCachePolicy::new(0),
            waiters: HashMap::new(),
            terminal_outcomes: HashMap::new(),
            hits: 0,
            misses: 0,
        }
    }
}

/// Decoded words shared by every pane and browser 3D frame. Cloning the handle does not clone
/// chunk memory. Access refreshes true LRU order; visible callers may pin keys across redraws.
#[derive(Clone, Debug, Default)]
pub struct ChunkCache {
    inner: Arc<Mutex<ChunkCacheInner>>,
}

pub struct ChunkFetchClaim {
    cache: ChunkCache,
    policy_claim: PolicyClaim<ChunkKey>,
    guard: ClaimGuard<ChunkKey, Box<dyn FnOnce(ChunkKey) + Send>>,
}

impl ChunkFetchClaim {
    pub fn complete(self, words: Vec<u32>) {
        let key = self.guard.finish();
        self.cache.complete_claimed(self.policy_claim, key, words);
    }

    pub fn fail(self, failure: FetchFailure) {
        let key = self.guard.finish();
        self.cache.fail_claimed(self.policy_claim, key, failure);
    }
}

impl ChunkCache {
    pub fn new(budget_words: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ChunkCacheInner {
                policy: BoundedCachePolicy::new(budget_words),
                ..ChunkCacheInner::default()
            })),
        }
    }

    pub fn key(request: &ChunkRequest) -> ChunkKey {
        ChunkKey {
            source: request.source.clone(),
            level: request.level,
            source_index: request.source_index,
            scalar_encoding: request.scalar_encoding,
            chunk_index: request.chunk_index,
        }
    }

    pub fn contains(&self, request: &ChunkRequest) -> bool {
        let key = Self::key(request);
        let mut inner = self.inner.lock().expect("chunk cache lock poisoned");
        if inner.words.contains_key(&key) {
            inner.policy.touch(&key);
            inner.hits = inner.hits.saturating_add(1);
            true
        } else {
            inner.misses = inner.misses.saturating_add(1);
            false
        }
    }

    pub fn get(&self, request: &ChunkRequest) -> Option<Arc<[u32]>> {
        let key = Self::key(request);
        let mut inner = self.inner.lock().expect("chunk cache lock poisoned");
        let result = inner.words.get(&key).cloned();
        if result.is_some() {
            inner.policy.touch(&key);
            inner.hits = inner.hits.saturating_add(1);
        } else {
            inner.misses = inner.misses.saturating_add(1);
        }
        result
    }

    /// Insert one chunk, evicting the oldest until the hard budget holds. A chunk larger than the
    /// complete cache budget is not retained; a caller that needs transient use must keep its own
    /// shared copy rather than turning the cache into unbounded shared state.
    pub fn preload(&self, request: &ChunkRequest, words: Vec<u32>) {
        let key = Self::key(request);
        let mut inner = self.inner.lock().expect("chunk cache lock poisoned");
        inner.terminal_outcomes.remove(&key);
        let (words, weight) = inner.uniform.admit(words);
        let evicted = inner.policy.preload(key.clone(), weight);
        inner.words.insert(key, words);
        for evicted in evicted {
            inner.words.remove(&evicted);
        }
    }

    fn complete_claimed(
        &self,
        policy_claim: PolicyClaim<ChunkKey>,
        key: ChunkKey,
        words: Vec<u32>,
    ) {
        let mut inner = self.inner.lock().expect("chunk cache lock poisoned");
        let (words, weight) = inner.uniform.admit(words);
        debug_assert_eq!(policy_claim.key(), &key);
        let evicted = inner.policy.complete(policy_claim, weight);
        let admitted = inner.policy.contains(&key);
        if admitted {
            inner.words.insert(key.clone(), words);
        }
        for evicted in evicted {
            inner.words.remove(&evicted);
        }
        let outcome = if admitted {
            FetchOutcome::Ready
        } else {
            FetchOutcome::Failed(FetchFailure::not_admitted(
                "fetched chunk exceeds the shared cache admission budget",
            ))
        };
        notify_chunk_waiters(&mut inner, &key, outcome);
    }

    fn fail_claimed(
        &self,
        policy_claim: PolicyClaim<ChunkKey>,
        key: ChunkKey,
        failure: FetchFailure,
    ) {
        let mut inner = self.inner.lock().expect("chunk cache lock poisoned");
        debug_assert_eq!(policy_claim.key(), &key);
        inner.policy.abandon(&key);
        notify_chunk_waiters(&mut inner, &key, FetchOutcome::Failed(failure));
    }

    /// Atomically claim responsibility for fetching a missing key. Exactly one concurrent pane
    /// receives the claim; other panes wait for that owner to insert, abandon, or complete a
    /// value which the hard cache budget declines to admit.
    pub fn claim_fetch(&self, request: &ChunkRequest) -> Option<ChunkFetchClaim> {
        let key = Self::key(request);
        let mut inner = self.inner.lock().expect("chunk cache lock poisoned");
        let policy_claim = inner.policy.claim(key.clone())?;
        inner.terminal_outcomes.remove(&key);
        drop(inner);
        let abandoned_cache = self.clone();
        Some(ChunkFetchClaim {
            cache: self.clone(),
            policy_claim,
            guard: ClaimGuard::new(
                key,
                Box::new(move |key| {
                    let mut inner = abandoned_cache
                        .inner
                        .lock()
                        .expect("chunk cache lock poisoned");
                    inner.policy.abandon(&key);
                    notify_chunk_waiters(
                        &mut inner,
                        &key,
                        FetchOutcome::Failed(FetchFailure::cancelled(
                            "shared chunk fetch owner was cancelled",
                        )),
                    );
                }),
            ),
        })
    }

    pub fn is_in_flight(&self, request: &ChunkRequest) -> bool {
        self.inner
            .lock()
            .expect("chunk cache lock poisoned")
            .policy
            .is_in_flight(&Self::key(request))
    }

    /// Wait for the owner of this exact immutable chunk fetch. This is notification-driven so
    /// hidden panes do not wake the browser every 10 ms while another pane owns the request. The
    /// typed outcome preserves whether a missing value is retryable, permanent, cancelled, or was
    /// rejected by admission policy.
    pub async fn wait_fetch(&self, request: &ChunkRequest) -> FetchOutcome {
        let key = Self::key(request);
        let receiver = {
            let mut inner = self.inner.lock().expect("chunk cache lock poisoned");
            if inner.words.contains_key(&key) {
                return FetchOutcome::Ready;
            }
            if !inner.policy.is_in_flight(&key) {
                return inner
                    .terminal_outcomes
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| {
                        FetchOutcome::Failed(FetchFailure::cancelled(
                            "shared chunk fetch has no active owner",
                        ))
                    });
            }
            let (sender, receiver) = oneshot::channel();
            inner.waiters.entry(key).or_default().push(sender);
            receiver
        };
        receiver.await.unwrap_or_else(|_| {
            FetchOutcome::Failed(FetchFailure::cancelled(
                "shared chunk fetch owner disappeared before publishing an outcome",
            ))
        })
    }

    pub fn pin(&self, request: &ChunkRequest) {
        let mut inner = self.inner.lock().expect("chunk cache lock poisoned");
        inner.policy.pin(Self::key(request));
    }

    pub fn unpin(&self, request: &ChunkRequest) {
        let mut inner = self.inner.lock().expect("chunk cache lock poisoned");
        let key = Self::key(request);
        let evicted = inner.policy.unpin(&key);
        for evicted in evicted {
            inner.words.remove(&evicted);
        }
    }

    pub fn telemetry(&self) -> ChunkCacheTelemetry {
        let inner = self.inner.lock().expect("chunk cache lock poisoned");
        ChunkCacheTelemetry {
            hits: inner.hits,
            misses: inner.misses,
            evictions: inner.policy.metrics().evictions,
            entries: inner.words.len(),
            bytes: inner.policy.metrics().weight * 4,
            pinned_bytes: inner
                .words
                .iter()
                .filter(|(key, _)| inner.policy.is_pinned(key))
                .map(|(_, words)| words)
                .map(|words| words.len() * 4)
                .sum(),
            in_flight: inner.policy.metrics().in_flight,
        }
    }

    pub fn total_words(&self) -> usize {
        self.inner
            .lock()
            .expect("chunk cache lock poisoned")
            .policy
            .metrics()
            .weight
    }

    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .expect("chunk cache lock poisoned")
            .words
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn notify_chunk_waiters(inner: &mut ChunkCacheInner, key: &ChunkKey, outcome: FetchOutcome) {
    match &outcome {
        FetchOutcome::Ready => {
            inner.terminal_outcomes.remove(key);
        }
        FetchOutcome::Failed(_) => {
            if inner.terminal_outcomes.len() >= 4096 {
                if let Some(candidate) = inner.terminal_outcomes.keys().next().cloned() {
                    inner.terminal_outcomes.remove(&candidate);
                }
            }
            inner.terminal_outcomes.insert(key.clone(), outcome.clone());
        }
    }
    if let Some(waiters) = inner.waiters.remove(key) {
        for waiter in waiters {
            let _ = waiter.send(outcome.clone());
        }
    }
}
