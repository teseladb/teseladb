//! 026 T174 (FR-065, FR-067, FR-068, FR-069, `contracts/derived-writes.md`): the embedding leader of
//! a range takes the pending versions in the order of their commit marks, asks a provider for their
//! vectors and proposes the orders of each version, also of a version another one replaced. A text
//! the provider rejects gives a «no vector» order, and so does a replaced version whose successor
//! is under the range's GC threshold, without asking for anything. Taking the leadership rebuilds
//! the queue from the embedding mark; losing it drops what was in flight. The provider is a local
//! fake that answers the client's requests in this process: no network, no key.

use teseladb_embed::derived::{Content, Reason, digest};
use teseladb_embed::provider::{
    ApiShape, BatchLimits, ClientConfig, Job, Mode, Outcome, Reply, Request, Step,
};
use teseladb_embed::queue::{Offer, QueueId};
use teseladb_keys::Hlc;
use teseladb_range::sm::{Delivered, Delivery};
use teseladb_search::vector_indexer::DerivedContent;
use teseladb_server::embed_leader::{Committed, EmbedLeader, Shape, vectors_of};

const DIMS: u32 = 4;
const ID: QueueId = QueueId { index: 70, range: 7 };
const SHAPE: Shape = Shape { definition: 3, dims: DIMS as usize };
const CAP: usize = 1 << 20;
/// The text the fake provider refuses.
const REFUSED: &str = "refused text";
/// Requests a job needs at most in these tests.
const MAX_REQUESTS: usize = 64;

fn v(physical: u64) -> Hlc {
    Hlc { physical, logical: 0 }
}

fn config() -> ClientConfig {
    ClientConfig {
        shape: ApiShape::Plain,
        base_path: String::new(),
        model: "model-a".to_owned(),
        dimensions: DIMS,
        model_dimensions: DIMS,
        limits: BatchLimits { max_texts: 16, max_tokens: 100_000 },
        announced: None,
        timeout_ms: 30_000,
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(bytes: &[u8]) -> String {
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            match i <= c.len() {
                true => out.push(char::from(B64[(n >> (18 - 6 * i) & 63) as usize])),
                false => out.push('='),
            }
        }
    }
    out
}

/// The vector the fake provider gives `text`: its length and first bytes.
fn vector_of(text: &str) -> Vec<f32> {
    let b = text.as_bytes();
    let mut out = vec![text.len() as f32];
    out.extend((0..DIMS as usize - 1).map(|i| f32::from(*b.get(i).unwrap_or(&0))));
    out
}

/// The texts of a request.
fn inputs(req: &Request) -> Vec<String> {
    let body = teseladb_json::parse(req.body.as_bytes()).unwrap();
    let input = body.get("input").unwrap().as_array().unwrap();
    input.iter().map(|t| t.as_str().unwrap().to_owned()).collect()
}

/// The fake provider's answer to `req`: a 400 when it carries [`REFUSED`], else a vector per
/// text in base64.
fn answer(req: &Request) -> (u16, Vec<u8>) {
    let texts = inputs(req);
    if texts.iter().any(|t| t == REFUSED) {
        return (400, br#"{"error":{"message":"input refused"}}"#.to_vec());
    }
    let data: Vec<String> = texts
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let bytes: Vec<u8> = vector_of(t).iter().flat_map(|x| x.to_le_bytes()).collect();
            format!(r#"{{"object":"embedding","embedding":"{}","index":{i}}}"#, base64(&bytes))
        })
        .collect();
    let body = format!(
        r#"{{"object":"list","data":[{}],"usage":{{"total_tokens":{}}}}}"#,
        data.join(","),
        texts.len()
    );
    (200, body.into_bytes())
}

/// Runs the job of `texts` against the fake provider; the texts each request carried.
fn embed(texts: Vec<String>) -> (Outcome, Vec<Vec<String>>) {
    let mut job = Job::new(config(), Mode::Document, texts, None);
    let mut sent = Vec::new();
    for _ in 0..MAX_REQUESTS {
        match job.step(0) {
            Step::Send(req) => {
                sent.push(inputs(&req));
                let (status, body) = answer(&req);
                job.on_reply(0, &Reply { status, retry_after_ms: None, body: &body });
            }
            Step::Done => return (job.finish().expect("done"), sent),
            other => panic!("unexpected step {other:?}"),
        }
    }
    panic!("the job never ended")
}

