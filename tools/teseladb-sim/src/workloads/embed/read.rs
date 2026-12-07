//! What the `embed` workload reads off a replica's LSM, as the server's reads do with the core's
//! I/O run in place: a document's version at a mark, the versions the derived writes of an index
//! hold, and the views of every replica the oracle checks (026 T112).

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use teseladb_embed::derived::{Passage, TermPassage};
use teseladb_hlc::Hlc;
use teseladb_lsm::{Completions, Kind, Lsm, LsmError, Step};
use teseladb_multiraft::StateMachine;
use teseladb_raftlog::SimDisk;
use teseladb_range::sm::{RangeSm, StoredDerived, split_value};
use teseladb_types::Nanos;

use crate::checkers::embed::sparse::{SparseStored, SparseView};
use crate::checkers::embed::{ReplicaView, Stored};
use crate::workloads::multirange::as_range;
use crate::world::World;

/// The newest mark of the LSM.
const NEWEST: Hlc = Hlc { physical: u64::MAX, logical: u32::MAX };

/// An item a scan gave: key, mark, kind and stored value.
type Item = (Vec<u8>, Hlc, Kind, Vec<u8>);

/// The items of `[start, end)` at `mark`, running the I/O a missing block needs on `io`.
fn scan(
    lsm: &RefCell<Lsm>,
    io: &mut Io<'_>,
    (start, end): (&[u8], &[u8]),
    mark: Hlc,
) -> Result<Vec<Item>, LsmError> {
    let mut cursor = lsm.borrow().view().scan(start, end, mark);
    let mut out = Vec::new();
    let mut misses = 0;
    loop {
        let step = cursor.next(&mut lsm.borrow_mut());
        match step {
            Step::Item(i) => out.push((i.key.clone(), i.ts, i.kind, i.value.to_vec())),
            Step::Done => return Ok(out),
            Step::Failed(e) => return Err(e),
            // A block the disk does not give (a stopped LSM, an injected error): the read ends
            // and the caller looks again later.
            Step::Miss(_) if misses >= MAX_MISSES => return Err(LsmError::ReadOnly),
            Step::Miss(_) => {
                misses += 1;
                io.run(lsm);
            }
        }
    }
}

/// Blocks a read waits for before it gives up.
const MAX_MISSES: u32 = 64;

/// The disk of a replica's core and what its LSM completed, for the node: the I/O a read runs
/// for a missing block runs whatever the LSM has pending (flushes, exports, ingestions), and the
/// node's transfers and flushes wait for those completions. Dropped, a snapshot's export was never
/// told done and its replica waited for the data for good (seed 1200).
pub(super) struct Io<'a> {
    /// The core's disk.
    pub(super) disk: &'a mut SimDisk,
    /// The core's completions, which the world and the workload take.
    pub(super) done: &'a mut Completions,
}

impl Io<'_> {
    /// Runs the LSM's pending I/O and keeps what it completes.
    fn run(&mut self, lsm: &RefCell<Lsm>) {
        let d = lsm.borrow_mut().run_io(self.disk, Nanos::ZERO);
        // Field by field, as the world keeps them (`World::pump`).
        self.done.flushed.extend(d.flushed);
        self.done.exported.extend(d.exported);
        self.done.exported_flushed.extend(d.exported_flushed);
        self.done.ingested.extend(d.ingested);
        self.done.cleared.extend(d.cleared);
    }
}

/// The version of document `key` at `mark` with its value: `None` when it has none there (never
/// written, or deleted).
pub(super) fn read_at(
    lsm: &RefCell<Lsm>,
    io: &mut Io<'_>,
    key: &[u8],
    mark: Hlc,
) -> Result<Option<(Hlc, Vec<u8>)>, LsmError> {
    let end = [key, &[0]].concat();
    let items = scan(lsm, io, (key, &end), mark)?;
    let put = items.into_iter().find(|(k, _, kind, _)| k == key && *kind == Kind::Put);
    Ok(put.map(|(_, ts, _, v)| {
        let value = split_value(&v).map_or(v.clone(), |(_, body)| body.to_vec());
        (ts, value)
    }))
}

/// The text of document `key` at exactly `version`: `None` for a deletion there (or a version the
/// document never had).
pub(super) fn text_at(
    lsm: &RefCell<Lsm>,
    io: &mut Io<'_>,
    key: &[u8],
    version: Hlc,
) -> Result<Option<String>, LsmError> {
    let found = read_at(lsm, io, key, version)?;
    Ok(found
        .filter(|(ts, _)| *ts == version)
        .map(|(_, v)| String::from_utf8_lossy(&v).into_owned()))
}

/// The documents and versions whose derived writes of `index` the range of `sm` holds now.
fn derived_versions(
    sm: &RangeSm,
    lsm: &RefCell<Lsm>,
    io: &mut Io<'_>,
    index: u64,
) -> Result<BTreeSet<(Vec<u8>, Hlc)>, LsmError> {
    let (start, end) = sm.bounds();
    let (lo, hi) = teseladb_keys::space::derived_span(index, start, end);
    let items = scan(lsm, io, (&lo, &hi), NEWEST)?;
    let parts = items.iter().filter_map(|(k, ..)| teseladb_keys::space::DerivedKey::of(k));
    Ok(parts.map(|d| (d.document.to_vec(), d.version)).collect())
}

