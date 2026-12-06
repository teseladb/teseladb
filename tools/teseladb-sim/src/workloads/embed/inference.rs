//! The simulated inference threads of level 2 (026 T330, FR-082, FR-069): deterministic, drawn
//! from the world's generator. Each node runs at most [`InferenceFaults::threads`] jobs at once;
//! a job ends after a delay of its own (so jobs end out of order), and fails whole now and then
//! (its thread was lost, its deadline passed or its node went down): its texts wait for a later
//! job. A text the model itself fails (a value that is not a finite number) is tried
//! [`ENCODER_TRIES`] times by the leader, as the server's does, and then gets «no vector».
//!
//! The results of a job are the code's encoder's ([`super::graph::Models`]), computed when it is
//! sent: the delay is only when they come back.

use std::collections::BTreeMap;

use teseladb_embed::encoder::input::Role;
use teseladb_hlc::Hlc;
use teseladb_types::{GroupId, Nanos, Rng};

use super::graph::{Models, TextResult};
use crate::faults::InferenceFaults;

/// Times the leader asks the encoder for a version whose text the model fails, before «no vector»
/// (the server's embedding leader).
pub(crate) const ENCODER_TRIES: u32 = 2;

/// A version of a document of an index on a range.
pub(crate) type VersionKey = (GroupId, u64, Vec<u8>, Hlc);

/// What a job is for.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum JobKey {
    /// The versions of an index of a range the embedding leader asked for.
    Embed(GroupId, u64),
    /// The pairs of a searcher's `$rerank`.
    Rerank(u32),
}

/// A job in flight: the node it runs on, when it ends, whether it fails and its results.
#[derive(Clone, Debug)]
struct Job {
    node: u32,
    at: Nanos,
    failed: bool,
    /// The results of each version, or of the pairs of a rerank under one empty key.
    results: Vec<(Option<VersionKey>, Vec<TextResult>)>,
}

/// What a searcher gets for its `$rerank` when it polls.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RerankPoll {
    /// Nothing yet.
    Wait,
    /// One score per text, in their order.
    Scores(Vec<TextResult>),
}

/// What the threads did, for the run's report and tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    pub jobs: u64,
    pub failed: u64,
    /// Jobs that waited because every thread of their node was busy.
    pub busy: u64,
    /// Texts the model failed.
    pub text_failures: u64,
}

/// The inference threads of the cluster and the jobs on them.
#[derive(Debug)]
pub(crate) struct Inference {
    faults: InferenceFaults,
    jobs: BTreeMap<JobKey, Job>,
    /// The results of the versions whose job ended.
    ready: BTreeMap<VersionKey, Vec<TextResult>>,
    /// How many times the model failed a text of each version.
    failures: BTreeMap<VersionKey, u32>,
    pub(crate) tally: Tally,
}

impl Inference {
    /// Threads that fail as `faults` says.
    pub(crate) fn new(faults: InferenceFaults) -> Inference {
        Inference {
            faults,
            jobs: BTreeMap::new(),
            ready: BTreeMap::new(),
            failures: BTreeMap::new(),
            tally: Tally::default(),
        }
    }

    /// The jobs that ended by `now`: the results of those that did not fail wait for the leader.
    pub(crate) fn collect(&mut self, now: Nanos) {
        let ended: Vec<JobKey> = self
            .jobs
            .iter()
            .filter(|(k, j)| matches!(k, JobKey::Embed(..)) && j.at <= now)
            .map(|(k, _)| k.clone())
            .collect();
        for k in ended {
            let job = self.jobs.remove(&k).expect("found above");
            if job.failed {
                self.tally.failed += 1;
                continue;
            }
            for (key, results) in job.results {
                if let Some(key) = key {
                    self.ready.insert(key, results);
                }
            }
        }
    }

    /// Whether a job in flight embeds `key`.
    pub(crate) fn in_flight(&self, key: &VersionKey) -> bool {
        self.jobs.values().any(|j| j.results.iter().any(|(k, _)| k.as_ref() == Some(key)))
    }

