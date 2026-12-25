//! Translated from src/backend/storage/lmgr/deadlock.c of the reference (see NOTICE): whether those who wait wait for each
//! other (033 FR-007). Each session says what it waits for, and the one that has waited for `deadlock_timeout` looks at
//! what all of them say. What they say comes from several nodes and moves meanwhile, so it looks twice: a circle whose
//! waits are the same both times was there in between.

use teseladb_range::intents::TxnId;
use teseladb_rel_core::{Oid, SqlError, SqlResult, states};

use crate::client::ids::{session_of, xid_of};
use crate::locks::node::Owner;
use crate::locks::{Object, conflict, mode_name};
use crate::port::Cluster;

/// Whom a session waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Blocker {
    /// The transaction of a number.
    Xid(u64),
    /// A session.
    Session(u64),
}

impl Blocker {
    /// Who has a lock of the ranges; `None` when it is not of SQL.
    pub fn of(txn: TxnId) -> Option<Blocker> {
        xid_of(txn).map(Blocker::Xid).or_else(|| session_of(txn).map(Blocker::Session))
    }
}

/// What a session waits for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wait {
    /// What.
    pub object: Object,
    /// How it wants it.
    pub mode: u8,
    /// Those in its way, ascending, and whether each one only came first.
    pub on: Vec<(Blocker, bool)>,
    /// Since when, in milliseconds of the clock.
    pub since_ms: u64,
    /// Whether it found itself in a circle and is about to give up.
    pub dying: bool,
    /// When it waits until nobody works at a version of the schema of a database older than this one: a session is in its
    /// way only while it does.
    pub older: Option<Older>,
}

/// The versions of the schema of a database older than one.
pub type Older = (Oid, u64);

/// A session, as the others see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionView {
    /// The number no other one has.
    pub session: u64,
    /// The number its client knows it by.
    pub pid: i32,
    /// The number of its transaction, if it has one.
    pub xid: Option<u64>,
    /// Its place among the sessions and the number of its transaction in it.
    pub virtual_xid: (i32, u32),
    /// Whether it is in a transaction.
    pub in_transaction: bool,
    /// What it waits for.
    pub wait: Option<Wait>,
    /// The versions of the schemas its statement works at, by database.
    pub schema: Vec<(Oid, u64)>,
}

impl SessionView {
    /// Whether it is the one in the way.
    pub fn is(&self, b: Blocker) -> bool {
        match b {
            Blocker::Xid(xid) => self.xid == Some(xid),
            Blocker::Session(s) => self.session == s,
        }
    }

    /// Whether its statement works at any of those versions.
    #[must_use]
    pub fn works_at(&self, (database, version): Older) -> bool {
        self.schema.iter().any(|(d, v)| *d == database && *v < version)
    }
}

/// What a session that waits has to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// Go on waiting.
    Wait,
    /// Nobody has to give up if, for each of these objects, the first session goes before the second one, which has nothing
    /// yet of what the first one wants.
    Reorder(Vec<(Object, u64, u64)>),
    /// Give up with this error.
    Die(SqlError),
}

/// Someone in the way of a session: which, and whether it only came first.
type Edge = (usize, bool);

/// Who waits for whom, by the places of the sessions.
#[derive(Clone)]
struct Graph(Vec<Vec<Edge>>);

/// A circle: each session in it, whom it waits for and whether that one only came first.
type Circle = Vec<(usize, usize, bool)>;

