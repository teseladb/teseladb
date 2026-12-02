//! `doc_counts` (007 FR-039, MQLR row 13): a replica's counts of live documents, while they say
//! they stand for the documents (exact, no intent of a transaction unresolved on a document of the
//! range), are what a scan of the range at its newest versions finds, the scan the leader's
//! recount runs (`DocScan`): the same documents of each collection, and no intent on a document.
//! And the counts' local key, when written at or after the last entry that changed the number of
//! intents, carries the intents the range has unresolved: the short layout of the key (no intents
//! word, row 13) only without any. A node that reads the key without the intents' own key (one
//! opening a range that never wrote it, or one rolled back to 0.2.2) takes the counts it reads for
//! the documents.
//!
//! The transaction workloads run it on every live replica of their ranges, after crashes and
//! restarts, snapshots, and transactions whose intents are put and resolved. Variant
//! `counts_short_layout_drops_intents`: the short layout written while an intent is pending.

use std::cell::RefCell;

use teseladb_lsm::Lsm;
use teseladb_multiraft::StateMachine;
use teseladb_range::doc_count::{DocScan, Recount};
use teseladb_range::sm::{RangeSm, RangeState};
use teseladb_types::GroupId;

/// Name of the checker.
pub const CHECKER: &str = "doc_counts";

/// Steps of the scan a check waits for at most: past them (blocks being read from the disk) the
/// check of that replica is left for the next one.
const MAX_STEPS: usize = 64;

/// How a check of one replica ended without a violation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checked {
    /// Its counts were compared with what the scan found.
    Compared,
    /// Nothing to compare: estimated counts, an intent unresolved, a replay of entries the LSM
    /// already holds, or the scan could not end now.
    Skipped,
}