    /// The results of `key`'s texts, once its job ended.
    pub(crate) fn take(&mut self, key: &VersionKey) -> Option<Vec<TextResult>> {
        self.ready.remove(key)
    }

    /// The model failed a text of `key` once more: whether it tried [`ENCODER_TRIES`] times.
    pub(crate) fn text_failed(&mut self, key: &VersionKey) -> bool {
        self.tally.text_failures += 1;
        let n = self.failures.entry(key.clone()).or_insert(0);
        *n += 1;
        *n >= ENCODER_TRIES
    }

    /// Whether every thread of `node` runs a job.
    fn busy(&self, node: u32) -> bool {
        self.jobs.values().filter(|j| j.node == node).count() as u64
            >= u64::from(self.faults.threads)
    }

    /// The job's end and whether it fails, drawn at `now`.
    fn draw(&mut self, now: Nanos, rng: &mut Rng) -> (Nanos, bool) {
        self.tally.jobs += 1;
        let at = now + crate::net::provider_delay(rng, self.faults.max_delay_ms);
        (at, rng.chance(self.faults.failed))
    }

    /// Sends the texts of `versions` of index `index` of range `g` as one job on `node` at `now`,
    /// unless a job of that index and range is in flight or every thread of `node` is busy.
    pub(crate) fn submit(
        &mut self,
        node: u32,
        (g, index): (GroupId, u64),
        versions: Vec<(VersionKey, Vec<String>)>,
        now: Nanos,
        rng: &mut Rng,
    ) {
        let key = JobKey::Embed(g, index);
        if versions.is_empty() || self.jobs.contains_key(&key) {
            return;
        }
        if self.busy(node) {
            self.tally.busy += 1;
            return;
        }
        let texts: Vec<&str> =
            versions.iter().flat_map(|(_, t)| t.iter().map(String::as_str)).collect();
        let mut all = match index {
            super::SPARSE_INDEX => Models::get().expand(&texts),
            _ => Models::get().embed(&texts, Role::Document),
        }
        .into_iter();
        let results = versions
            .iter()
            .map(|(k, t)| (Some(k.clone()), all.by_ref().take(t.len()).collect()))
            .collect();
        let (at, failed) = self.draw(now, rng);
        self.jobs.insert(key, Job { node, at, failed, results });
    }

    /// The poll of searcher `client`'s `$rerank` of `texts` against `query` on `node` at `now`: it
    /// takes the scores of a job that ended, sends the job again if it failed or none is in
    /// flight, and waits otherwise.
    pub(crate) fn poll_rerank(
        &mut self,
        (client, node): (u32, u32),
        query: &str,
        texts: &[&str],
        now: Nanos,
        rng: &mut Rng,
    ) -> RerankPoll {
        let key = JobKey::Rerank(client);
        if let Some(job) = self.jobs.get(&key) {
            if now < job.at {
                return RerankPoll::Wait;
            }
            let job = self.jobs.remove(&key).expect("found above");
            if !job.failed {
                let scores = job.results.into_iter().flat_map(|(_, r)| r).collect();
                return RerankPoll::Scores(scores);
            }
            self.tally.failed += 1;
        }
        if self.busy(node) {
            self.tally.busy += 1;
            return RerankPoll::Wait;
        }
        let results = vec![(None, Models::get().score(query, texts))];
        let (at, failed) = self.draw(now, rng);
        self.jobs.insert(key, Job { node, at, failed, results });
        RerankPoll::Wait
    }

    /// Searcher `client` ended its search: its job, if any, goes.
    pub(crate) fn drop_rerank(&mut self, client: u32) {
        self.jobs.remove(&JobKey::Rerank(client));
    }

    /// The leader lost its leadership of `g`: what it had in flight or ready there goes, and its
    /// count of failures with it.
    pub(crate) fn forget(&mut self, g: GroupId) {
        self.jobs.retain(|k, _| !matches!(k, JobKey::Embed(r, _) if *r == g));
        self.ready.retain(|(r, ..), _| *r != g);
        self.failures.retain(|(r, ..), _| *r != g);
    }