impl Graph {
    /// `has` says whether a session has something of an object that is in the way of a mode.
    fn new(sessions: &[SessionView], has: impl Fn(u64, Object, u8) -> bool) -> Graph {
        let of = |v: &SessionView| {
            let Some(wait) = &v.wait else { return Vec::new() };
            let mut edges = Vec::new();
            for (blocker, came_first) in &wait.on {
                let Some(at) = sessions.iter().position(|o| o.is(*blocker)) else { continue };
                // Whoever waits left its version before: what the other one said of it can be of before too.
                if wait.older.is_some_and(|older| !sessions[at].works_at(older)) {
                    continue;
                }
                // One that has the turn of an object in its range and still waits for the nodes has nothing yet.
                let asks = sessions[at].wait.as_ref().is_some_and(|w| w.object == wait.object);
                let nothing = || !has(sessions[at].session, wait.object, wait.mode);
                edges.push((at, *came_first || (asks && nothing())));
            }
            // Those who hold go first.
            edges.sort_by_key(|(_, soft)| *soft);
            edges
        };
        Graph(sessions.iter().map(of).collect())
    }

    /// The waits that go from a session back to itself.
    fn circle(&self, first: usize) -> Option<Circle> {
        let mut seen = vec![first];
        let mut path = vec![(first, 0)];
        while let Some((at, next)) = path.last_mut() {
            let Some((blocker, _)) = self.0[*at].get(*next) else {
                path.pop();
                continue;
            };
            *next += 1;
            if *blocker == first {
                let link = |(at, next): (usize, usize)| {
                    let (blocker, soft) = self.0[at][next - 1];
                    (at, blocker, soft)
                };
                return Some(path.into_iter().map(link).collect());
            }
            if !seen.contains(blocker) {
                seen.push(*blocker);
                path.push((*blocker, 0));
            }
        }
        None
    }

    /// The first session goes before the second one, which waits for it from now on.
    fn before(&self, first: usize, second: usize) -> Graph {
        let mut graph = self.clone();
        graph.0[first].retain(|(at, _)| *at != second);
        graph.0[second].retain(|(at, _)| *at != first);
        graph.0[second].insert(0, (first, false));
        graph
    }

    /// Which sessions have to go before which others for one, and those that were moved, to be in no circle. `None` if
    /// there is no way.
    fn untangle(&self, session: usize, moved: &mut Vec<(usize, usize)>) -> bool {
        let ends = moved.iter().flat_map(|(a, b)| [*a, *b]).chain([session]);
        let mut found: Option<Circle> = None;
        for at in ends {
            if let Some(circle) = self.circle(at) {
                if circle.iter().all(|(.., soft)| !soft) {
                    return false;
                }
                found = Some(circle);
            }
        }
        let Some(found) = found else { return true };
        // The farthest from the session is tried first.
        found.iter().rev().filter(|(.., soft)| *soft).any(|(first, second, _)| {
            moved.push((*first, *second));
            let done = self.before(*first, *second).untangle(session, moved);
            if !done {
                moved.pop();
            }
            done
        })
    }
}

/// The error of the session that finds a circle: `DeadLockReport`.
fn report(cluster: &dyn Cluster, sessions: &[SessionView], circle: &Circle) -> SqlError {
    let pids: Vec<i32> = circle.iter().map(|(at, ..)| sessions[*at].pid).collect();
    let mut error = described(sessions, circle);
    error.fields.running = cluster.running(&pids);
    error
}

/// The same as the client is told of it.
fn described(sessions: &[SessionView], circle: &Circle) -> SqlError {
    let line = |(at, blocker, _): &(usize, usize, bool)| {
        let (pid, next) = (sessions[*at].pid, sessions[*blocker].pid);
        let wait = sessions[*at].wait.as_ref()?;
        let (mode, object) = (mode_name(wait.mode), wait.object);
        Some(format!("Process {pid} waits for {mode} on {object}; blocked by process {next}."))
    };
    let lines: Vec<String> = circle.iter().filter_map(line).collect();
    SqlError::new(states::T_R_DEADLOCK_DETECTED, "deadlock detected")
        .detail(lines.join("\n"))
        .hint("See server log for query details.")
}

/// The place of a session that waits.
fn place(sessions: &[SessionView], session: u64) -> Option<usize> {
    sessions.iter().position(|v| v.session == session && v.wait.is_some())
}

