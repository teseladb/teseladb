//! What the host tells of requests that wait (H-037) and of the ranges it gives up (008 FR-007, H-040). One replica
//! that leads on its own, with an LSM whose flushes leave their blocks out of the cache.

mod txn_node;

use teseladb_lsm::LsmConfig;
use teseladb_range::host::{TxnReq, WriteReq};
use teseladb_types::Nanos;
use txn_node::*;

const C: &[u8] = b"\x01c";

/// Sends a write of `key` without settling.
fn send_write(n: &mut Node, key: &[u8]) {
    let (now, wall) = (n.now, n.wall());
    let m = Box::new(Set(key.to_vec(), b"new".to_vec()));
    let w = WriteReq { g: G, keys: vec![key.to_vec()], m, dedup: None, wc: MAJORITY };
    n.host.mutate(&mut n.core, w, now, wall);
}

/// A write waiting for the latch of a write that reads its keys from a block not back yet names that write, past a
/// proposed transaction and another write reading other keys.
#[test]
fn a_write_waiting_for_a_write_that_reads_its_keys_names_it() {
    let lcfg = LsmConfig { dir: "core-00/lsm".into(), keep_written: false, ..LsmConfig::default() };
    let mut n = Node::with_lsm(lcfg);
    n.write(B, b"b0");
    n.write(C, b"c0");
    n.host.lsm().borrow_mut().flush();
    n.settle();
    let (now, wall) = (n.now, n.wall());
    let op = intents(T1, far(), &[(A, put(b"x"))]);
    n.host.txn(&mut n.core, TxnReq { g: G, op, wc: MAJORITY }, now, wall);
    send_write(&mut n, C);
    send_write(&mut n, B);
    send_write(&mut n, B);
    n.host.poll(&mut n.core, now, wall);
    let limit = Nanos::from_secs(1);
    assert!(n.host.long_waits(now, limit).is_empty(), "none waited long yet");
    let waits = n.host.long_waits(now + limit, limit);
    let waiting = "write of range 7 waiting for latches, key 0162, 1 keys; held by latch ";
    let holder = "(pipelined false, uncertain: no, leader term 1) of write of range 7 reading its keys, key 0162, 1 keys";
    let named: Vec<&String> = waits.iter().filter(|w| w.starts_with(waiting)).collect();
    assert_eq!(named.len(), 1, "{waits:?}");
    // And what that one waits for: the read of the block of its key.
    let reading = " (1 waits for blocks; the reads asked before number 2 are not back, of 2 asked; last reads 2:0+1; ";
    assert!(named[0].contains(&[holder, reading].concat()), "{}", named[0]);
    n.settle();
    assert!(n.host.idle());
    assert_eq!(n.get(B), Some(b"new".to_vec()));
}

/// A write that the split of its range holds back waits for no latch: the host says no write holds its keys.
#[test]
fn a_write_held_back_by_a_split_names_no_holder() {
    let mut n = Node::new();
    n.write(B, b"b0");
    assert!(n.host.split(G, B, teseladb_types::GroupId(8)));
    let (now, wall) = (n.now, n.wall());
    send_write(&mut n, B);
    n.host.poll(&mut n.core, now, wall);
    let limit = Nanos::from_secs(1);
    assert!(n.host.long_waits(now, limit).is_empty(), "none waited long yet");
    let waits = n.host.long_waits(now + limit, limit);
    let held = "write of range 7 waiting for latches, key 0162, 1 keys; no write holds its keys";
    assert!(waits.iter().any(|w| w == held), "{waits:?}");
}

/// A range the host gives up leaves the transaction marks it publishes at its next poll.
#[test]
fn a_range_the_host_gives_up_leaves_the_published_transaction_marks() {
    let mut n = Node::new();
    n.write(A, b"v1");
    assert!(n.host.views().txn_mark(G).is_some());
    assert!(n.host.remove_range(G));
    let (now, wall) = (n.now, n.wall());
    n.host.poll(&mut n.core, now, wall);
    assert_eq!(n.host.views().txn_mark(G), None);
}
