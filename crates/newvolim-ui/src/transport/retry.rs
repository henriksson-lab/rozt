//! Pure transport failure classification and bounded retry policy.

use newvolim_cache::FetchFailureKind;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TransportFailureClass {
    Network,
    HttpStatus(u16),
    Contract,
    Decode,
}

impl TransportFailureClass {
    /// Decoding a successful response is deterministic.  If the server returned an explicitly
    /// transient status, however, failure to decode its optional problem body must not erase the
    /// status's retry semantics.
    pub(crate) const fn response_decode(status: u16) -> Self {
        let status_failure = Self::HttpStatus(status);
        match status_failure.fetch_failure_kind() {
            FetchFailureKind::Retryable => status_failure,
            _ => Self::Decode,
        }
    }

    /// The server refused work it is momentarily too busy for (source byte admission 429, a
    /// saturated read gate 503). The request itself is fine; it only has to wait its turn.
    pub(crate) const fn is_overload(self) -> bool {
        matches!(self, Self::HttpStatus(429 | 503))
    }

    pub(crate) const fn fetch_failure_kind(self) -> FetchFailureKind {
        match self {
            Self::Network => FetchFailureKind::Retryable,
            Self::HttpStatus(status) if matches!(status, 408 | 425 | 429 | 502 | 503 | 504) => {
                FetchFailureKind::Retryable
            }
            Self::HttpStatus(_) | Self::Contract | Self::Decode => FetchFailureKind::Permanent,
        }
    }
}

/// Bounded exponential backoff. A request-derived seed adds deterministic jitter so simultaneous
/// pane/source requests do not all retry on the same millisecond while native tests stay exact.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TransportRetryState {
    attempts: u32,
    maximum_attempts: u32,
    overload_attempts: u32,
    maximum_overload_attempts: u32,
    maximum_overload_delay_ms: u32,
    base_delay_ms: u32,
    jitter_seed: u32,
}

impl Default for TransportRetryState {
    fn default() -> Self {
        Self {
            attempts: 0,
            // Browser connection-pool recovery and brief server overload can outlive the old
            // sub-200 ms budget. Five retries retain a hard bound while spanning a useful
            // approximately three-second transient-failure window.
            maximum_attempts: 5,
            // Server overload (429/503) is not a failure of the request: on slow network storage
            // earlier requests may hold the server's byte admission for many seconds. Keep backing
            // off (capped at 2 s) for about two minutes before surfacing it; cancellation still
            // ends the loop at once.
            overload_attempts: 0,
            maximum_overload_attempts: 60,
            maximum_overload_delay_ms: 2_000,
            base_delay_ms: 100,
            jitter_seed: 0,
        }
    }
}

impl TransportRetryState {
    pub(crate) fn with_jitter_seed(jitter_seed: u32) -> Self {
        Self {
            jitter_seed,
            ..Self::default()
        }
    }

    /// Delay before retrying a failure of `class`, or `None` when it must surface. Overload
    /// statuses use their own long budget; other transient failures the short one.
    pub(crate) fn retry_delay_for(&mut self, class: TransportFailureClass) -> Option<u32> {
        if !class.is_overload() {
            return self.retry_delay(class.fetch_failure_kind());
        }
        if self.overload_attempts >= self.maximum_overload_attempts {
            return None;
        }
        let exponent = 1_u32
            .checked_shl(self.overload_attempts.min(8))
            .unwrap_or(256);
        let base = self
            .base_delay_ms
            .saturating_mul(exponent)
            .min(self.maximum_overload_delay_ms);
        let jitter = self.jitter(self.overload_attempts);
        self.overload_attempts += 1;
        Some(base.saturating_add(jitter))
    }

    fn jitter(&self, attempt: u32) -> u32 {
        let jitter_bound = self.base_delay_ms / 2 + 1;
        self.jitter_seed
            .rotate_left(attempt)
            .wrapping_add(attempt.wrapping_mul(7))
            % jitter_bound
    }

    pub(crate) fn retry_delay(&mut self, failure: FetchFailureKind) -> Option<u32> {
        if failure != FetchFailureKind::Retryable || self.attempts >= self.maximum_attempts {
            return None;
        }
        let exponent = 1_u32.checked_shl(self.attempts.min(8)).unwrap_or(256);
        let base = self.base_delay_ms.saturating_mul(exponent);
        let jitter = self.jitter(self.attempts);
        self.attempts += 1;
        Some(base.saturating_add(jitter))
    }

