//! What the sessions of the node leave for the others, behind one lock, as the server keeps it.

use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use teseladb_rel_core::{Oid, SqlResult};
use teseladb_rel_session::channel::Stop;
use teseladb_rel_session::node::{Activity, Answer, Ask, Peers, Reach, Sessions};
use teseladb_rel_session::start::{Of, Site};
use teseladb_sqlwire::rel::hba::{self, Rule};

const RULES: &str = "host all all 127.0.0.1/32 trust";

pub fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    // A session that broke leaves whole what it has here: each change is one call.
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the others leave for a session.
#[derive(Default)]
pub struct Bell {
    pub stop: Mutex<Stop>,
    /// Whether there are notifications for it.
    pub called: Mutex<bool>,
}

/// How a session is reached from another.
#[derive(Clone)]
pub struct Rope(pub Arc<Bell>);

impl Reach for Rope {
    fn stop(&self, why: Stop) {
        let mut stop = lock(&self.0.stop);
        *stop = (*stop).max(why);
    }
}

/// The databases whose schema is about to change, for a core that has not looked yet.
pub type Told = Arc<Mutex<Vec<Oid>>>;

/// The only node.
#[derive(Clone)]
pub struct Crew {
    pub sessions: Arc<Mutex<Sessions<Rope>>>,
    pub cores: Arc<Mutex<Vec<Told>>>,
}

impl Crew {
    pub fn new() -> Crew {
        let sessions = Arc::new(Mutex::new(Sessions::new(1, 0)));
        Crew { sessions, cores: Arc::default() }
    }

    fn answer(&self, ask: &Ask) -> Answer {
        let mut sessions = lock(&self.sessions);
        let answer = sessions.answer(ask, 0);
        match ask {
            Ask::Changing(database) => {
                lock(&self.cores).iter().for_each(|told| lock(told).push(*database));
            }
            Ask::Notified(database, _) => {
                let listeners: Vec<i32> = sessions.listeners(*database).collect();
                for rope in listeners.iter().filter_map(|b| sessions.reach(*b)) {
                    *lock(&rope.0.called) = true;
                }
            }
            _ => {}
        }
        answer
    }
}

impl Peers for Crew {
    fn ask(&self, ask: &Ask) -> SqlResult<Vec<Answer>> {
        Ok(vec![self.answer(ask)])
    }
    fn tell(&self, ask: &Ask) {
        self.answer(ask);
    }
    fn changes(&self, database: Oid) -> u64 {
        lock(&self.sessions).changes(database)
    }
    fn notified(&self, database: Oid) -> u64 {
        lock(&self.sessions).notified(database)
    }
    fn woken(&self, since: u64) -> (u64, Vec<Oid>) {
        lock(&self.sessions).woken(since)
    }
    fn hear(&self, database: Oid, backend: i32, from: Option<u64>) {
        lock(&self.sessions).hear(database, backend, from);
    }
    fn note(&self, backend: i32, change: &mut dyn FnMut(&mut Activity)) {
        lock(&self.sessions).note(backend, change);
    }
}

/// Who may come in: everybody of this machine.
pub struct House<'a> {
    pub crew: &'a Crew,
    /// The session that comes in.
    pub backend: i32,
}

impl Site for House<'_> {
    fn rules(&self) -> Vec<Rule> {
        hba::parse(RULES, "rules").expect("the rules")
    }
    fn connections(&self, of: Of) -> SqlResult<i64> {
        Ok(if let Answer::Count(n) = self.crew.answer(&Ask::Count(of)) { n } else { 0 })
    }
    fn count(&self, role: Oid, database: Oid) -> SqlResult<()> {
        lock(&self.crew.sessions).note(self.backend, |a| (a.user, a.database) = (role, database));
        Ok(())
    }
    fn places(&self) -> i64 {
        100
    }
    fn is_at(&self, _: IpAddr, _: &str) -> bool {
        false
    }
    fn interfaces(&self) -> Vec<(IpAddr, u8)> {
        Vec::new()
    }
    fn check_directory(&self, _: &Rule, _: &str, _: &str) -> SqlResult<bool> {
        Ok(false)
    }
    fn check_token(&self, _: &Rule, _: &str, _: &str) -> SqlResult<bool> {
        Ok(false)
    }
}