/// Checks replica `sm` of range `g`, whose core's LSM is `lsm`.
///
/// # Errors
///
/// What does not hold, readable.
pub fn check(g: GroupId, sm: &RangeSm, lsm: &RefCell<Lsm>) -> Result<Checked, String> {
    // While the replica replays entries its LSM already holds, the two are at different entries.
    if lsm.borrow().flushed_index(g) > sm.applied_index() {
        return Ok(Checked::Skipped);
    }
    let applied = sm.applied_index();
    // The counts' key carries the range's present number of intents from the entry that wrote it
    // until the next entry that changes that number, which writes the intents' own key: not only
    // while it is the last entry applied (seeds rarely check a replica right then). A key above the
    // replica's own mark was written by an entry its LSM holds and it has not applied again yet
    // (a restarted node replaying its log): it says nothing of the replica's state.
    if let (Some(intents), Some((written, Some(stored))), Some(intents_written)) =
        (sm.unresolved_intents(), sm.stored_counts(), sm.stored_intents_mark())
        && written <= sm.applied_mark()
        && intents_written.is_none_or(|at| at <= written)
        && stored.exact()
        && stored.intents != intents
    {
        return Err(format!(
            "range {} at entry {applied} (mark {:?}): the counts' key written at {written:?}, at \
             or after the intents' key ({intents_written:?}), says {} unresolved intents, the \
             range has {intents}",
            g.0,
            sm.applied_mark(),
            stored.intents
        ));
    }
    let Some(docs) = sm.doc_counts() else { return Ok(Checked::Skipped) };
    let (start, end) = sm.bounds();
    let mut scan = DocScan::new(lsm, start, end);
    for _ in 0..MAX_STEPS {
        match scan.step(lsm) {
            None => {}
            Some(Recount::Counted(found, _)) if found == *docs => return Ok(Checked::Compared),
            Some(Recount::Counted(found, _)) => {
                return Err(format!(
                    "range {} at entry {applied}: exact counts {docs:?}, a scan finds {found:?}",
                    g.0
                ));
            }
            Some(Recount::Intent) => {
                return Err(format!(
                    "range {} at entry {applied}: the counts say no intent is unresolved, a scan \
                     meets one on a document",
                    g.0
                ));
            }
            Some(Recount::Failed) => return Ok(Checked::Skipped),
        }
    }
    Ok(Checked::Skipped)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use teseladb_hlc::Hlc;
    use teseladb_lsm::{Kind, Lsm, LsmConfig, RAW_KEYS, VersionWrite};
    use teseladb_multiraft::{ApplyCtx, StateMachine};
    use teseladb_raftlog::MemDisk;
    use teseladb_range::command::{Command, IntentPut, Put};
    use teseladb_range::doc_count::{Change, DOCUMENT_VALUE};
    use teseladb_range::intents::{IntentOp, TxnId, record_key};
    use teseladb_range::sm::RangeSm;
    use teseladb_types::GroupId;

    use super::check;

    const G: GroupId = GroupId(7);
    const TENANT: u32 = 0x6100_0000;
    /// The sub-key of the counts' local key.
    const COUNTS: u8 = 0x0E;

    fn ts(physical: u64) -> Hlc {
        Hlc { physical, logical: 0 }
    }

    fn doc_key(pk: &[u8]) -> Vec<u8> {
        teseladb_keys::space::KeyBuilder::document_of_pk(TENANT, 4, pk).as_bytes().to_vec()
    }

    fn counted(key: &[u8]) -> Command {
        Command::Write {
            puts: vec![Put { key: key.to_vec(), value_type: DOCUMENT_VALUE, value: vec![9] }],
            deletes: vec![],
            dedup: None,
            live_delta: 0,
            docs: Some(vec![((TENANT, 4), Change::docs(1))]),
        }
    }

    fn put_intent(key: &[u8]) -> Command {
        let txn = TxnId(41);
        let op = IntentOp::Put { value_type: DOCUMENT_VALUE, value: vec![7] };
        let intents = vec![IntentPut { key: key.to_vec(), op, replaces: None }];
        Command::PutIntents { txn, record_key: record_key(txn), intents }
    }

    fn apply(sm: &mut RangeSm, index: u64, at: Hlc, c: &Command) {
        let ctx = ApplyCtx { group: G, index, term: 1, ts: at };
        sm.apply(&c.encode(), &ctx).expect("applied");
    }

    /// A counts' key written after the last change of the intents, by a counted write while one
    /// is unresolved, has to carry it, also once later entries that write neither key are
    /// applied: a key that says none fails the check (the faulty variant
    /// `counts_short_layout_drops_intents`, whose key the test writes by hand).
    #[test]
    fn a_counts_key_that_drops_an_unresolved_intent_fails_after_later_entries() {
        let mut disk = MemDisk::new();
        let cfg = LsmConfig {
            dir: "core-00/lsm".into(),
            memtable_bytes: 32 << 10,
            ..LsmConfig::default()
        };
        let lsm = Rc::new(RefCell::new(Lsm::recover(&cfg, &mut disk).expect("lsm").0));
        let (start, end) = (b"\x01a".to_vec(), b"\x01z".to_vec());
        let mut sm = RangeSm::open(G, start, end, lsm.clone(), &mut disk).expect("open");
        apply(&mut sm, 1, ts(10), &counted(&doc_key(b"a")));
        apply(&mut sm, 2, ts(20), &put_intent(&doc_key(b"b")));
        apply(&mut sm, 3, ts(30), &counted(&doc_key(b"c")));
        // An entry that writes neither the counts nor the intents' key.
        apply(&mut sm, 4, ts(40), &put_intent(b"\x01other"));
        assert_eq!(sm.unresolved_intents(), Some(1));
        check(G, &sm, &lsm).expect("the counts' key of entry 3 carries the intent");
        // The key entry 3 would have written without the intents word.
        let mut key = vec![RAW_KEYS];
        key.extend_from_slice(&G.0.to_be_bytes());
        key.push(COUNTS);
        let short = sm.counts().encode_counted(true, 0);
        let version = VersionWrite { key: &key, ts: ts(30), kind: Kind::Put, value: &short };
        lsm.borrow_mut().write_versions(G, 3, &[version]).expect("written");
        let detail = check(G, &sm, &lsm).expect_err("the key says no intent");
        assert!(detail.contains("says 0 unresolved intents, the range has 1"), "{detail}");
        // A key of an entry above the replica's mark (one its LSM holds and it has not applied
        // again yet) says nothing of its state.
        let version = VersionWrite { key: &key, ts: ts(50), kind: Kind::Put, value: &short };
        lsm.borrow_mut().write_versions(G, 5, &[version]).expect("written");
        check(G, &sm, &lsm).expect("a key above the replica's mark is not compared");
    }
}