    /// Retries taken so far, overload and other transient failures together.
    pub(crate) const fn attempts(self) -> u32 {
        self.attempts + self.overload_attempts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_network_and_only_explicit_transient_statuses_for_retry() {
        assert_eq!(
            TransportFailureClass::Network.fetch_failure_kind(),
            FetchFailureKind::Retryable
        );
        for status in [408, 425, 429, 502, 503, 504] {
            assert_eq!(
                TransportFailureClass::HttpStatus(status).fetch_failure_kind(),
                FetchFailureKind::Retryable
            );
        }
        for status in [400, 401, 403, 404, 409, 422, 500] {
            assert_eq!(
                TransportFailureClass::HttpStatus(status).fetch_failure_kind(),
                FetchFailureKind::Permanent
            );
        }
        assert_eq!(
            TransportFailureClass::Contract.fetch_failure_kind(),
            FetchFailureKind::Permanent
        );
        assert_eq!(
            TransportFailureClass::Decode.fetch_failure_kind(),
            FetchFailureKind::Permanent
        );
        assert_eq!(
            TransportFailureClass::response_decode(503).fetch_failure_kind(),
            FetchFailureKind::Retryable
        );
        assert_eq!(
            TransportFailureClass::response_decode(200).fetch_failure_kind(),
            FetchFailureKind::Permanent
        );
    }

    #[test]
    fn retry_policy_is_bounded_exponential_jittered_and_typed() {
        let mut retry = TransportRetryState::with_jitter_seed(3);
        let first = retry.retry_delay(FetchFailureKind::Retryable).unwrap();
        let second = retry.retry_delay(FetchFailureKind::Retryable).unwrap();
        let third = retry.retry_delay(FetchFailureKind::Retryable).unwrap();
        let fourth = retry.retry_delay(FetchFailureKind::Retryable).unwrap();
        let fifth = retry.retry_delay(FetchFailureKind::Retryable).unwrap();
        assert!((100..=150).contains(&first));
        assert!((200..=250).contains(&second));
        assert!((400..=450).contains(&third));
        assert!((800..=850).contains(&fourth));
        assert!((1_600..=1_650).contains(&fifth));
        assert!((3_100..=3_350).contains(&(first + second + third + fourth + fifth)));
        assert!(retry.retry_delay(FetchFailureKind::Retryable).is_none());
        assert_eq!(retry.attempts(), 5);
        assert_eq!(
            TransportRetryState::default().retry_delay(FetchFailureKind::Permanent),
            None
        );
    }

    #[test]
    fn overload_statuses_back_off_for_minutes_not_seconds() {
        assert!(TransportFailureClass::HttpStatus(429).is_overload());
        assert!(TransportFailureClass::HttpStatus(503).is_overload());
        for class in [
            TransportFailureClass::Network,
            TransportFailureClass::HttpStatus(502),
            TransportFailureClass::HttpStatus(504),
            TransportFailureClass::HttpStatus(400),
        ] {
            assert!(!class.is_overload());
        }

        let mut retry = TransportRetryState::with_jitter_seed(17);
        let overload = TransportFailureClass::HttpStatus(429);
        let mut delays = Vec::new();
        while let Some(delay) = retry.retry_delay_for(overload) {
            delays.push(delay);
        }
        // Far beyond the five-retry, ~3 s budget that surfaced a busy server as an error.
        assert_eq!(delays.len(), 60);
        assert!(delays.iter().all(|&delay| (100..=2_050).contains(&delay)));
        assert!(delays.windows(2).take(4).all(|pair| pair[1] > pair[0]));
        let total: u32 = delays.iter().sum();
        assert!((100_000..=130_000).contains(&total), "{total} ms");
        assert_eq!(retry.attempts(), 60);

        // The overload budget is separate: other transient failures keep their short budget.
        let mut retry = TransportRetryState::with_jitter_seed(17);
        for _ in 0..10 {
            assert!(retry.retry_delay_for(overload).is_some());
        }
        for _ in 0..5 {
            assert!(retry
                .retry_delay_for(TransportFailureClass::Network)
                .is_some());
        }
        assert!(retry.retry_delay_for(TransportFailureClass::Network).is_none());
        assert!(retry.retry_delay_for(overload).is_some());
        assert!(retry
            .retry_delay_for(TransportFailureClass::HttpStatus(404))
            .is_none());
    }
}
