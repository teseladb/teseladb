//! What the embedding leader of this node knows of each provider's index (026 FR-037, FR-069,
//! `contracts/embed-index.md`, «Estados»): its last error, since when an error of the whole index repeats, and the
//! versions the provider refused the text of. `$listSearchIndexes` reads it.
//!
//! A provider that is down (no answer, a 429 or a 5xx past the client's retries) leaves the index `READY` with its
//! lag rising. An error of the whole index that retrying does not mend (a key refused, a model the provider does not
//! have, an answer of another dimension) turns it `FAILED` once it repeats for the node's `--embed-provider-fail-after`
//! with no answer between. A text the provider refuses leaves its version without a vector and counts in
//! `failedDocuments`; the index stays `READY`. `lastError` keeps the status code and at most 256 bytes of the
//! provider's message, which the client already cut: never the request, its headers or a key.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

/// Most bytes of the provider's message a `lastError` keeps.
pub const MAX_ERROR_BYTES: usize = 256;

/// The kind of an error of the whole index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// The provider did not answer in time, or answered a 429 or a 5xx: retrying may mend it.
    Down,
    /// An error retrying does not mend.
    Lasting,
}

/// What the node knows of one index's provider.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Health {
    /// The last error, as `lastError` shows it.
    pub last_error: Option<String>,
    /// Since when, in milliseconds of the node's clock, an error that retrying does not mend repeats with no
    /// answer between.
    pub lasting_since_ms: Option<u64>,
    /// Whether that error repeated for the whole `--embed-provider-fail-after`: the index is `FAILED`.
    pub failed: bool,
    /// Versions left without a vector because the provider refused their text (`failedDocuments`).
    pub documents_failed: u64,
}

impl Health {
    /// Notes an error of the whole index at `now_ms`, with the node's `fail_after_ms`.
    pub fn index_error(&mut self, kind: ErrorKind, message: &str, now_ms: u64, fail_after_ms: u64) {
        self.last_error = Some(cut(message));
        if kind == ErrorKind::Down {
            return;
        }
        let since = *self.lasting_since_ms.get_or_insert(now_ms);
        if now_ms.saturating_sub(since) >= fail_after_ms {
            self.failed = true;
        }
    }

    /// Notes an answer of the provider: an error of the whole index no longer repeats.
    pub fn answered(&mut self) {
        self.lasting_since_ms = None;
        self.failed = false;
    }

    /// Notes `versions` whose text the provider refused, the last with `why`.
    pub fn refused(&mut self, versions: u64, why: &str) {
        if versions == 0 {
            return;
        }
        self.documents_failed = self.documents_failed.saturating_add(versions);
        self.last_error = Some(cut(why));
    }
}

/// `message` cut to [`MAX_ERROR_BYTES`] at a character's end.
fn cut(message: &str) -> String {
    let mut end = message.len().min(MAX_ERROR_BYTES);
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    message[..end].to_owned()
}

/// The health of each index of this process's node, by its identifier in the catalog.
static HEALTH: Mutex<BTreeMap<[u8; 12], Health>> = Mutex::new(BTreeMap::new());

/// Changes the health of index `id` with `f`.
pub fn update(id: [u8; 12], f: impl FnOnce(&mut Health)) {
    let mut all = HEALTH.lock().unwrap_or_else(PoisonError::into_inner);
    f(all.entry(id).or_default());
}

/// The health of index `id`; `None` for one the leader never asked a provider for.
#[must_use]
pub fn of(id: &[u8; 12]) -> Option<Health> {
    HEALTH.lock().unwrap_or_else(PoisonError::into_inner).get(id).cloned()
}

/// Forgets index `id` (dropped).
pub fn forget(id: &[u8; 12]) {
    HEALTH.lock().unwrap_or_else(PoisonError::into_inner).remove(id);
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    const FAIL_AFTER: u64 = 1_000;

    #[test]
    fn a_provider_that_is_down_never_fails_the_index() {
        let mut h = Health::default();
        h.index_error(ErrorKind::Down, "503: unavailable", 0, FAIL_AFTER);
        h.index_error(ErrorKind::Down, "503: unavailable", 10 * FAIL_AFTER, FAIL_AFTER);
        assert!(!h.failed);
        assert_eq!(h.last_error.as_deref(), Some("503: unavailable"));
    }

    #[test]
    fn a_lasting_error_fails_the_index_once_it_repeats_for_the_whole_period() {
        let mut h = Health::default();
        h.index_error(ErrorKind::Lasting, "401: bad key", 100, FAIL_AFTER);
        h.index_error(ErrorKind::Lasting, "401: bad key", 100 + FAIL_AFTER - 1, FAIL_AFTER);
        assert!(!h.failed, "not yet the whole period");
        h.index_error(ErrorKind::Lasting, "401: bad key", 100 + FAIL_AFTER, FAIL_AFTER);
        assert!(h.failed);
    }

    #[test]
    fn an_answer_starts_the_period_again() {
        let mut h = Health::default();
        h.index_error(ErrorKind::Lasting, "404: no model", 0, FAIL_AFTER);
        h.answered();
        h.index_error(ErrorKind::Lasting, "404: no model", FAIL_AFTER, FAIL_AFTER);
        assert!(!h.failed);
        assert_eq!(h.lasting_since_ms, Some(FAIL_AFTER));
    }

    #[test]
    fn refused_texts_count_and_keep_their_reason() {
        let mut h = Health::default();
        h.refused(0, "nothing");
        assert_eq!(h, Health::default());
        h.refused(2, "400: a text holds bad");
        assert_eq!(h.documents_failed, 2);
        assert_eq!(h.last_error.as_deref(), Some("400: a text holds bad"));
        assert!(!h.failed);
    }

    #[test]
    fn the_last_error_keeps_at_most_256_bytes_whole_characters() {
        let mut h = Health::default();
        let long = format!("503: {}", "é".repeat(300));
        h.index_error(ErrorKind::Down, &long, 0, FAIL_AFTER);
        let kept = h.last_error.unwrap();
        assert!(
            kept.len() <= MAX_ERROR_BYTES && kept.len() >= MAX_ERROR_BYTES - 1,
            "{}",
            kept.len()
        );
        assert!(long.starts_with(&kept));
    }
}
