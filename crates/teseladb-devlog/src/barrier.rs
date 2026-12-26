//! What the log holds back until it has every part of a joint commit (012 FR-047).
//!
//! A transaction that commits in several ranges of a node writes an entry in the WAL of the core of each, and all of them go
//! in one record of the log, which a crash leaves whole or takes whole. Each core says which parts a write of its WAL has.
//! From the first write with a part whose commit has others to come, what the core asks is kept here in order, its syncs
//! too. Once the parts that lacked are here, what goes is the longest run of each core that leaves no commit with parts on
//! both sides: a commit that is whole waits as well while one of its parts is behind another that is not.
//!
//! Model: `spec/tla/JointCommit.tla`.

use std::collections::{BTreeMap, VecDeque};

use teseladb_raftlog::{IoErrno, IoOp, Part};

use crate::port::LogReq;

/// What a core asked and waits: the number of the first one, and all of them.
#[derive(Debug, Default)]
struct Queue {
    first: u64,
    reqs: VecDeque<LogReq>,
}

impl Queue {
    fn end(&self) -> u64 {
        self.first + self.reqs.len() as u64
    }
}

/// A commit with parts that wait: how many it has, and where each one that came is.
#[derive(Debug)]
struct Commit {
    of: usize,
    places: Vec<(u16, u64)>,
}

/// What the log holds back.
#[derive(Debug, Default)]
pub(crate) struct Barrier {
    /// By core. A queue starts with a write that has a part.
    queues: BTreeMap<u16, Queue>,
    commits: BTreeMap<u128, Commit>,
}

/// Whether `parts` has all those of each commit that it names.
fn whole(parts: &[Part]) -> bool {
    parts.iter().all(|p| parts.iter().filter(|q| q.joint == p.joint).count() >= usize::from(p.of))
}

impl Barrier {
    /// Whether `req` of `core` goes straight to the log: nothing of the core waits, and it lacks no part.
    pub(crate) fn passes(&self, core: u16, req: &LogReq) -> bool {
        !self.queues.contains_key(&core) && whole(req.parts())
    }

    /// The cores with something held back.
    pub(crate) fn cores(&self) -> impl Iterator<Item = u16> + '_ {
        self.queues.keys().copied()
    }

    /// Puts `req` behind what `core` has waiting. Returns what goes to the log now, all of it in one record.
    pub(crate) fn take(&mut self, core: u16, req: LogReq) -> Vec<(u16, LogReq)> {
        let queue = self.queues.entry(core).or_default();
        let place = (core, queue.end());
        let mut came = false;
        for p in req.parts() {
            let of = usize::from(p.of);
            let commit =
                self.commits.entry(p.joint).or_insert_with(|| Commit { of, places: Vec::new() });
            commit.places.push(place);
            came |= commit.places.len() >= commit.of;
        }
        queue.reqs.push_back(req);
        // Only a commit that has just become whole lets anything go.
        if came { self.let_go() } else { Vec::new() }
    }

    /// Takes out the longest run of each core that leaves no commit with parts on both sides.
    fn let_go(&mut self) -> Vec<(u16, LogReq)> {
        let mut ends: BTreeMap<u16, u64> = self.queues.iter().map(|(c, q)| (*c, q.end())).collect();
        loop {
            let mut moved = false;
            for commit in self.commits.values() {
                let goes = commit.places.len() >= commit.of
                    && commit.places.iter().all(|(core, at)| *at < ends[core]);
                if goes {
                    continue;
                }
                for (core, at) in &commit.places {
                    let end = ends.get_mut(core).expect("a part waits in the queue of its core");
                    if *at < *end {
                        *end = *at;
                        moved = true;
                    }
                }
            }
            if !moved {
                break;
            }
        }
        self.commits.retain(|_, c| c.places.iter().any(|(core, at)| *at >= ends[core]));
        let mut out = Vec::new();
        for (core, queue) in &mut self.queues {
            while queue.first < ends[core] {
                let req = queue.reqs.pop_front().expect("a run ends where its queue does at most");
                queue.first += 1;
                out.push((*core, req));
            }
        }
        self.queues.retain(|_, q| !q.reqs.is_empty());
        out
    }

    /// What WAL segment `wal` of `core` holds once what waits is applied to what the log has of it, `stored`.
    pub(crate) fn over(
        &self,
        core: u16,
        wal: u64,
        stored: Result<Vec<u8>, IoErrno>,
    ) -> Result<Vec<u8>, IoErrno> {
        let Some(queue) = self.queues.get(&core) else { return stored };
        let mut held = match stored {
            Ok(data) => Some(data),
            Err(IoErrno::NotFound) => None,
            Err(errno) => return Err(errno),
        };
        let size = |n: u64| usize::try_from(n).map_err(|_| IoErrno::Io);
        for req in &queue.reqs {
            match req {
                LogReq::Create { wal: w, len } if *w == wal => {
                    let data = held.get_or_insert_default();
                    data.resize(data.len().max(size(*len)?), 0);
                }
                LogReq::Write { wal: w, offset, data: new, .. } if *w == wal => {
                    let data = held.get_or_insert_default();
                    let (start, end) = (size(*offset)?, size(*offset + new.len() as u64)?);
                    data.resize(data.len().max(end), 0);
                    data[start..end].copy_from_slice(new);
                }
                LogReq::Truncate { wal: w, len } if *w == wal => {
                    let len = size(*len)?;
                    if let Some(data) = &mut held {
                        data.resize(len, 0);
                    }
                }
                LogReq::Remove { wal: w } if *w == wal => held = None,
                _ => {}
            }
        }
        held.ok_or(IoErrno::NotFound)
    }

    /// The log stopped: lets go of everything, and gives the syncs that waited, to be answered.
    pub(crate) fn give_up(&mut self) -> Vec<(u16, IoOp)> {
        self.commits.clear();
        let queues = std::mem::take(&mut self.queues);
        queues
            .into_iter()
            .flat_map(|(core, q)| q.reqs.into_iter().map(move |r| (core, r)))
            .filter_map(|(core, req)| match req {
                LogReq::Sync(op) => Some((core, op)),
                _ => None,
            })
            .collect()
    }
}
