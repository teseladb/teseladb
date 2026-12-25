//! Which nodes the workers are asked for in, and which rows each session reads, so that it reads those of its node. The
//! reference has one node and hands out the pages as they are asked for (access/table/tableam.c; see NOTICE).

use std::collections::BTreeMap;

use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_nodes::exchange::Team;

use super::part::{Divisions, Flow};

/// The nodes to ask for so many workers in: those that lead the tables, each one more times the more bytes it leads. This
/// session counts as one of its node when it reads too. Any node is as good as another when nobody knows who leads.
pub(super) fn nodes(
    s: &mut Session,
    flow: &Flow,
    wanted: usize,
    leads: bool,
) -> SqlResult<Vec<Option<u64>>> {
    let tables = flow.tables.borrow().clone();
    // What each node leads and how many workers it has.
    let mut held: BTreeMap<u64, (f64, u32)> = BTreeMap::new();
    for table in &tables {
        let place = s.store().about(s, table)?;
        let bytes = place.bytes.max(1) as f64 / place.leaders.len().max(1) as f64;
        // Nobody is known to lead the ranges of node 0.
        for leader in place.leaders.into_iter().filter(|leader| *leader != 0) {
            let of = held.entry(leader).or_insert((0.0, u32::from(leads && leader == place.here)));
            of.0 += bytes;
        }
    }
    let mut next = || {
        let left = |(bytes, workers): (f64, u32)| bytes / f64::from(workers + 1);
        let (node, of) = held.iter_mut().rev().max_by(|a, b| left(*a.1).total_cmp(&left(*b.1)))?;
        of.1 += 1;
        Some(*node)
    };
    Ok((0..wanted).map(|_| next()).collect())
}

/// How the rows are given out among this session, when it reads too, and the workers there are, which go after it.
pub(super) fn divide(
    s: &mut Session,
    flow: &Flow,
    team: &dyn Team,
    count: usize,
    leads: bool,
) -> SqlResult<Divisions> {
    let workers = (0..count).map(|worker| Some(team.node(worker)));
    let nodes: Vec<_> = leads.then_some(None).into_iter().chain(workers).collect();
    let tables = flow.tables.borrow().clone();
    let mut all = Vec::new();
    for table in &tables {
        if let Some(division) = s.store().divide(s, table, &nodes)? {
            all.push((table.oid, division));
        }
    }
    Ok(all)
}
