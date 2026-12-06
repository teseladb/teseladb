//! The simulated embedding provider of level 3 (026 T200, FR-068, SC-011): deterministic, drawn
//! from the world's generator. A request for the passages of one version answers after a delay of
//! its own (so answers come out of order), or never (a drop the leader sends again after
//! [`REQUEST_TIMEOUT`]), or with 429 (the leader waits [`BACKOFF`]), or with vectors of another
//! dimension (the leader takes none and asks again). A text with [`REJECTED_PHRASE`] is rejected,
//! always: its version gets the order «no vector» with reason 1.

use std::collections::BTreeMap;

use teseladb_hlc::Hlc;
use teseladb_types::{GroupId, Nanos, Rng};

use crate::checkers::embed::Model;
use crate::faults::ProviderFaults;

/// The phrase whose texts the provider rejects: one text in a few holds it.
pub(crate) const REJECTED_PHRASE: &str = "desierto cueva";
/// A request without an answer after this long goes again.
pub(crate) const REQUEST_TIMEOUT: Nanos = Nanos::from_millis(1_500);
/// How long the leader waits after a 429.
pub(crate) const BACKOFF: Nanos = Nanos::from_millis(300);

/// A request: range, index, document and version.
pub(crate) type RequestKey = (GroupId, u64, Vec<u8>, Hlc);

/// What the provider answers.
#[derive(Clone, Debug, PartialEq)]
enum Answer {
    /// One vector per text.
    Vectors(Vec<Vec<f32>>),
    /// 429: too many requests.
    TooMany,
    /// A text it rejects.
    Rejected,
    /// No answer: the request was lost.
    Lost,
}

/// A request in flight: when it was sent, when its answer comes and what it is.
#[derive(Clone, Debug)]
struct InFlight {
    sent: Nanos,
    at: Nanos,
    answer: Answer,
}

/// What the leader gets for a version when it polls.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Poll {
    /// Nothing yet.
    Wait,
    /// One vector per passage, of the index's dimensions.
    Vectors(Vec<Vec<f32>>),
    /// The provider rejects a text of the version.
    Rejected,
}

/// What the provider answered, for the run's report and tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    pub requests: u64,
    pub lost: u64,
    pub too_many: u64,
    pub other_dims: u64,
    pub rejected: u64,
    /// Answers that came before the answer of a request sent earlier.
    pub out_of_order: u64,
}

/// The provider and the leader's requests to it.
#[derive(Debug)]
pub(crate) struct Provider {
    faults: ProviderFaults,
    inflight: BTreeMap<RequestKey, InFlight>,
    /// The leader waits until then after a 429.
    backoff_until: Nanos,
    /// When the last answer the leader took was sent.
    last_taken_sent: Option<Nanos>,
    pub(crate) tally: Tally,
}

impl Provider {
    /// A provider with `faults`.
    pub(crate) fn new(faults: ProviderFaults) -> Provider {
        Provider {
            faults,
            inflight: BTreeMap::new(),
            backoff_until: Nanos::ZERO,
            last_taken_sent: None,
            tally: Tally::default(),
        }
    }

    /// The leader's poll for `key`, whose passages have `texts`, with `model` (the provider's
    /// model, of the index's dimensions) at `now`: it takes an answer that came, sends the request
    /// if none is in flight, and waits otherwise.
    pub(crate) fn poll(
        &mut self,
        key: &RequestKey,
        texts: &[&str],
        model: &Model,
        now: Nanos,
        rng: &mut Rng,
    ) -> Poll {
        if let Some(f) = self.inflight.get(key).cloned() {
            if f.answer == Answer::Lost && now.saturating_since(f.sent) >= REQUEST_TIMEOUT {
                self.inflight.remove(key);
            } else if now < f.at || f.answer == Answer::Lost {
                return Poll::Wait;
            } else {
                self.inflight.remove(key);
                if self.last_taken_sent.is_some_and(|s| f.sent < s) {
                    self.tally.out_of_order += 1;
                }
                self.last_taken_sent = Some(f.sent);
                match f.answer {
                    // A text without a word of the model has no vector (empty); any other
                    // length than the index's dimensions is a wrong answer, asked again.
                    Answer::Vectors(v)
                        if v.iter().all(|x| x.is_empty() || x.len() == model.dims()) =>
                    {
                        return Poll::Vectors(v);
                    }
                    Answer::Vectors(_) => {}
                    Answer::TooMany => self.backoff_until = now + BACKOFF,
                    Answer::Rejected => return Poll::Rejected,
                    Answer::Lost => {}
                }
                return Poll::Wait;
            }
        }
        if now < self.backoff_until {
            return Poll::Wait;
        }
        let sent = InFlight { sent: now, ..self.answer(texts, model, now, rng) };
        self.inflight.insert(key.clone(), sent);
        Poll::Wait
    }

    /// The answer of a request sent at `now`.
    fn answer(&mut self, texts: &[&str], model: &Model, now: Nanos, rng: &mut Rng) -> InFlight {
        self.tally.requests += 1;
        let f = self.faults;
        let at = now + crate::net::provider_delay(rng, f.max_delay_ms);
        let answer = if rng.chance(f.lost) {
            self.tally.lost += 1;
            Answer::Lost
        } else if rng.chance(f.too_many) {
            self.tally.too_many += 1;
            Answer::TooMany
        } else if texts.iter().any(|t| model.rejects(t)) {
            self.tally.rejected += 1;
            Answer::Rejected
        } else {
            let mut vectors: Vec<Vec<f32>> =
                texts.iter().map(|t| model.oracle(t).unwrap_or_default()).collect();
            if rng.chance(f.other_dims) {
                self.tally.other_dims += 1;
                vectors.iter_mut().for_each(|v| v.push(0.0));
            }
            Answer::Vectors(vectors)
        };
        InFlight { sent: now, at, answer }
    }

    /// The leader lost its leadership of `g`: what it had in flight there goes.
    pub(crate) fn forget(&mut self, g: GroupId) {
        self.inflight.retain(|(r, ..), _| *r != g);
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
