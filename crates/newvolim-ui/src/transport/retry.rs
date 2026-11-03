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

    pub(crate) fn retry_delay(&mut self, failure: FetchFailureKind) -> Option<u32> {
        if failure != FetchFailureKind::Retryable || self.attempts >= self.maximum_attempts {
            return None;
        }
        let exponent = 1_u32.checked_shl(self.attempts.min(8)).unwrap_or(256);
        let base = self.base_delay_ms.saturating_mul(exponent);
        let jitter_bound = self.base_delay_ms / 2 + 1;
        let jitter = self
            .jitter_seed
            .rotate_left(self.attempts)
            .wrapping_add(self.attempts.wrapping_mul(7))
            % jitter_bound;
        self.attempts += 1;
        Some(base.saturating_add(jitter))
    }

    pub(crate) const fn attempts(self) -> u32 {
        self.attempts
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
}
