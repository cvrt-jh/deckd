//! Reconnect pacing and the WebSocket redirect guard (threat model A1).

use std::time::Duration;

/// First reconnect delay.
pub const BACKOFF_FIRST: Duration = Duration::from_secs(1);
/// Longest reconnect delay.
pub const BACKOFF_MAX: Duration = Duration::from_secs(60);

/// Reconnect delays 1, 2, 4, 8, 16, 32, 60, 60 ... s; [`Backoff::reset`]
/// after a connection succeeded starts over at 1 s.
#[derive(Debug, Clone)]
pub struct Backoff {
    next: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new()
    }
}

impl Backoff {
    /// A backoff whose first delay is [`BACKOFF_FIRST`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            next: BACKOFF_FIRST,
        }
    }

    /// The delay to wait now; doubles the following one up to
    /// [`BACKOFF_MAX`].
    pub fn next_delay(&mut self) -> Duration {
        let now = self.next;
        self.next = now.saturating_mul(2).min(BACKOFF_MAX);
        now
    }

    /// Start over at [`BACKOFF_FIRST`].
    pub fn reset(&mut self) {
        self.next = BACKOFF_FIRST;
    }
}

/// Decides whether the HA token may go out on a WebSocket connection.
///
/// ESP-IDF's WebSocket client (`esp_websocket_client` 1.8 on ESP-IDF 5.5.1
/// and later) follows a 3xx answer to the upgrade request on its own and
/// has no setting to turn that off. Each connect attempt, including the one
/// to a redirect target, is announced by a `BEFORE_CONNECT` event. The
/// firmware creates one client per session with auto-reconnect disabled, so
/// a second attempt can only be a redirect: from then on the token is never
/// sent on that client.
#[derive(Debug, Default, Clone)]
pub struct ConnectGuard {
    attempts: u32,
}

impl ConnectGuard {
    /// A guard for a fresh client.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a `BEFORE_CONNECT` event. Returns `false` once the client
    /// makes a second attempt (a redirect).
    pub fn before_connect(&mut self) -> bool {
        self.attempts = self.attempts.saturating_add(1);
        self.token_allowed()
    }

    /// Whether the token may be sent: exactly one connect attempt so far.
    #[must_use]
    pub fn token_allowed(&self) -> bool {
        self.attempts == 1
    }
}