/// Whether a session has something of an object that is in the way of a mode, among all the locks there are.
fn has(locks: &[(Object, Owner, u8)]) -> impl Fn(u64, Object, u8) -> bool + '_ {
    |session, object, mode| {
        let held = |(o, owner, m): &(Object, Owner, u8)| {
            *o == object && owner.session == session && conflict(*m, mode)
        };
        locks.iter().any(held)
    }
}

/// Looks at whether a session that waits is in a circle, and says what it has to do. Of two that find the same one at
/// once, the one of the highest number gives up.
///
/// # Errors
///
/// The statement was cancelled meanwhile.
pub fn look(cluster: &dyn Cluster, own: &Wait) -> SqlResult<Verdict> {
    let session = cluster.session();
    let before = cluster.sessions()?;
    let Some(me) = place(&before, session) else { return Ok(Verdict::Wait) };
    if Graph::new(&before, |_, _, _| false).circle(me).is_none() {
        return Ok(Verdict::Wait);
    }
    let graph = Graph::new(&before, has(&cluster.locks()?));
    let Some(found) = graph.circle(me) else { return Ok(Verdict::Wait) };
    let mut moved = Vec::new();
    if graph.untangle(me, &mut moved) {
        let of = |(first, second): (usize, usize)| {
            let object = before[first].wait.as_ref()?.object;
            Some((object, before[first].session, before[second].session))
        };
        return Ok(Verdict::Reorder(moved.into_iter().filter_map(of).collect()));
    }
    cluster.waiting(Some(Wait { dying: true, ..own.clone() }));
    let after = cluster.sessions()?;
    let now = |at: usize| after.iter().find(|a| a.session == before[at].session)?.wait.as_ref();
    let alive = |w: &Wait| Wait { dying: false, ..w.clone() };
    let same = |at: usize| Some(alive(now(at)?) == alive(before[at].wait.as_ref()?));
    let stands = found.iter().all(|(at, ..)| same(*at) == Some(true));
    let other = |at: usize| before[at].session < session && now(at).is_some_and(|w| w.dying);
    if !stands || found.iter().any(|(at, ..)| other(*at)) {
        cluster.waiting(Some(own.clone()));
        return Ok(Verdict::Wait);
    }
    Ok(Verdict::Die(report(cluster, &before, &found)))
}