/// The view of each open replica of `core` on every live node for each of `indexes`: the versions
/// its derived writes hold above its GC threshold, and the newest version of each of `docs` once
/// its embedding mark passed it, and each of the `committed` versions the mark passed, with their
/// texts and stored passages.
pub(super) fn replica_views(
    w: &mut World,
    core: u16,
    indexes: &[u64],
    (docs, committed): (&[Vec<u8>], &[(Vec<u8>, Hlc)]),
) -> Result<Vec<ReplicaView>, String> {
    let mut out = Vec::new();
    each_replica(w, core, &mut |sm, lsm, io, (node, g)| {
        for &index in indexes {
            out.extend(view_of(sm, lsm, io, (node, g, index), (docs, committed))?);
        }
        Ok(())
    })?;
    Ok(out)
}

/// The view of each open replica of `core` on every live node of the sparse index `index`, as
/// [`replica_views`] gives those of the other indexes, with the terms of each version (026 T351).
pub(super) fn sparse_views(
    w: &mut World,
    core: u16,
    index: u64,
    (docs, committed): (&[Vec<u8>], &[(Vec<u8>, Hlc)]),
) -> Result<Vec<SparseView>, String> {
    let mut out = Vec::new();
    each_replica(w, core, &mut |sm, lsm, io, (node, range)| {
        let Some(versions) = versions_of(sm, lsm, io, index, (docs, committed)) else {
            return Ok(());
        };
        let mut stored = Vec::with_capacity(versions.len());
        for (document, version) in versions {
            let Ok(text) = text_at(lsm, io, &document, version) else { return Ok(()) };
            let Some(terms) = terms_at(sm, lsm, io, (index, &document, version))? else {
                return Ok(());
            };
            stored.push(SparseStored { document, version, text, terms });
        }
        out.push(SparseView { node, range, mark: sm.embed_mark(index), stored });
        Ok(())
    })?;
    Ok(out)
}

