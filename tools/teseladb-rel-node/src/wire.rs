//! A thread with the services of a core, which serves one connection after another.

use std::cell::{Cell, RefCell};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpStream};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use teseladb_rel_catalog::bootstrap::{Initial, initial};
use teseladb_rel_core::server_file::ServerPrograms;
use teseladb_rel_core::{Env, FnTable, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::explain::{Explaining, MemoryUse};
use teseladb_rel_session::channel::{self, Channel, Moment, Port, Stop};
use teseladb_rel_session::dispatch::{self, Flow};
use teseladb_rel_session::node::leases::Seat;
use teseladb_rel_session::node::{Answer, Ask, Peers, activity};
use teseladb_rel_session::start::{Client, Login, Progress};
use teseladb_rel_session::wiring::{self, Core, Place};
use teseladb_rel_session::{crew, notify};
use teseladb_rel_txn::deadlock::{SessionView, Wait};
use teseladb_rel_txn::port::Cluster;
use teseladb_rel_txn::service::Txns;
use teseladb_sqlwire::rel::PROTOCOL_3_0;
use teseladb_sqlwire::rel::cancel::{BackendId, CancelKey, LONG_KEY};
use teseladb_sqlwire::rel::frame::{Frames, Message};
use teseladb_sqlwire::rel::start::{Start, Startup, Step};

use super::crew::{Boxes, Job};
use super::files;
use super::peers::{Bell, Crew, House, Rope, Told, lock};
use super::remote::{Line, Still, Watch};

/// Where the keys of the ranges in memory begin.
const ROOT: &[u8] = b"\x01";
/// The seconds from 1970 to 2000.
const EPOCH: u64 = 946_684_800;

/// The moment of the clock of the ranges, as the sessions count it.
pub fn moment(line: &Line) -> i64 {
    (line.wall().saturating_sub(EPOCH * 1_000) * 1_000).cast_signed()
}

/// The stack of a thread, and what a session is told that it has of it.
pub const STACK: usize = 80 << 20;
const DEPTH: usize = 64 << 20;
/// How long a session waits for its client before it looks whether there is something else for it.
const PAUSE: Duration = Duration::from_millis(5);
/// Every how many milliseconds a core renews its leases, and a session says that its transaction goes on.
const RENEWS: u64 = 1_000;
const BEATS: u64 = 500;

thread_local! {
    /// The address the stack of the thread starts at.
    static STACK_START: Cell<usize> = const { Cell::new(0) };
}

/// The services of a thread.
pub struct Desk {
    core: Core,
    /// The functions of a server and those of the library of the regression tests.
    functions: Rc<FnTable>,
    crew: Crew,
    line: Line,
    boxes: Boxes,
    told: Told,
    renewed: Cell<u64>,
    /// Whether it is looking after them now: what it asks for waits too.
    looking: Cell<bool>,
}

impl Desk {
    /// The services of a thread that serves clients. The first one makes the catalogs.
    pub fn of_clients(line: Line, crew: Crew, number: u64, boxes: Boxes) -> Rc<Desk> {
        let initial = initial().expect("the catalogs");
        let desk = Desk::new(line, crew, number, boxes, &initial);
        if number == 0 {
            desk.found(&initial);
        }
        desk
    }

    /// Those of one that works for the statements of others.
    pub fn of_worker(line: Line, crew: Crew, number: u64, boxes: Boxes) -> Rc<Desk> {
        Desk::new(line, crew, number, boxes, &initial().expect("the catalogs"))
    }

    /// The services of the core of a number.
    fn new(line: Line, crew: Crew, number: u64, boxes: Boxes, initial: &Initial) -> Rc<Desk> {
        let here = 0u8;
        STACK_START.set(std::ptr::from_ref(&here).addr());
        let place = Place {
            cluster: Rc::new(line.seat(Rc::new(Still))),
            peers: Rc::new(crew.clone()),
            seat: Seat { holder: 1 << 16 | number, run: 1 },
            root: [ROOT, b"~"].concat(),
            files: files::FILES,
            programs: ServerPrograms::default(),
        };
        let core = Core::new(place, initial).expect("the services");
        let mut functions = wiring::functions();
        teseladb_rel_regress::register(&mut functions);
        let told = Told::default();
        lock(&crew.cores).push(told.clone());
        let renewed = Cell::new(line.wall());
        Rc::new(Desk {
            core,
            functions: Rc::new(functions),
            crew,
            line,
            boxes,
            told,
            renewed,
            looking: Cell::new(false),
        })
    }

    fn wire(self: &Rc<Self>, stream: Option<TcpStream>, backend: i32, bell: Arc<Bell>) -> Wire {
        Wire {
            desk: self.clone(),
            stream: RefCell::new(stream),
            frames: RefCell::default(),
            backend,
            random: Cell::new(0x9e37_79b9_7f4a_7c15 ^ u64::from(backend.unsigned_abs())),
            bell,
            channel: RefCell::default(),
        }
    }

    /// Makes the catalogs.
    fn found(self: &Rc<Self>, initial: &Initial) {
        let port = Rc::new(self.wire(None, 1, Arc::default()));
        let cluster = Rc::new(self.line.seat(Rc::new(Still)));
        self.core.found(initial, cluster, port).expect("the catalogs");
    }

    /// What a core does from time to time and when the schema of a database is about to change.
    fn look_after(self: &Rc<Self>) {
        if self.looking.replace(true) {
            return;
        }
        self.look();
        self.looking.set(false);
    }

    fn look(self: &Rc<Self>) {
        let told = std::mem::take(&mut *lock(&self.told));
        let renews = self.line.wall() >= self.renewed.get() + RENEWS;
        if told.is_empty() && !renews {
            return;
        }
        if renews {
            self.renewed.set(self.line.wall());
        }
        let port = Rc::new(self.wire(None, 1, Arc::default()));
        let (mut s, _) = self.core.session(Rc::new(self.line.seat(Rc::new(Still))), port);
        let leases = self.core.leases();
        let mut done: SqlResult<()> = told.iter().try_for_each(|ask| leases.told(&mut s, ask));
        if renews {
            done = done.and_then(|()| leases.renew(&mut s));
        }
        if let Err(e) = done {
            eprintln!("the leases: {e:?}");
        }
    }

    /// A connection from its first byte to its last.
    fn serve(self: &Rc<Self>, stream: TcpStream) {
        stream.set_nonblocking(false).expect("a socket that waits");
        stream.set_nodelay(true).expect("a socket that sends at once");
        stream.set_read_timeout(Some(PAUSE)).expect("a socket that waits a little");
        let bell = Arc::new(Bell::default());
        let rope = Rope(bell.clone());
        let started = moment(&self.line);
        let mut sessions = lock(&self.crew.sessions);
        let backend = sessions.enter(PROTOCOL_3_0, [7; LONG_KEY], rope).backend.0;
        sessions.note(backend, |a| a.started = started);
        drop(sessions);
        let wire = Rc::new(self.wire(Some(stream), backend, bell));
        match wire.started() {
            Some(startup) => self.converse(&wire, startup),
            None => lock(&self.crew.sessions).leave(backend),
        }
    }

    /// The next thing the thread is given, `None` if nothing more will come. Meanwhile it looks after its leases: whoever
    /// changes the schema waits for them.
    pub fn next_of<T>(self: &Rc<Self>, given: &Receiver<T>) -> Option<T> {
        loop {
            match given.recv_timeout(PAUSE) {
                Ok(next) => return Some(next),
                Err(RecvTimeoutError::Timeout) => self.look_after(),
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    /// Does the work of a session that works for the statement of another one.
    pub fn work(self: &Rc<Self>, job: Job) {
        let wire = Rc::new(self.wire(None, job.backend, job.bell));
        let (mut session, _) = self.session(&wire);
        let done = crew::work(&mut session, Rc::new(self.boxes.clone()), job.own, &job.terms);
        if let Err(e) = done
            && e.code != states::QUERY_CANCELED
        {
            eprintln!("a worker: {e:?}");
        }
        self.end(&wire, &mut session);
    }

    /// The session of a wire.
    fn session(self: &Rc<Self>, wire: &Rc<Wire>) -> (Session, Rc<Txns>) {
        let remote = Rc::new(self.line.seat(wire.clone()));
        let (number, backend) = (remote.session(), wire.backend);
        remote.job(move |c| c.view(number, |v| v.pid = backend));
        let (session, txns) = self.core.session(remote, wire.clone());
        let mut session = session.with_functions(self.functions.clone());
        session.slot::<Explaining>().memory = memory_use;
        let channel = channel::of(&mut session).expect("the client");
        wire.channel.replace(Rc::downgrade(&channel));
        (session, txns)
    }

    fn end(&self, wire: &Wire, s: &mut Session) {
        // Nothing stops what it undoes.
        wire.channel.replace(Weak::new());
        if let Err(e) = dispatch::end(s) {
            eprintln!("{e:?}");
        }
        lock(&self.crew.sessions).leave(wire.backend);
    }

    fn converse(self: &Rc<Self>, wire: &Rc<Wire>, startup: Startup) {
        let (mut session, txns) = self.session(wire);
        let s = &mut session;
        crew::attach(s, Rc::new(self.boxes.clone()));
        let channel = channel::of(s).expect("the client");
        let key = CancelKey::new(BackendId(wire.backend), startup.protocol, [7; LONG_KEY]);
        let address = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let client = Client { address, ..Client::default() };
        let house = House { crew: &self.crew, backend: wire.backend };
        let ended = match Login::new(startup, key).begin(s, &house, client) {
            Ok(Progress::Ready) => wire.talk(s, &txns),
            Ok(Progress::Wait) => Ok(()),
            Err(e) => Err(e),
        };
        if let Err(e) = ended {
            // The client may be gone.
            let _ = channel.error(s, &e).and_then(|()| channel.flush(s));
        }
        self.end(wire, s);
    }
}

/// The memory of the process, which is counted by pages: what is in use and what was taken are the same. The tool of the
/// system says it in the same way in all those this node runs in.
fn memory_use(_: &mut Session) -> SqlResult<MemoryUse> {
    let failed = |e: &dyn std::fmt::Display| {
        SqlError::internal(format!("cannot read the memory of the node: {e}"))
    };
    let mut asks = std::process::Command::new("ps");
    asks.args(["-o", "rss=", "-p", &std::process::id().to_string()]);
    let said = asks.output().map_err(|e| failed(&e))?.stdout;
    let kilobytes = String::from_utf8_lossy(&said).trim().parse::<u64>().map_err(|e| failed(&e))?;
    let bytes = kilobytes * 1024;
    Ok(MemoryUse { used: bytes, allocated: bytes })
}

/// What the thread has used of its stack.
#[inline(never)]
fn stack_used() -> usize {
    let here = 0u8;
    STACK_START.get().abs_diff(std::ptr::from_ref(std::hint::black_box(&here)).addr())
}

/// A connection.
struct Wire {
    desk: Rc<Desk>,
    stream: RefCell<Option<TcpStream>>,
    frames: RefCell<Frames>,
    backend: i32,
    random: Cell<u64>,
    bell: Arc<Bell>,
    channel: RefCell<Weak<Channel>>,
}

/// What came of reading.
enum Came {
    More,
    Nothing,
    Gone,
}

impl Wire {
    /// Reads what there is, waiting a little.
    fn fill(&self) -> Came {
        let mut bytes = [0; 1 << 16];
        let read = match self.stream.borrow_mut().as_mut() {
            Some(stream) => stream.read(&mut bytes),
            None => return Came::Gone,
        };
        match read {
            Ok(0) => Came::Gone,
            Ok(n) => {
                self.frames.borrow_mut().push(&bytes[..n]);
                Came::More
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                self.desk.look_after();
                Came::Nothing
            }
            Err(_) => Came::Gone,
        }
    }

    fn put(&self, bytes: &[u8]) {
        let mut stream = self.stream.borrow_mut();
        if stream.as_mut().is_some_and(|stream| stream.write_all(bytes).is_err()) {
            // Its statement stops when it looks.
            *lock(&self.bell.stop) = Stop::ClientGone;
        }
    }

    fn started(&self) -> Option<Startup> {
        let mut start = Start::new(false);
        loop {
            let mut out = Vec::new();
            let step = start.receive(&mut self.frames.borrow_mut(), &mut out);
            self.put(&out);
            match step {
                Ok(Step::Started(startup)) => return Some(*startup),
                Ok(Step::Wait) if !matches!(self.fill(), Came::Gone) => {}
                Ok(Step::Cancel(key)) => {
                    self.desk.crew.tell(&Ask::Cancel(key));
                    return None;
                }
                _ => return None,
            }
        }
    }

    /// Serves the messages of the client until it goes. Meanwhile its transaction goes on.
    fn talk(&self, s: &mut Session, txns: &Txns) -> SqlResult<()> {
        let mut beat = self.desk.line.wall();
        let mut idle = self.idle(s);
        loop {
            let message = self.frames.borrow_mut().read()?;
            if let Some(message) = message {
                self.forget_cancel();
                channel::of(s)?.forget_cancel();
                if matches!(dispatch::handle(s, &message), Flow::End) {
                    return Ok(());
                }
                idle = self.idle(s);
                continue;
            }
            if matches!(self.fill(), Came::Gone) {
                return Ok(());
            }
            if *lock(&self.bell.stop) == Stop::Terminate {
                channel::of(s)?.check()?;
            }
            if std::mem::take(&mut *lock(&self.bell.called)) {
                let fatal = |e| SqlError { severity: Severity::Fatal, ..e };
                notify::deliver_now(s).map_err(fatal)?;
            }
            let wall = self.desk.line.wall();
            if wall >= beat + BEATS {
                beat = wall;
                // Whoever undid it leaves it told: the next statement fails.
                let _ = txns.beat(s);
            }
            if let Some((_, e)) = idle.take_if(|(at, _)| self.now() >= *at) {
                if matches!(dispatch::waited(s, &e), Flow::End) {
                    return Ok(());
                }
                idle = self.idle(s);
            }
        }
    }

    /// Forgets a cancellation that came when no statement was running and that no turn has taken to the channel yet.
    fn forget_cancel(&self) {
        let mut stop = lock(&self.bell.stop);
        if *stop == Stop::Cancel {
            *stop = Stop::No;
        }
    }

    /// Until when the session may wait for its client, and why no longer.
    fn idle(&self, s: &mut Session) -> Option<(i64, SqlError)> {
        dispatch::idle_limit(s).map(|(micros, e)| (self.now() + micros, e))
    }
}

impl Watch for Wire {
    fn check(&self) -> SqlResult<()> {
        self.turn();
        let channel = self.channel.borrow().upgrade();
        channel.map_or(Ok(()), |c| c.check())
    }
    fn waiting(&self, wait: Option<Wait>) {
        lock(&self.desk.crew.sessions).waiting(self.backend, wait, self.desk.line.wall());
    }
    fn running(&self, pids: &[i32]) -> Vec<(i32, String)> {
        activity::statements(&self.desk.crew, pids)
    }
    fn told(&self) -> Vec<SessionView> {
        match lock(&self.desk.crew.sessions).answer(&Ask::Waits, 0) {
            Answer::Waits(views) => views,
            other => panic!("unexpected answer {other:?}"),
        }
    }
}

impl Port for Wire {
    fn backend(&self) -> i32 {
        self.backend
    }
    fn send(&self, bytes: &mut Vec<u8>) -> SqlResult<()> {
        self.put(bytes);
        bytes.clear();
        Ok(())
    }
    fn receive(&self) -> SqlResult<Option<Message>> {
        loop {
            if let Some(message) = self.frames.borrow_mut().read()? {
                return Ok(Some(message));
            }
            match self.fill() {
                Came::Gone => return Ok(None),
                Came::More => {}
                Came::Nothing => Watch::check(self)?,
            }
        }
    }
    fn now(&self) -> i64 {
        // The clock of the ranges, so that nothing that a session promises in time runs out before it is its time.
        moment(&self.desk.line)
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
        std::thread::sleep(Duration::from_micros(micros.min(1_000)));
    }
    fn turn(&self) {
        // A statement can wait for longer than a lease lasts.
        self.desk.look_after();
        let why = std::mem::take(&mut *lock(&self.bell.stop));
        if why != Stop::No
            && let Some(channel) = self.channel.borrow().upgrade()
        {
            channel.stop(why);
        }
    }
    fn stack_left(&self) -> usize {
        DEPTH.saturating_sub(stack_used())
    }
    fn stack_used(&self) -> Option<usize> {
        Some(stack_used())
    }
    fn log(&self, message: &SqlError) {
        eprintln!("{message:?}");
    }
    fn settings(&self, _: Moment) -> Vec<(String, String)> {
        // The regression tests of the reference prepare transactions.
        let mut settings = vec![("max_prepared_transactions".to_owned(), "10".to_owned())];
        // Those given to the node after its port.
        let given = std::env::args().skip(2);
        settings.extend(given.filter_map(|a| a.split_once('=').map(|(n, v)| (n.into(), v.into()))));
        settings
    }
    fn settings_version(&self) -> u64 {
        0
    }
    fn alter_system(&self, _: Option<&str>, _: Option<&str>) -> SqlResult<()> {
        Ok(())
    }
}

/// A thread that serves the connections it is given, one after another.
pub fn serve(desk: &Rc<Desk>, streams: &Receiver<TcpStream>, busy: &AtomicBool) {
    while let Some(stream) = desk.next_of(streams) {
        desk.serve(stream);
        busy.store(false, Ordering::Release);
    }
}