fn committed(document: u8, version: u64, text: &str) -> Committed {
    Committed {
        document: vec![document],
        version: v(version),
        text: Some(text.to_owned()),
        successor: None,
        next: 0,
        retired: 0,
    }
}

/// 026 T172 (FR-066, «Bytes retirados»): a deletion, or a version without text in the index's
/// fields, gets a «no vector» order of reason 5 without a request, with the bytes of the derived
/// writes it makes stale; the first order of a version with vectors carries its own.
#[test]
fn a_deletion_gets_a_reason_5_order_and_every_first_order_carries_the_retired_bytes() {
    let mut leader = EmbedLeader::new(CAP);
    let gone = Committed { text: None, retired: 120, ..committed(1, 20, "") };
    let new = Committed { retired: 64, ..committed(2, 21, "gato") };
    leader.assume(ID, SHAPE, v(9), v(0), [gone, new]);
    let batch = leader.next_batch(ID, 16);
    assert_eq!(batch.texts(), vec!["gato"], "nothing is asked for the deletion");
    assert_eq!(batch.settled.len(), 1);
    assert_eq!(batch.settled[0].content, Content::NoVector(Reason::Deleted));
    assert_eq!(batch.settled[0].retired, 120);
    let (outcome, _) = embed(batch.texts());
    let orders = leader.orders(ID, &batch, &outcome).unwrap();
    assert_eq!(orders[0].retired, 64);
}

#[test]
fn versions_go_in_commit_order_also_one_another_replaced() {
    let mut leader = EmbedLeader::new(CAP);
    let first = Committed { successor: Some(v(20)), ..committed(1, 10, "gato") };
    leader.assume(
        ID,
        SHAPE,
        v(9),
        v(0),
        [first, committed(2, 15, "raton"), committed(1, 20, "perro")],
    );
    // A version the log gives again, or one at or below the last taken, is not taken twice.
    assert_eq!(leader.offer(ID, committed(2, 15, "raton")), Offer::Seen);
    let batch = leader.next_batch(ID, 16);
    assert!(batch.settled.is_empty());
    assert_eq!(batch.texts(), vec!["gato", "raton", "perro"], "by commit mark");
    let (outcome, _) = embed(batch.texts());
    let orders = leader.orders(ID, &batch, &outcome).unwrap();
    let got: Vec<(Vec<u8>, Hlc, bool)> =
        orders.iter().map(|w| (w.header.document.clone(), w.header.version, w.last)).collect();
    assert_eq!(got, vec![(vec![1], v(10), true), (vec![2], v(15), true), (vec![1], v(20), true)]);
    let w = &orders[0];
    assert_eq!((w.header.index, w.header.definition), (ID.index, SHAPE.definition));
    assert_eq!(w.header.digest, digest(b"gato"));
    match &w.content {
        Content::Passages(p) => {
            assert_eq!(p.len(), 1);
            assert_eq!((p[0].ordinal, p[0].start, p[0].end), (0, 0, 4));
            assert_eq!(p[0].vector, vector_of("gato"));
        }
        other => panic!("expected passages, got {other:?}"),
    }
}

#[test]
fn a_rejected_text_gives_a_no_vector_order_and_the_others_their_vectors() {
    let mut leader = EmbedLeader::new(CAP);
    let versions = [committed(1, 10, "uno"), committed(2, 11, REFUSED), committed(3, 12, "tres")];
    leader.assume(ID, SHAPE, v(9), v(0), versions);
    let batch = leader.next_batch(ID, 16);
    let (outcome, sent) = embed(batch.texts());
    assert!(sent.len() > 1, "the batch is split to isolate the rejected text");
    let orders = leader.orders(ID, &batch, &outcome).unwrap();
    assert_eq!(orders.len(), 3);
    assert_eq!(orders[1].content, Content::NoVector(Reason::Rejected));
    assert!(matches!(orders[0].content, Content::Passages(_)));
    assert!(matches!(orders[2].content, Content::Passages(_)));
}