    /// `node` went down: its jobs fail.
    pub(crate) fn crash(&mut self, node: u32) {
        for job in self.jobs.values_mut().filter(|j| j.node == node) {
            job.failed = true;
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn at(p: u64) -> Hlc {
        Hlc { physical: p, logical: 0 }
    }

    fn key(doc: u8, v: u64) -> VersionKey {
        (GroupId(1), 4, vec![doc], at(v))
    }

    #[test]
    fn a_job_answers_after_its_delay_and_a_busy_node_takes_no_more() {
        let faults = InferenceFaults { threads: 1, max_delay_ms: 100, failed: 0.0 };
        let mut inf = Inference::new(faults);
        let mut rng = Rng::new(7);
        let texts = vec![("w1 rio".to_owned()), ("w1 lago".to_owned())];
        inf.submit(0, (GroupId(1), 4), vec![(key(1, 5), texts)], Nanos::ZERO, &mut rng);
        assert!(inf.in_flight(&key(1, 5)));
        // The only thread of node 0 is busy.
        let other = vec![(key(2, 6), vec!["w2".to_owned()])];
        inf.submit(0, (GroupId(2), 4), other.clone(), Nanos::ZERO, &mut rng);
        assert_eq!(inf.tally.busy, 1);
        assert!(!inf.in_flight(&key(2, 6)));
        inf.collect(Nanos::from_millis(100));
        let got = inf.take(&key(1, 5)).expect("the job ended");
        assert_eq!(got.len(), 2);
        assert!(!inf.in_flight(&key(1, 5)));
        inf.submit(0, (GroupId(2), 4), other, Nanos::from_millis(100), &mut rng);
        assert!(inf.in_flight(&key(2, 6)));
    }

    #[test]
    fn a_failed_job_or_a_crashed_node_leaves_its_texts_for_later() {
        let faults = InferenceFaults { threads: 2, max_delay_ms: 10, failed: 1.0 };
        let mut inf = Inference::new(faults);
        let mut rng = Rng::new(3);
        let v = vec![(key(1, 5), vec!["w1 rio".to_owned()])];
        inf.submit(1, (GroupId(1), 4), v, Nanos::ZERO, &mut rng);
        inf.collect(Nanos::from_millis(10));
        assert_eq!((inf.take(&key(1, 5)), inf.tally.failed), (None, 1));
        let mut inf = Inference::new(InferenceFaults { failed: 0.0, ..faults });
        let v = vec![(key(1, 5), vec!["w1 rio".to_owned()])];
        inf.submit(1, (GroupId(1), 4), v, Nanos::ZERO, &mut rng);
        inf.crash(1);
        inf.collect(Nanos::from_millis(10));
        assert_eq!(inf.take(&key(1, 5)), None);
    }

    #[test]
    fn the_model_fails_a_text_twice_before_no_vector_and_a_new_leader_counts_again() {
        let mut inf = Inference::new(InferenceFaults::NONE);
        assert!(!inf.text_failed(&key(1, 5)));
        inf.forget(GroupId(1));
        assert!(!inf.text_failed(&key(1, 5)));
        assert!(inf.text_failed(&key(1, 5)));
    }

    #[test]
    fn a_rerank_answers_its_scores_and_goes_again_after_a_failure() {
        let mut inf = Inference::new(InferenceFaults { threads: 1, max_delay_ms: 10, failed: 1.0 });
        let mut rng = Rng::new(5);
        let texts = ["w1 rio", "w2 lago"];
        let poll = |inf: &mut Inference, ms, rng: &mut Rng| {
            inf.poll_rerank((9, 0), "rio", &texts, Nanos::from_millis(ms), rng)
        };
        assert_eq!(poll(&mut inf, 0, &mut rng), RerankPoll::Wait);
        assert_eq!(poll(&mut inf, 20, &mut rng), RerankPoll::Wait);
        assert_eq!(inf.tally.failed, 1);
        inf.faults.failed = 0.0;
        inf.drop_rerank(9);
        assert_eq!(poll(&mut inf, 20, &mut rng), RerankPoll::Wait);
        let RerankPoll::Scores(s) = poll(&mut inf, 40, &mut rng) else { panic!("no scores") };
        assert_eq!(s.len(), 2);
    }
}
