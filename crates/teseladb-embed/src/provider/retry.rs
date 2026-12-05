//! The wait before a new attempt (`contracts/provider.md`, «Reglas del cliente»): after a 429, a 5xx, a timeout or a
//! failed connection, from 200 ms, doubling with each failure in a row, up to 30 s; when the provider says how long
//! to wait (`Retry-After`), that wait, up to the same 30 s.

/// The first wait, in milliseconds.
pub const FIRST_WAIT_MS: u64 = 200;
/// The longest wait, in milliseconds.
pub const MAX_WAIT_MS: u64 = 30_000;

/// The failures in a row of a job and the wait they bring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Backoff {
    failures: u32,
}

impl Backoff {
    /// No failure yet.
    #[must_use]
    pub fn new() -> Backoff {
        Backoff::default()
    }

    /// Counts a failure and gives the wait before the next attempt, in milliseconds: the provider's when it gave one.
    pub fn next_wait(&mut self, provider_ms: Option<u64>) -> u64 {
        let _ = provider_ms;
        0
    }

    /// An answer came: the next failure waits the first wait again.
    pub fn reset(&mut self) {}

    /// The failures in a row.
    #[must_use]
    pub fn failures(&self) -> u32 {
        self.failures
    }
}

/// The wait of a `Retry-After` field in milliseconds: its whole seconds. A date, which would need the clock, is left
/// to the growing wait.
#[must_use]
pub fn retry_after_ms(value: &str) -> Option<u64> {
    let _ = value;
    None
}