#[test]
fn a_replaced_version_under_the_gc_threshold_gets_no_vector_without_a_request() {
    let mut leader = EmbedLeader::new(CAP);
    let old = Committed { successor: Some(v(20)), ..committed(1, 10, "viejo") };
    leader.assume(ID, SHAPE, v(9), v(25), [old, committed(1, 20, "nuevo")]);
    let batch = leader.next_batch(ID, 16);
    assert_eq!(batch.texts(), vec!["nuevo"], "nothing is asked for the replaced version");
    assert_eq!(batch.settled.len(), 1);
    assert_eq!(batch.settled[0].header.version, v(10));
    assert_eq!(batch.settled[0].content, Content::NoVector(Reason::Replaced));
    // Once its order is proposed the version leaves the leader's queue.
    leader.proposed(ID, &[1], v(10));
    let (outcome, _) = embed(batch.texts());
    let orders = leader.orders(ID, &batch, &outcome).unwrap();
    assert_eq!(orders.len(), 1);
    leader.proposed(ID, &[1], v(20));
    assert_eq!(leader.used(), 0);
}

#[test]
fn a_later_write_that_replaces_a_waiting_version_under_the_threshold_settles_it() {
    let mut leader = EmbedLeader::new(CAP);
    leader.assume(ID, SHAPE, v(9), v(0), [committed(1, 10, "viejo")]);
    leader.offer(ID, committed(1, 20, "nuevo"));
    leader.replaced(ID, &[1], v(10), v(20));
    leader.set_gc(ID, v(30));
    let batch = leader.next_batch(ID, 16);
    assert_eq!(batch.texts(), vec!["nuevo"]);
    assert_eq!(batch.settled[0].content, Content::NoVector(Reason::Replaced));
}

#[test]
fn losing_the_leadership_drops_what_was_in_flight() {
    let mut leader = EmbedLeader::new(CAP);
    leader.assume(ID, SHAPE, v(9), v(0), [committed(1, 10, "gato")]);
    let batch = leader.next_batch(ID, 16);
    let (outcome, _) = embed(batch.texts());
    leader.lose(ID);
    assert_eq!(leader.orders(ID, &batch, &outcome).unwrap(), vec![], "no order after losing it");
    assert_eq!(leader.used(), 0);
    // Taking it again rebuilds the queue from the embedding mark.
    leader.assume(ID, SHAPE, v(9), v(0), [committed(1, 10, "gato")]);
    assert_eq!(leader.next_batch(ID, 16).texts(), vec!["gato"]);
}

#[test]
fn a_version_halfway_proposes_only_the_chunks_that_are_missing() {
    let mut leader = EmbedLeader::new(CAP);
    // The first chunk of version 10 applied: the leader proposes from ordinal 1 on, which a
    // version of one passage does not have, so it proposes nothing but the last chunk's mark.
    let halfway = Committed { next: 1, retired: 50, ..committed(1, 10, "gato") };
    leader.assume(ID, SHAPE, v(9), v(0), [halfway]);
    let batch = leader.next_batch(ID, 16);
    let (outcome, _) = embed(batch.texts());
    let orders = leader.orders(ID, &batch, &outcome).unwrap();
    assert_eq!(orders.len(), 1);
    assert!(orders[0].last);
    assert_eq!(orders[0].first, 1);
    assert_eq!(orders[0].content, Content::Passages(vec![]));
    assert_eq!(orders[0].retired, 0, "the first chunk carried the retired bytes");
}

#[test]
fn a_delivery_becomes_the_vectors_the_indexer_takes() {
    let p = teseladb_embed::derived::Passage { ordinal: 0, start: 0, end: 4, vector: vec![1.0; 4] };
    let d = Delivery {
        index: ID.index,
        document: vec![1],
        version: v(10),
        delivered: Delivered::Passages(vec![p]),
    };
    let got = vectors_of(d).expect("a vector index takes passages");
    assert_eq!((got.key, got.version), (vec![1], v(10)));
    match got.content {
        DerivedContent::Passages(p) => assert_eq!((p[0].start, p[0].end), (0, 4)),
        other => panic!("{other:?}"),
    }
    let none = Delivery {
        index: ID.index,
        document: vec![1],
        version: v(11),
        delivered: Delivered::NoVector(Reason::Rejected),
    };
    assert_eq!(vectors_of(none).unwrap().content, DerivedContent::NoVector);
    let copy = Delivery {
        index: ID.index,
        document: vec![1],
        version: v(12),
        delivered: Delivered::Copy(v(10)),
    };
    assert_eq!(vectors_of(copy).unwrap().content, DerivedContent::Copy(v(10)));
}