/// The same for one that begins to wait for an object of which it has something already, with those who wait for that same
/// object: it goes before the first of them that waits for it, or gives up if that one has something in its way.
///
/// # Errors
///
/// The statement was cancelled meanwhile.
pub fn look_at_once(cluster: &dyn Cluster, own: &Wait) -> SqlResult<Verdict> {
    let session = cluster.session();
    let sessions = cluster.sessions()?;
    let locks = cluster.locks()?;
    let has = has(&locks);
    let Some(me) = place(&sessions, session) else { return Ok(Verdict::Wait) };
    for (at, view) in sessions.iter().enumerate().filter(|(at, _)| *at != me) {
        let Some(wait) = view.wait.as_ref().filter(|w| w.object == own.object) else { continue };
        if !has(session, own.object, wait.mode) {
            continue;
        }
        if has(view.session, own.object, own.mode) {
            let circle = vec![(me, at, false), (at, me, false)];
            return Ok(Verdict::Die(report(cluster, &sessions, &circle)));
        }
        if own.on.iter().any(|(b, _)| view.is(*b)) {
            return Ok(Verdict::Reorder(vec![(own.object, session, view.session)]));
        }
    }
    Ok(Verdict::Wait)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(session: u64, on: &[(Blocker, bool)]) -> SessionView {
        let wait = Wait {
            object: Object::Transaction { xid: 700 + session },
            mode: 5,
            on: on.to_vec(),
            since_ms: 1,
            dying: false,
            older: None,
        };
        SessionView {
            session,
            pid: 100 + session as i32,
            xid: Some(session + 10),
            virtual_xid: (session as i32, 1),
            in_transaction: true,
            wait: Some(wait),
            schema: Vec::new(),
        }
    }

    #[test]
    fn who_left_the_older_versions_is_in_the_way_of_no_change() {
        let mut views =
            [view(1, &[(Blocker::Session(2), false)]), view(2, &[(Blocker::Session(1), false)])];
        if let Some(wait) = &mut views[0].wait {
            wait.older = Some((Oid(5), 9));
        }
        let circle = |views: &[SessionView]| Graph::new(views, |_, _, _| false).circle(0).is_some();
        for (schema, is_one) in [
            (vec![], false),
            (vec![(Oid(5), 9)], false),
            (vec![(Oid(6), 8)], false),
            (vec![(Oid(5), 8)], true),
        ] {
            views[1].schema = schema;
            assert_eq!(circle(&views), is_one, "{:?}", views[1].schema);
        }
    }

    #[test]
    fn a_circle_is_told_from_who_finds_it() {
        let ended = (Blocker::Session(99), false);
        let views = [
            view(1, &[ended, (Blocker::Xid(12), false)]),
            view(2, &[(Blocker::Session(4), false), (Blocker::Session(3), false)]),
            view(3, &[(Blocker::Xid(11), false)]),
            view(4, &[]),
        ];
        let e = described(&views, &Graph::new(&views, |_, _, _| false).circle(1).unwrap());
        assert_eq!(e.message, "deadlock detected");
        assert_eq!(
            e.fields.detail.unwrap(),
            "Process 102 waits for ShareLock on transaction 702; blocked by process 103.\n\
             Process 103 waits for ShareLock on transaction 703; blocked by process 101.\n\
             Process 101 waits for ShareLock on transaction 701; blocked by process 102."
        );
        assert!(Graph::new(&views[..2], |_, _, _| false).circle(0).is_none());
        assert!(Graph::new(&views, |_, _, _| false).circle(3).is_none());
    }

    /// Those who only came first change places: the farthest one first, and another if that does not do.
    #[test]
    fn nobody_gives_up_if_someone_can_go_before() {
        let untangle = |edges: &[&[Edge]]| {
            let mut moved = Vec::new();
            let graph = Graph(edges.iter().map(|e| e.to_vec()).collect());
            graph.untangle(0, &mut moved).then_some(moved)
        };
        assert_eq!(untangle(&[&[(1, true)], &[(2, false)], &[]]), Some(vec![]));
        let two: [&[Edge]; 4] = [&[(1, true)], &[(2, false)], &[(3, true)], &[(0, false)]];
        assert_eq!(untangle(&two), Some(vec![(2, 3)]));
        // The last one waits for the third anyway.
        let other: [&[Edge]; 4] =
            [&[(1, true)], &[(2, false)], &[(3, true)], &[(0, false), (2, false)]];
        assert_eq!(untangle(&other), Some(vec![(2, 3)]));
        let back: [&[Edge]; 4] =
            [&[(1, true)], &[(2, false)], &[(3, true), (0, false)], &[(0, false)]];
        assert_eq!(untangle(&back), Some(vec![(2, 3), (0, 1)]));
        assert_eq!(untangle(&[&[(1, false)], &[(0, false)]]), None);
    }

    /// Who has the turn of an object but waits for others in the nodes only came first, if it has nothing of it.
    #[test]
    fn who_waits_for_the_same_has_nothing_yet() {
        let object = Object::Transaction { xid: 1 };
        let mut views = [view(1, &[(Blocker::Session(2), false)]), view(2, &[])];
        for v in &mut views {
            v.wait.as_mut().unwrap().object = object;
        }
        assert_eq!(Graph::new(&views, |_, _, _| false).0[0], [(1, true)]);
        assert_eq!(Graph::new(&views, |session, _, _| session == 2).0[0], [(1, false)]);
    }
}
