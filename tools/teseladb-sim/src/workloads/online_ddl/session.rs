//! What a session of `online-ddl` runs on its thread: a core of a node with one session, which takes the text of its
//! statements from the simulator and gives it back what a client would read.

use core::net::{IpAddr, Ipv4Addr};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_rel_catalog::bootstrap::{Initial, initial};
use teseladb_rel_catalog::lease::Notices;
use teseladb_rel_core::server_file::{ServerFiles, ServerPrograms};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_session::channel::{self, Moment, Port};
use teseladb_rel_session::dispatch::{self, Flow};
use teseladb_rel_session::node::leases::{Seat, clean};
use teseladb_rel_session::node::{Ask, Peers};
use teseladb_rel_session::start::{Client, Login, Of, Progress, Site};
use teseladb_rel_session::wiring::{Core, Place};
use teseladb_rel_txn::port::Cluster;
use teseladb_rel_txn::service::Txns;
use teseladb_sqlwire::rel::PROTOCOL_3_0;
use teseladb_sqlwire::rel::cancel::{BackendId, CancelKey, LONG_KEY};
use teseladb_sqlwire::rel::frame::Message;
use teseladb_sqlwire::rel::hba::{self, Rule};
use teseladb_sqlwire::rel::start::{Replication, Startup};

use crate::workloads::rel_cluster::driver::LATE_MS;
use crate::workloads::rel_cluster::remote::Remote;

/// Where what the nodes share is kept.
const ROOT: &[u8] = b"\x01~";
/// The database of the sessions.
pub const DATABASE: Oid = Oid(5);
/// Those whose schema a session uses: its own and that of the shared catalogs.
pub const SCHEMAS: [Oid; 2] = [Oid::INVALID, DATABASE];
/// The milliseconds from 1970 to 2000.
const EPOCH_MS: i64 = 946_684_800_000;
/// How long a session thinks at most without looking at its leases, in milliseconds.
const SLICE_MS: u64 = 50;
/// How long a range has to do what a session asks for: far less than in the server, so that a core that comes back gives
/// back the leases it had long before a run ends.
pub const DEADLINE_MS: u64 = 1_500;
/// How often a core renews its leases, in microseconds.
pub const RENEWS: i64 = 1_000_000;
const RULES: &str = "host all all 127.0.0.1/32 trust";

/// A step of a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Work {
    /// A statement.
    Sql(String),
    /// Nothing for some milliseconds.
    Think(u64),
}

/// What a session does next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Makes the cluster, if nobody did.
    Found,
    /// Runs statements until one fails, and then ends the transaction it left.
    Run(Vec<Work>),
    /// Looks at the leases of its core.
    Tend,
}

/// An error, as a client reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Failure {
    pub code: String,
    pub message: String,
}

/// The rows of a statement.
pub type Rows = Vec<Vec<Option<String>>>;

/// What a session tells before it asks for its next plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Report {
    /// Its first one.
    New,
    /// It looked at its leases.
    Tended,
    /// Whether the cluster is made.
    Founded(Result<(), Failure>),
    /// The rows of each statement that ended, and why the next one did not.
    Ran(Vec<Rows>, Option<Failure>),
}

fn failure(e: &SqlError) -> Failure {
    Failure { code: format!("{:?}", e.code), message: e.message.to_string() }
}

/// The client of the session.
struct Wire {
    remote: Rc<Remote<Plan, Report>>,
    out: RefCell<Vec<u8>>,
    random: Cell<u64>,
    desk: RefCell<Weak<Desk>>,
}

impl Port for Wire {
    fn backend(&self) -> i32 {
        self.remote.who.backend
    }
    fn send(&self, bytes: &mut Vec<u8>) -> SqlResult<()> {
        self.out.borrow_mut().append(bytes);
        Ok(())
    }
    fn receive(&self) -> SqlResult<Option<Message>> {
        Ok(None)
    }
    fn now(&self) -> i64 {
        (self.remote.now().physical.cast_signed() - EPOCH_MS) * 1_000
    }
    fn random(&self) -> u64 {
        let mut x = self.random.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.random.set(x);
        x
    }
    fn sleep(&self, micros: u64) {
        // A session that is closed ends when it looks whether it is stopping.
        let _ = self.remote.sleep_ms(micros.div_ceil(1_000).max(1));
    }
    fn turn(&self) {
        // A statement can wait for what waits for the leases of its core.
        if let Some(desk) = self.desk.borrow().upgrade() {
            desk.tend();
        }
    }
    fn is_stopping(&self) -> bool {
        self.remote.is_closed()
    }
    fn stack_left(&self) -> usize {
        self.remote.stack_left()
    }
    fn log(&self, _: &SqlError) {}
    fn settings(&self, _: Moment) -> Vec<(String, String)> {
        Vec::new()
    }
    fn settings_version(&self) -> u64 {
        0
    }
    fn alter_system(&self, _: Option<&str>, _: Option<&str>) -> SqlResult<()> {
        Ok(())
    }
}

