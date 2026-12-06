//! The simulated provider of level 3 (026 T200): each way it fails, and that the leader only ever
//! takes vectors of the index's dimensions.

use super::*;

const DIMS: usize = 6;

fn key(version: u64) -> RequestKey {
    (GroupId(1), 3, vec![1, 12], Hlc { physical: version, logical: 0 })
}

/// Polls `k` every 50 ms from `from` until it gives something other than `Wait`, at most 30 s.
fn settle(p: &mut Provider, k: &RequestKey, texts: &[&str], rng: &mut Rng, from: Nanos) -> Poll {
    let model = Model::behind_provider(1, DIMS, REJECTED_PHRASE);
    let mut now = from;
    for _ in 0..600 {
        match p.poll(k, texts, &model, now, rng) {
            Poll::Wait => now = now + Nanos::from_millis(50),
            other => return other,
        }
    }
    Poll::Wait
}

#[test]
fn a_provider_without_faults_answers_the_oracles_vectors() {
    let mut p = Provider::new(ProviderFaults::NONE);
    let mut rng = Rng::new(1);
    let model = Model::behind_provider(1, DIMS, REJECTED_PHRASE);
    let got = settle(&mut p, &key(1), &["rio lago", "w3"], &mut rng, Nanos::ZERO);
    let want = vec![model.oracle("rio lago").expect("a vector"), Vec::new()];
    assert_eq!(got, Poll::Vectors(want));
    let rejected = settle(&mut p, &key(2), &["rio desierto cueva"], &mut rng, Nanos::ZERO);
    assert_eq!(rejected, Poll::Rejected);
}

#[test]
fn every_fault_happens_and_the_leader_still_gets_vectors_of_its_dimensions() {
    let faults = ProviderFaults { max_delay_ms: 2_000, lost: 0.2, too_many: 0.2, other_dims: 0.2 };
    let mut p = Provider::new(faults);
    let mut rng = Rng::new(7);
    let mut now = Nanos::ZERO;
    for v in 0..200 {
        match settle(&mut p, &key(v), &["monte valle"], &mut rng, now) {
            Poll::Vectors(vs) => assert!(vs.iter().all(|x| x.len() == DIMS), "version {v}"),
            other => panic!("version {v}: {other:?}"),
        }
        now = now + Nanos::from_secs(1);
    }
    let t = p.tally;
    assert!(t.lost > 0 && t.too_many > 0 && t.other_dims > 0, "{t:?}");
}

#[test]
fn answers_come_out_of_order_and_a_new_leader_drops_what_was_in_flight() {
    let faults = ProviderFaults { max_delay_ms: 2_000, ..ProviderFaults::NONE };
    let mut p = Provider::new(faults);
    let mut rng = Rng::new(3);
    let model = Model::behind_provider(1, DIMS, REJECTED_PHRASE);
    let keys: Vec<RequestKey> = (0..20).map(key).collect();
    for (i, k) in keys.iter().enumerate() {
        let sent = Nanos::from_millis(10 * i as u64);
        assert_eq!(p.poll(k, &["isla"], &model, sent, &mut rng), Poll::Wait);
    }
    // Taken as they come, a later request's answer comes before an earlier one's.
    let mut now = Nanos::from_millis(200);
    let mut left: Vec<&RequestKey> = keys.iter().collect();
    while !left.is_empty() && now < Nanos::from_secs(5) {
        now = now + Nanos::from_millis(10);
        left.retain(|k| p.poll(k, &["isla"], &model, now, &mut rng) == Poll::Wait);
    }
    assert!(p.tally.out_of_order > 0, "{:?}", p.tally);
    // A request in flight goes with the leadership of its range.
    p.poll(&key(99), &["isla"], &model, now, &mut rng);
    p.forget(GroupId(1));
    assert!(p.inflight.is_empty());
}