/// A replica `f` looks at: its state machine, LSM, I/O, node and range.
type Visit<'a> =
    dyn FnMut(&RangeSm, &Rc<RefCell<Lsm>>, &mut Io<'_>, (u32, u64)) -> Result<(), String> + 'a;

/// Gives `f` each open replica of `core` on every live node that caught up with the others.
fn each_replica(w: &mut World, core: u16, f: &mut Visit<'_>) -> Result<(), String> {
    // A replica behind the others may hold data a snapshot brought from past its own entries, whose
    // derived writes those entries retire (026 FR-066): it is looked at once it caught up.
    let mut newest: std::collections::BTreeMap<u64, u64> = std::collections::BTreeMap::new();
    for n in w.nodes.iter().filter(|n| n.alive) {
        let Some(cluster) = n.cores[core as usize].cluster.as_deref() else { continue };
        for g in cluster.group_ids() {
            if let Some(sm) = cluster.state_machine(g).and_then(as_range) {
                let at = newest.entry(g.0).or_default();
                *at = (*at).max(StateMachine::applied_index(sm));
            }
        }
    }
    for node in 0..w.nodes.len() as u32 {
        let n = &mut w.nodes[node as usize];
        if !n.alive {
            continue;
        }
        let c = &mut n.cores[core as usize];
        let (Some(cluster), Some(lsm)) = (c.cluster.as_deref(), c.lsm.clone()) else { continue };
        let io = &mut Io { disk: &mut c.disk, done: &mut c.lsm_done };
        for g in cluster.group_ids() {
            let Some(sm) = cluster.state_machine(g).and_then(as_range) else { continue };
            let applied = StateMachine::applied_index(sm);
            // So is one whose LSM holds entries past what it applied: it replays them over the
            // data of a snapshot that reached them. Looking only at the others missed it when the
            // replica that sent the data went down before it caught up (seed 21, plan heavy).
            let replaying = lsm.borrow().flushed_index(g) > applied;
            let behind = replaying || newest.get(&g.0).is_some_and(|n| applied < *n);
            // A replica waiting for a snapshot's data may have its range cleared under a state
            // machine that keeps what it applied before: a node serves nothing from it (D-067).
            let awaiting = cluster.awaited_snapshot(g).is_some();
            if StateMachine::needs_snapshot(sm) || behind || awaiting {
                continue;
            }
            f(sm, &lsm, io, (node, g.0)).map_err(|e| format!("node {node} range {}: {e}", g.0))?;
        }
    }
    Ok(())
}

/// The view of one replica of one index.
fn view_of(
    sm: &RangeSm,
    lsm: &Rc<RefCell<Lsm>>,
    io: &mut Io<'_>,
    (node, range, index): (u32, u64, u64),
    (docs, committed): (&[Vec<u8>], &[(Vec<u8>, Hlc)]),
) -> Result<Option<ReplicaView>, String> {
    let mark = sm.embed_mark(index);
    let Some(versions) = versions_of(sm, lsm, io, index, (docs, committed)) else {
        return Ok(None);
    };
    let mut stored = Vec::with_capacity(versions.len());
    for (document, version) in versions {
        let Ok(text) = text_at(lsm, io, &document, version) else { return Ok(None) };
        let Some(passages) = passages_at(sm, lsm, io, (index, &document, version))? else {
            return Ok(None);
        };
        stored.push(Stored { document, version, text, passages });
    }
    Ok(Some(ReplicaView { node, range, index, mark, stored }))
}

/// The versions of one replica of one index the oracle looks at; `None` when its disk does not
/// give a block now, and it is looked at the next time.
fn versions_of(
    sm: &RangeSm,
    lsm: &Rc<RefCell<Lsm>>,
    io: &mut Io<'_>,
    index: u64,
    (docs, committed): (&[Vec<u8>], &[(Vec<u8>, Hlc)]),
) -> Option<BTreeSet<(Vec<u8>, Hlc)>> {
    let (start, end) = (sm.bounds().0.to_vec(), sm.bounds().1.to_vec());
    let inside = |k: &[u8]| start.as_slice() <= k && (end.is_empty() || k < end.as_slice());
    let (gc, mark) = (sm.gc_threshold(), sm.embed_mark(index));
    let mut versions = derived_versions(sm, lsm, io, index).ok()?;
    versions.retain(|(d, v)| *v > gc && inside(d));
    // The newest version of each document, once the mark passed it, keeps its derived write: no
    // later version retires it. An older one's may have retired since a later mark passed its
    // successor (026 FR-066), which a search reads at its own mark.
    for doc in docs.iter().filter(|d| inside(d)) {
        let newest = read_at(lsm, io, doc, NEWEST).ok()?;
        if let Some((ts, _)) = newest.filter(|(ts, _)| *ts <= mark) {
            versions.insert((doc.clone(), ts));
        }
    }
    // The version of each document a read at the GC threshold sees keeps its derived write once
    // the mark passed it: no version after it is at or below the threshold, so none retired it,
    // and a copy keeps its origin's (026 FR-066, T201).
    for doc in docs.iter().filter(|d| inside(d)) {
        let at_gc = read_at(lsm, io, doc, gc).ok()?;
        if let Some((ts, _)) = at_gc.filter(|(ts, _)| *ts <= mark) {
            versions.insert((doc.clone(), ts));
        }
    }
    // Every committed version the mark passed keeps its derived write while the GC threshold has
    // not passed its successor (026 FR-044, FR-068): a search at a mark between two versions
    // reads the first one's vectors (026 T201).
    for (doc, ts) in committed.iter().filter(|(d, ts)| inside(d) && *ts > gc && *ts <= mark) {
        versions.insert((doc.clone(), *ts));
    }
    Some(versions)
}

/// The terms the stored derived writes of a version of the sparse index give
/// (`RangeSm::stored_derived`), running the I/O a missing block needs: `None` when the disk does
/// not give it, `Some(None)` when nothing of the version is stored, no terms for «no vector». A
/// stored value no order writes, or passages with vectors, is an error.
pub(super) fn terms_at(
    sm: &RangeSm,
    lsm: &RefCell<Lsm>,
    io: &mut Io<'_>,
    (index, document, version): (u64, &[u8], Hlc),
) -> Result<Option<Option<Vec<TermPassage>>>, String> {
    for _ in 0..MAX_MISSES {
        match sm.stored_derived(index, document, version).map_err(|e| e.to_string())? {
            Some(Some(StoredDerived::Terms(t))) => return Ok(Some(Some(t))),
            Some(Some(StoredDerived::Passages(p))) if p.is_empty() => {
                return Ok(Some(Some(Vec::new())));
            }
            Some(Some(StoredDerived::Passages(p))) => {
                return Err(format!("{} passages with vectors in the sparse index", p.len()));
            }
            Some(None) => return Ok(Some(None)),
            None => {
                io.run(lsm);
            }
        }
    }
    Ok(None)
}

/// The passages the stored derived writes of a version give (`RangeSm::stored_passages`), running
/// the I/O a missing block needs: `None` when the disk does not give it, `Some(None)` when nothing
/// of the version is stored. A stored value no order writes is an error.
pub(super) fn passages_at(
    sm: &RangeSm,
    lsm: &RefCell<Lsm>,
    io: &mut Io<'_>,
    (index, document, version): (u64, &[u8], Hlc),
) -> Result<Option<Option<Vec<Passage>>>, String> {
    for _ in 0..MAX_MISSES {
        match sm.stored_passages(index, document, version).map_err(|e| e.to_string())? {
            Some(p) => return Ok(Some(p)),
            None => {
                io.run(lsm);
            }
        }
    }
    Ok(None)
}