/// The node, for who comes in: it lets everybody.
struct House(Rc<Remote<Plan, Report>>);

impl Site for House {
    fn rules(&self) -> Vec<Rule> {
        hba::parse(RULES, "rules").unwrap_or_default()
    }
    fn connections(&self, _: Of) -> SqlResult<i64> {
        Ok(1)
    }
    fn count(&self, role: Oid, database: Oid) -> SqlResult<()> {
        // Who changes an index waits for the transactions of its database.
        self.0.note(self.0.who.backend, &mut |a| (a.user, a.database) = (role, database));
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

/// A core, and what a node does in it while its sessions work.
struct Desk {
    remote: Rc<Remote<Plan, Report>>,
    wire: Rc<Wire>,
    core: Core,
    /// The one that tends the leases.
    own: RefCell<Session>,
    /// What the node had been told of each schema when this core last looked.
    seen: Cell<[Notices; 2]>,
    renewed: Cell<i64>,
    /// When it began.
    began: i64,
    /// Whether the leases of who had this place before are given back.
    placed: Cell<bool>,
}

impl Desk {
    fn new(remote: Rc<Remote<Plan, Report>>, initial: &Initial) -> SqlResult<Rc<Desk>> {
        let random = Cell::new(0x9e37_79b9_7f4a_7c15 ^ remote.who.session);
        let (out, desk) = (RefCell::default(), RefCell::default());
        let wire = Rc::new(Wire { remote: remote.clone(), out, random, desk });
        let place = Place {
            cluster: remote.clone(),
            peers: remote.clone(),
            seat: Seat { holder: holder(&remote), run: remote.who.session },
            root: ROOT.to_vec(),
            files: ServerFiles::default(),
            programs: ServerPrograms::default(),
        };
        let core = Core::new(place, initial)?;
        let (own, _) = core.session(Rc::new(remote.aside()), wire.clone());
        let (began, seen) = (wire.now(), SCHEMAS.map(|d| remote.changes(d)));
        let renewed = Cell::new(began);
        let (own, seen, placed) = (RefCell::new(own), Cell::new(seen), Cell::new(false));
        let desk = Rc::new(Desk { remote, wire, core, own, seen, renewed, began, placed });
        desk.wire.desk.replace(Rc::downgrade(&desk));
        Ok(desk)
    }

    /// Looks after the leases, unless it is doing it: what that asks for waits too.
    fn tend(&self) {
        if let Ok(mut own) = self.own.try_borrow_mut() {
            // What it cannot do now is done the next time.
            let _ = self.look(&mut own);
        }
    }

    fn look(&self, own: &mut Session) -> SqlResult<()> {
        let leases = self.core.leases();
        // While a range can still do what who was here before asked for, a transaction of it may commit.
        let outlived =
            (self.wire.now() - self.began) / 1_000 > (DEADLINE_MS + LATE_MS).cast_signed();
        if outlived && !self.placed.get() {
            let (cluster, mine): (Rc<dyn Cluster>, _) = (self.remote.clone(), holder(&self.remote));
            clean(&cluster, ROOT, self.remote.who.session, &|holder| holder == mine)?;
            self.placed.set(true);
        }
        for (at, database) in SCHEMAS.into_iter().enumerate() {
            let (told, mut seen) = (self.remote.changes(database), self.seen.get());
            let before = std::mem::replace(&mut seen[at], told);
            if told.count != before.count {
                leases.told(own, &Ask::Changing(database, told.version))?;
            }
            if told.committed != before.committed {
                leases.told(own, &Ask::Changed(database, told.committed))?;
            }
            self.seen.set(seen);
        }
        if self.wire.now() - self.renewed.get() >= RENEWS {
            leases.renew(own)?;
            self.renewed.set(self.wire.now());
        }
        Ok(())
    }
}

/// The number of a core is of its seat: who takes it gives back the leases of who had it before.
fn holder(remote: &Remote<Plan, Report>) -> u64 {
    remote.who.seat as u64 + 1
}

/// The session of a client in a core, once it is in.
struct Node {
    desk: Rc<Desk>,
    session: Option<(Session, Rc<Txns>)>,
}

impl Node {
    fn enter(&mut self) -> Result<(), Failure> {
        let Desk { core, remote, wire, .. } = &*self.desk;
        let (mut session, txns) = core.session(remote.clone(), wire.clone());
        let startup = Startup {
            protocol: PROTOCOL_3_0,
            user: PRODUCT_LOWER.to_owned(),
            database: PRODUCT_LOWER.to_owned(),
            options: None,
            settings: Vec::new(),
            replication: Replication::default(),
        };
        let backend = BackendId(remote.who.backend);
        let key = CancelKey::new(backend, startup.protocol, [7; LONG_KEY]);
        let address = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let client = Client { address, ..Client::default() };
        let entered = Login::new(startup, key).begin(&mut session, &House(remote.clone()), client);
        wire.out.borrow_mut().clear();
        match entered {
            Ok(Progress::Ready) => {
                self.session = Some((session, txns));
                Ok(())
            }
            Ok(Progress::Wait) => Err(Failure::default()),
            Err(e) => Err(failure(&e)),
        }
    }

    /// Sends a statement and reads what comes back.
    fn send(&mut self, text: &str) -> Result<Rows, Failure> {
        if self.session.is_none() {
            self.enter()?;
        }
        let Some((s, _)) = self.session.as_mut() else { return Err(Failure::default()) };
        let body = [text.as_bytes(), b"\0"].concat();
        let flow = dispatch::handle(s, &Message { tag: b'Q', body });
        let flushed = channel::of(s).and_then(|channel| channel.flush(s));
        if matches!(flow, Flow::End) || flushed.is_err() {
            self.session = None;
        }
        read(&self.desk.wire.out.take())
    }

    fn run(&mut self, works: &[Work]) -> Report {
        let mut done = Vec::new();
        for work in works {
            self.desk.tend();
            match work {
                Work::Sql(text) => match self.send(text) {
                    Ok(rows) => done.push(rows),
                    Err(e) => {
                        let _ = self.send("rollback");
                        return Report::Ran(done, Some(e));
                    }
                },
                Work::Think(ms) => {
                    for _ in 0..ms.div_ceil(SLICE_MS) {
                        let _ = self.desk.remote.sleep_ms((*ms).min(SLICE_MS));
                        self.desk.tend();
                        if let Some((s, txns)) = self.session.as_mut() {
                            // Whoever undid it leaves it told: the next statement fails.
                            let _ = txns.beat(s);
                        }
                    }
                }
            }
        }
        Report::Ran(done, None)
    }
}

/// What a client reads: the rows until the node is ready for more, or the error.
fn read(mut bytes: &[u8]) -> Result<Rows, Failure> {
    let (mut rows, mut failed) = (Vec::new(), None);
    while let Some((head, rest)) = bytes.split_first_chunk::<5>() {
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        let (body, after) = rest.split_at(len.saturating_sub(4).min(rest.len()));
        match head[0] {
            b'D' => rows.push(row(body)),
            b'E' => {
                let field = |tag: u8| {
                    let mut fields = body.split(|b| *b == 0);
                    let found = fields.find_map(|f| f.strip_prefix(&[tag]));
                    found.map(|f| String::from_utf8_lossy(f).into_owned()).unwrap_or_default()
                };
                failed = Some(Failure { code: field(b'C'), message: field(b'M') });
            }
            _ => {}
        }
        bytes = after;
    }
    failed.map_or(Ok(rows), Err)
}

fn row(body: &[u8]) -> Vec<Option<String>> {
    let mut rest = body.get(2..).unwrap_or_default();
    let mut values = Vec::new();
    while let Some((len, after)) = rest.split_first_chunk::<4>() {
        rest = after;
        values.push(usize::try_from(i32::from_be_bytes(*len)).ok().map(|len| {
            let (value, after) = rest.split_at(len.min(rest.len()));
            rest = after;
            String::from_utf8_lossy(value).into_owned()
        }));
    }
    values
}

/// Runs what the simulator plans until it closes the session.
pub fn body(remote: Remote<Plan, Report>) {
    let remote = Rc::new(remote);
    let initial = initial().expect("the catalogs of a new cluster");
    let desk = Desk::new(remote.clone(), &initial).expect("the services of a core");
    let mut node = Node { desk: desk.clone(), session: None };
    let mut report = Report::New;
    while let Some(plan) = remote.next(report) {
        report = match plan {
            Plan::Found => {
                let found = desk.core.found(&initial, remote.clone(), desk.wire.clone());
                Report::Founded(found.map(drop).map_err(|e| failure(&e)))
            }
            Plan::Run(works) => node.run(&works),
            Plan::Tend => {
                desk.tend();
                Report::Tended
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use teseladb_rel_core::services::Env;
    use teseladb_rel_core::states;
    use teseladb_rel_session::channel::Channel;

    use super::*;
    use crate::sql_session::{SimSession, Step};
    use crate::workloads::rel_cluster::remote::{Question, Who};

    #[test]
    fn a_session_that_is_closed_ends_what_it_waits_for() {
        let (told, heard) = mpsc::channel();
        let (session, step) = SimSession::start(1 << 20, move |link| {
            let who = Who { session: 1, backend: 1, seat: 0 };
            let remote = Rc::new(Remote::new(link, who, Vec::new(), 0));
            let (random, desk) = (Cell::new(1), RefCell::default());
            let wire = Wire { remote: remote.clone(), out: RefCell::default(), random, desk };
            let waited = Channel::new(Rc::new(wire)).sleep(3_600_000_000);
            // What it undoes waits too, and its hour comes with nobody to tell it.
            let before = remote.now().physical;
            let _ = remote.sleep_ms(5);
            told.send((waited.map_err(|e| e.code), remote.now().physical - before)).unwrap();
        })
        .unwrap();
        assert!(matches!(step, Step::Ask(Question::Now)));
        drop(session);
        assert_eq!(heard.recv(), Ok((Err(states::ADMIN_SHUTDOWN), 5)));
    }
}
