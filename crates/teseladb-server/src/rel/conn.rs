//! A connection of the relational layer (036 FR-001, FR-009, FR-011): what its client sends and is sent, and the session
//! that answers it. Its messages run one by one in engine threads of its shard; between them it is only a task that waits.

use std::cell::{Cell, OnceCell, RefCell};
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use teseladb::engine::core::condition_variable::ConditionVariable;
use teseladb::engine::core::coroutine::make_coroutine;
use teseladb::engine::core::future::ExceptionPtr;
use teseladb::engine::core::iostream::{DataSink, DataSource};
use teseladb::engine::core::reactor::internal_misc::run_in_background;
use teseladb::engine::net::api::ConnectedSocket;
use teseladb_io::engine::wait::Waiter;
use teseladb_rel_core::remote::Network;
use teseladb_rel_core::{Env, Session, Severity, SqlError, SqlResult, SqlState, states};
use teseladb_rel_nodes::explain::Explaining;
use teseladb_rel_parse::lexer::without_values;
use teseladb_rel_session::channel::{self, Arrived, Channel, Moment, Port, Stop};
use teseladb_rel_session::dispatch::{self, Flow};
use teseladb_rel_session::start::{Client, Login, Progress};
use teseladb_rel_session::stat::{self, server};
use teseladb_rel_session::wiring::Core;
use teseladb_rel_session::{crew, notify, remote};
use teseladb_rel_txn::service::Txns;
use teseladb_sqlwire::rel::cancel::CancelKey;
use teseladb_sqlwire::rel::frame::{Frames, Message};
use teseladb_sqlwire::rel::start::Startup;

use super::audit::Trail;
use super::cluster::NodeCluster;
use super::crew::Boxes;
use super::listener::shut;
use super::models::NodeModels;
use super::outside;
use super::peers::NodePeers;
use super::side::{RUNNING, Side};
use super::site::{NodeFacts, NodeSite, memory_use};
use super::{dial, now, random};
use crate::shard_port::packet;
use crate::sql_thread;

/// How long a client has to prove who it is before its session says another thing.
pub(super) const LOGIN: Duration = Duration::from_secs(60);
/// The bytes that wait for the session before nothing more is read.
const HIGH: usize = 1 << 20;
/// How often a message that waits for its client looks whether it has to stop.
const LOOK: Duration = Duration::from_millis(500);
/// How long a connection waits when it has no limit.
const LONG: Duration = Duration::from_secs(3_600);
/// How long is waited for a session that says that its transaction goes on.
const BUSY: u64 = 1_000;

/// A connection.
pub(super) struct Conn {
    pub(super) side: Rc<Side>,
    /// Its number in the shard.
    pub(super) id: u64,
    backend: Cell<i32>,
    /// `None` for a session without a connection.
    socket: Option<Rc<RefCell<ConnectedSocket>>>,
    /// What a session that answers the HTTP port says, which goes nowhere else; `None` for any other.
    kept: Option<RefCell<Vec<u8>>>,
    /// What says that the client of the HTTP port gave up the request it answers.
    given_up: RefCell<Option<Arc<AtomicBool>>>,
    /// Where it writes; nothing while something is written.
    output: RefCell<Option<DataSink>>,
    writing: Cell<bool>,
    frames: RefCell<Frames>,
    /// Whether the client is gone.
    gone: Cell<bool>,
    /// Whether the session waits for more than what came.
    starved: Cell<bool>,
    /// Whether there are notifications for it.
    called: Cell<bool>,
    /// Whether a statement stops when its client goes.
    watches: Cell<bool>,
    /// Whether it is undoing what it left, which nothing stops.
    ending: Cell<bool>,
    closed: Cell<bool>,
    /// Whether the client went without saying goodbye.
    abandoned: Cell<bool>,
    ends: Cell<bool>,
    /// Tells that something came, and that there is room for more.
    news: Pin<Rc<ConditionVariable>>,
    room: Pin<Rc<ConditionVariable>>,
    channel: RefCell<Weak<Channel>>,
    session: RefCell<Option<(Session, Rc<Txns>)>>,
    /// What it leaves in the audit, in a node that has one.
    trail: OnceCell<Rc<Trail>>,
    models: OnceCell<Rc<RefCell<NodeModels>>>,
    /// Tells the statement in course that one of those it waits for ended.
    loose: Waiter,
}

/// What a connection waits for after a message.
enum Then {
    /// The answer of a client that proves who it is.
    Login,
    /// The next message, for some time at most.
    Idle(Option<(Duration, SqlError)>),
    End,
}

/// What ended the wait.
enum Came {
    Message(Message),
    Gone,
    Late,
    Stopped,
    Called,
    Wrong(SqlError),
}

/// A message that runs, among those that run at once in the shard.
pub(super) struct Place(Rc<Side>);

impl Place {
    /// Waits for a place, unless the message is of a transaction in course, which others may wait for.
    pub(super) async fn take(side: &Rc<Side>, at_once: bool) -> Result<Place, ExceptionPtr> {
        while !at_once && side.running.get() >= RUNNING {
            side.places.as_ref().wait().await?;
        }
        side.running.set(side.running.get() + 1);
        Ok(Place(side.clone()))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.running.set(self.0.running.get().saturating_sub(1));
        self.0.places.signal();
    }
}

fn lost() -> SqlError {
    SqlError::message(Severity::Fatal, states::CONNECTION_FAILURE, "connection to client lost")
}

impl Conn {
    pub(super) fn new(
        side: &Rc<Side>,
        socket: Rc<RefCell<ConnectedSocket>>,
        output: DataSink,
        frames: Frames,
    ) -> Rc<Conn> {
        Conn::with(side, side.next_conn(), Some((socket, output)), frames, None)
    }

    /// One of a session without a client, whose number the node already gave.
    pub(super) fn worker(side: &Rc<Side>, id: u64, backend: i32) -> Rc<Conn> {
        let conn = Conn::with(side, id, None, Frames::default(), None);
        conn.set_backend(backend);
        conn
    }

    /// One of a session that answers a request of the HTTP port.
    pub(super) fn asker(side: &Rc<Side>) -> Rc<Conn> {
        Conn::with(side, side.next_conn(), None, Frames::default(), Some(RefCell::default()))
    }

    fn with(
        side: &Rc<Side>,
        id: u64,
        client: Option<(Rc<RefCell<ConnectedSocket>>, DataSink)>,
        frames: Frames,
        kept: Option<RefCell<Vec<u8>>>,
    ) -> Rc<Conn> {
        let (socket, output) = client.unzip();
        Rc::new(Conn {
            side: side.clone(),
            id,
            backend: Cell::new(0),
            socket,
            kept,
            given_up: RefCell::default(),
            output: RefCell::new(output),
            writing: Cell::new(false),
            frames: RefCell::new(frames),
            gone: Cell::new(false),
            starved: Cell::new(false),
            called: Cell::new(false),
            watches: Cell::new(false),
            ending: Cell::new(false),
            closed: Cell::new(false),
            abandoned: Cell::new(false),
            ends: Cell::new(false),
            news: Rc::pin(ConditionVariable::new()),
            room: Rc::pin(ConditionVariable::new()),
            channel: RefCell::default(),
            session: RefCell::default(),
            trail: OnceCell::new(),
            models: OnceCell::new(),
            loose: Waiter::default(),
        })
    }

    pub(super) fn set_backend(&self, backend: i32) {
        self.backend.set(backend);
    }

    /// What the session said since the last time, if somebody reads it here.
    pub(super) fn kept(&self) -> Vec<u8> {
        self.kept.as_ref().map(RefCell::take).unwrap_or_default()
    }

    /// It answers a request, until its client gives it up.
    pub(super) fn answers(&self, given_up: Arc<AtomicBool>) {
        self.given_up.replace(Some(given_up));
    }

    /// Its request has its answer: from now on its client may leave.
    pub(super) fn answered(&self) {
        self.given_up.replace(None);
    }

    /// Whether the client is gone.
    pub(super) fn is_gone(&self) -> bool {
        let given_up = self.given_up.borrow().as_ref().is_some_and(|g| g.load(Ordering::Relaxed));
        self.gone.get() || given_up
    }

    /// Stops the statement whose request its client gave up, once.
    fn look_at_request(&self) {
        if !self.gone.get() && self.is_gone() {
            self.leave();
        }
    }

    /// Nobody waits for its statement.
    pub(super) fn leave(&self) {
        self.gone.set(true);
        self.stop(Stop::ClientGone);
    }

    /// Its number among those of the cluster.
    pub(super) fn backend(&self) -> i32 {
        self.backend.get()
    }

    /// Fails if the statement in course has to stop. What a connection that ends undoes goes on to its end.
    pub(super) fn check(&self) -> SqlResult<()> {
        self.look_at_request();
        let channel = self.channel.borrow().upgrade();
        match channel {
            Some(channel) if !self.ending.get() => channel.check(),
            _ => {
                sql_thread::turn();
                Ok(())
            }
        }
    }

    /// Asks it to stop what it does.
    pub(super) fn stop(&self, why: Stop) {
        if let Some(channel) = self.channel.borrow().upgrade() {
            channel.stop(why);
        }
        if why == Stop::Terminate {
            self.ends.set(true);
            // A client that does not read would keep it forever.
            if self.writing.get()
                && let Some(socket) = &self.socket
            {
                shut(socket);
            }
        }
        self.news.signal();
        self.side.node.crews.rouse(self.backend());
    }

    /// The node stops.
    pub(super) fn end_soon(&self) {
        self.stop(Stop::Terminate);
    }

    /// There are notifications for it.
    pub(super) fn wake(&self) {
        self.called.set(true);
        self.news.signal();
    }

    /// One of those it waits for ended.
    pub(super) fn look_again(&self) {
        self.loose.notify();
    }

    /// Waits for some time, or until one of those it waits for ends.
    pub(super) fn rest(&self, time: Duration) {
        if self.loose.wait(Some(Instant::now() + time)) {
            self.side.node.woken.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Says that its transaction goes on, if no message runs: one that runs says it itself.
    pub(super) fn beat(&self) {
        self.look_at_request();
        if let Ok(mut session) = self.session.try_borrow_mut()
            && let Some((s, txns)) = session.as_mut()
        {
            // Whoever undid it leaves it told: the next statement fails.
            let _ = txns.beat(s);
        }
    }

    /// Reads what the client sends until it goes. A client that sends faster than its session reads waits.
    pub(super) fn listen(self: &Rc<Self>, mut input: DataSource) {
        let conn = self.clone();
        run_in_background(make_coroutine(async move {
            while !conn.closed.get() {
                if conn.frames.borrow().waiting().len() >= HIGH && !conn.starved.get() {
                    conn.room.as_ref().wait().await?;
                    continue;
                }
                match input.get().await {
                    Ok(bytes) if !bytes.empty() => {
                        conn.frames.borrow_mut().push(bytes.as_slice());
                    }
                    _ => break,
                }
                conn.starved.set(false);
                conn.news.signal();
            }
            conn.gone.set(true);
            if conn.watches.get() {
                conn.stop(Stop::ClientGone);
            }
            conn.news.signal();
            Ok(())
        }));
    }

    /// The message that runs waits for something. Others run meanwhile.
    pub(super) fn aside<T>(&self, wait: impl FnOnce() -> T) {
        self.side.running.set(self.side.running.get().saturating_sub(1));
        self.side.places.signal();
        wait();
        self.side.running.set(self.side.running.get() + 1);
    }

    /// It waits for some time or until something comes.
    fn idle(&self, time: Duration) {
        self.aside(|| sql_thread::wait(self.news.as_ref().wait_for(time)));
    }

    /// The next message, if it came whole.
    fn take(&self) -> SqlResult<Option<Message>> {
        let mut frames = self.frames.borrow_mut();
        let message = frames.read()?;
        if message.is_none() {
            self.starved.set(true);
        }
        if message.is_none() || frames.waiting().len() < HIGH {
            self.room.signal();
        }
        Ok(message)
    }

    /// Waits for something to do, until a moment at most.
    async fn wait(&self, until: Option<Instant>) -> Came {
        loop {
            if self.ends.get() {
                return Came::Stopped;
            }
            match self.take() {
                Ok(Some(message)) => return Came::Message(message),
                Ok(None) => {}
                Err(e) => return Came::Wrong(e),
            }
            if self.gone.get() {
                return Came::Gone;
            }
            if self.called.replace(false) {
                return Came::Called;
            }
            let left = until.map_or(LONG, |until| until.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return Came::Late;
            }
            // It fails when the time is over, which the next turn of the loop sees.
            let _ = self.news.as_ref().wait_for(left).await;
        }
    }

    /// Runs something with the session in an engine thread.
    async fn with_session<T: 'static>(
        self: &Rc<Self>,
        run: impl FnOnce(&mut Session) -> T + 'static,
    ) -> Result<Option<T>, ExceptionPtr> {
        let conn = self.clone();
        sql_thread::run(crate::sql_group::known(), move || conn.hold(run)).await
    }

    /// Runs something with the session in the engine thread of whoever calls it.
    pub(super) fn hold<T>(&self, run: impl FnOnce(&mut Session) -> T) -> Option<T> {
        let mut session = loop {
            match self.session.try_borrow_mut() {
                Ok(session) => break session,
                // It is saying that its transaction goes on.
                Err(_) => sql_thread::sleep(BUSY),
            }
        };
        session.as_mut().map(|(s, _)| run(s))
    }

    /// Serves the client from its start to its end.
    pub(super) async fn serve(
        self: &Rc<Self>,
        core: Rc<Core>,
        key: CancelKey,
        startup: Startup,
        client: Client,
        until: Instant,
    ) -> Result<(), ExceptionPtr> {
        let number = self.side.node.sessions().number(self.backend()).unwrap_or_default();
        let remote = client.address.map(|address| (address, client.port).into());
        let names = (startup.user.as_str(), startup.database.as_str());
        let log = self.side.node.handle.audit.as_ref();
        if let Some(trail) = Trail::new(log, names, (client.server, remote), random()) {
            let _ = self.trail.set(Rc::new(trail));
        }
        let conn = self.clone();
        let cluster = Rc::new(NodeCluster::of_session(&self.side, self, number));
        let opened = sql_thread::run(crate::sql_group::known(), move || conn.open(&core, cluster));
        let result = match opened.await {
            Ok(Ok(())) => self.converse(key, startup, client, until).await,
            Ok(Err(e)) => {
                outside::log(&e);
                Ok(())
            }
            Err(e) => Err(e),
        };
        self.close(number).await?;
        result
    }

    /// Makes its session.
    pub(super) fn open(self: &Rc<Self>, core: &Core, cluster: Rc<NodeCluster>) -> SqlResult<()> {
        let peers = Rc::new(NodePeers::of(self));
        let (mut session, txns) = core.session_among(cluster, peers, self.clone());
        server::attach(&mut session, Rc::new(NodeFacts(self.side.clone())));
        let network = Rc::new(dial::Network::new(self.side.clone(), self.news.clone()));
        *session.slot::<Network>() = Network(Some(Rc::new(remote::Client(network))));
        session.slot::<Explaining>().memory = memory_use;
        crew::attach(&mut session, Rc::new(Boxes::of(self)));
        let models = NodeModels::install(
            &mut session,
            self.side.node.handle.clone(),
            self.side.node.tokens.clone(),
        );
        let _ = self.models.set(models);
        let channel = channel::of(&mut session)?;
        self.channel.replace(Rc::downgrade(&channel));
        self.session.replace(Some((session, txns)));
        Ok(())
    }

    /// Does the work of a session without a client, from its start to its end.
    pub(super) async fn work(
        self: &Rc<Self>,
        run: impl FnOnce(&mut Session, &Rc<Conn>) + 'static,
    ) -> Result<(), ExceptionPtr> {
        // It gives its place while it waits, as a message does.
        let _place = Place::take(&self.side, true).await?;
        let number = self.side.node.sessions().number(self.backend()).unwrap_or_default();
        let conn = self.clone();
        let done = sql_thread::run(crate::sql_group::known(), move || {
            let cluster = Rc::new(NodeCluster::of_session(&conn.side, &conn, number));
            match conn.side.core().and_then(|core| conn.open(&core, cluster)) {
                Ok(()) => drop(conn.hold(|s| run(s, &conn))),
                Err(e) => outside::log(&e),
            }
        });
        let done = done.await;
        self.close(number).await?;
        done
    }

    /// Ends its session, if it has one, and takes it from among those of the node.
    pub(super) async fn close(self: &Rc<Self>, number: u64) -> Result<(), ExceptionPtr> {
        self.ending.set(true);
        self.closed.set(true);
        self.room.signal();
        // The session and its connection have each other: the session goes here.
        let conn = self.clone();
        let ended = sql_thread::run(crate::sql_group::known(), move || {
            let session = loop {
                match conn.session.try_borrow_mut() {
                    Ok(mut session) => break session.take(),
                    Err(_) => sql_thread::sleep(BUSY),
                }
            };
            if let Some((mut s, _)) = session {
                if let Err(e) = dispatch::end(&mut s) {
                    outside::log(&e);
                }
                if conn.socket.is_some() || conn.kept.is_some() {
                    stat::disconnected(&mut s, conn.abandoned.get());
                }
                if let Some(trail) = conn.trail.get() {
                    trail.left();
                }
            }
            conn.side.leave(&conn, number);
        });
        ended.await
    }

    async fn converse(
        self: &Rc<Self>,
        key: CancelKey,
        startup: Startup,
        client: Client,
        until: Instant,
    ) -> Result<(), ExceptionPtr> {
        let login = Rc::new(RefCell::new(Login::new(startup, key)));
        let site =
            Rc::new(NodeSite { side: self.side.clone(), conn: self.clone(), resource: None });
        let (l, w, conn) = (login.clone(), site.clone(), self.clone());
        let begun = self.with_session(move |s| {
            let mut login = l.borrow_mut();
            let went = login.begin(s, &*w, client);
            conn.after_login(s, &login, went)
        });
        let mut then = begun.await?.unwrap_or(Then::End);
        loop {
            let (limit, late) = match then {
                Then::End => return Ok(()),
                Then::Login => (Some(until), None),
                Then::Idle(None) => (None, None),
                Then::Idle(Some((left, e))) => (Some(Instant::now() + left), Some(e)),
            };
            let proves = self.frames.borrow().authenticating;
            let mut came = self.wait(limit).await;
            while matches!(came, Came::Called) {
                let told = self.with_session(notify::deliver_now).await?;
                if let Some(Err(e)) = told {
                    came = Came::Wrong(SqlError { severity: Severity::Fatal, ..e });
                    break;
                }
                came = self.wait(limit).await;
            }
            let conn = self.clone();
            then = match came {
                Came::Gone => {
                    self.abandoned.set(true);
                    Then::End
                }
                Came::Called => Then::End,
                Came::Message(m) if proves => {
                    let (l, w) = (login.clone(), site.clone());
                    let answered = self.with_session(move |s| {
                        let mut login = l.borrow_mut();
                        let went = login.answer(s, &*w, &m);
                        conn.after_login(s, &login, went)
                    });
                    answered.await?.unwrap_or(Then::End)
                }
                Came::Message(m) => {
                    let place = Place::take(&self.side, self.is_in_transaction()).await?;
                    let handled = self.with_session(move |s| conn.handle(s, &m)).await;
                    drop(place);
                    handled?.unwrap_or(Then::End)
                }
                Came::Late => {
                    let late = late.unwrap_or_else(|| {
                        let message = "canceling authentication due to timeout";
                        SqlError::message(Severity::Fatal, states::QUERY_CANCELED, message)
                    });
                    let place = Place::take(&self.side, true).await?;
                    let told = self.with_session(move |s| after(dispatch::waited(s, &late), s));
                    let told = told.await;
                    drop(place);
                    told?.unwrap_or(Then::End)
                }
                Came::Wrong(e) => {
                    self.tell(e).await?;
                    Then::End
                }
                Came::Stopped => {
                    let why = self.with_session(move |s| {
                        let channel = channel::of(s)?;
                        channel.forget_cancel();
                        channel.check()
                    });
                    if let Some(Err(e)) = why.await? {
                        self.tell(e).await?;
                    }
                    Then::End
                }
            };
        }
    }

    /// Whether the values of the clients do not go to the log of the node (013 FR-027).
    fn hides_values(&self) -> bool {
        self.side.node.handle.hide_values
    }

    fn is_in_transaction(&self) -> bool {
        let sessions = self.side.node.sessions();
        sessions.activity(self.backend()).is_some_and(|a| a.transaction != 0)
    }

    /// Tells the client why the connection ends.
    async fn tell(self: &Rc<Self>, e: SqlError) -> Result<(), ExceptionPtr> {
        self.with_session(move |s| say(s, &e)).await.map(drop)
    }

    fn after_login(&self, s: &mut Session, login: &Login, went: SqlResult<Progress>) -> Then {
        let ended = !matches!(went, Ok(Progress::Wait));
        // Without a rule for it, the client was not asked for anything.
        if let Some(trail) = self.trail.get().filter(|_| ended) {
            trail.authenticated(login.method().unwrap_or("none"), went.is_ok());
        }
        if matches!(went, Ok(Progress::Ready)) {
            self.entered(s, login.is_superuser(), self.trail.get().cloned());
        }
        match went {
            Ok(Progress::Wait) => Then::Login,
            Ok(Progress::Ready) => {
                self.frames.borrow_mut().authenticating = false;
                Then::Idle(limit(s))
            }
            Err(e) => {
                say(s, &e);
                Then::End
            }
        }
    }

    /// The client proved who it is, and its session is in a database.
    pub(super) fn entered(&self, s: &mut Session, superuser: bool, trail: Option<Rc<Trail>>) {
        if let Some(models) = self.models.get() {
            models.borrow_mut().belong(superuser, trail);
            models.borrow_mut().renew(s.guc.int("statement_timeout", 0));
        }
    }

    fn handle(&self, s: &mut Session, message: &Message) -> Then {
        if let Some(models) = self.models.get() {
            models.borrow_mut().renew(s.guc.int("statement_timeout", 0));
        }
        if let Ok(channel) = channel::of(s) {
            channel.forget_cancel();
        }
        self.watches.set(s.guc.int("client_connection_check_interval", 0) > 0);
        after(dispatch::handle(s, message), s)
    }
}

fn after(flow: Flow, s: &mut Session) -> Then {
    match flow {
        Flow::Next => Then::Idle(limit(s)),
        Flow::End => Then::End,
    }
}

/// How long the session may wait for its client.
fn limit(s: &mut Session) -> Option<(Duration, SqlError)> {
    let (micros, e) = dispatch::idle_limit(s)?;
    Some((Duration::from_micros(u64::try_from(micros).unwrap_or(0)), e))
}

/// Tells the client and the log an error, if the client is still there.
fn say(s: &mut Session, e: &SqlError) {
    if let Ok(channel) = channel::of(s) {
        let _ = channel.error(s, e).and_then(|()| channel.flush(s));
    }
}

impl Port for Conn {
    fn backend(&self) -> i32 {
        self.backend.get()
    }

    fn send(&self, bytes: &mut Vec<u8>) -> SqlResult<()> {
        if self.socket.is_none() {
            match &self.kept {
                Some(kept) => kept.borrow_mut().append(bytes),
                None => bytes.clear(),
            }
            return Ok(());
        }
        let Some(mut output) = self.output.take() else {
            bytes.clear();
            return Err(lost());
        };
        self.writing.set(true);
        let sent = sql_thread::wait(output.put(packet(std::mem::take(bytes))));
        self.writing.set(false);
        // One that failed once is not written again.
        sent.map_err(|_| lost())?;
        self.output.replace(Some(output));
        Ok(())
    }

    fn receive(&self) -> SqlResult<Option<Message>> {
        loop {
            if let Some(message) = self.take()? {
                return Ok(Some(message));
            }
            if self.gone.get() || self.socket.is_none() {
                return Ok(None);
            }
            self.check()?;
            self.idle(LOOK);
        }
    }

    fn arrived(&self) -> SqlResult<Arrived> {
        Ok(match self.take()? {
            Some(message) => Arrived::Message(message),
            None if self.gone.get() => Arrived::Gone,
            None => Arrived::Nothing,
        })
    }

    fn now(&self) -> i64 {
        now()
    }

    fn random(&self) -> u64 {
        u64::from_le_bytes(random())
    }

    fn sleep(&self, micros: u64) {
        self.idle(Duration::from_micros(micros));
    }

    fn turn(&self) {
        sql_thread::turn();
    }

    fn stack_left(&self) -> usize {
        sql_thread::stack_left()
    }

    fn stack_used(&self) -> Option<usize> {
        sql_thread::stack_used()
    }

    fn log(&self, message: &SqlError) {
        if self.hides_values() {
            outside::log(&outside::hidden(message));
        } else {
            outside::log(message);
        }
    }

    fn log_statement(&self, message: &SqlError, statement: &str) {
        if self.hides_values() {
            outside::log_with(&outside::hidden(message), Some(&without_values(statement)));
        } else {
            outside::log_with(message, Some(statement));
        }
    }

    fn audits(&self) -> bool {
        self.trail.get().is_some()
    }

    fn audit(&self, statement: &str, failed: Option<SqlState>) {
        if let Some(trail) = self.trail.get() {
            trail.statement(statement, failed);
        }
    }

    fn settings(&self, at: Moment) -> Vec<(String, String)> {
        outside::settings(&self.side, at)
    }

    fn zone(&self) -> Option<String> {
        self.side.node.zone.get().cloned()
    }

    fn most_sessions(&self) -> Option<usize> {
        Some(self.side.node.max)
    }

    fn settings_version(&self) -> u64 {
        self.side.node.reloaded.version()
    }

    fn alter_system(&self, name: Option<&str>, value: Option<&str>) -> SqlResult<()> {
        teseladb_rel_session::node::shared::alter_settings(
            &self.side.cluster(),
            &self.side.node.root,
            name,
            value,
        )
    }
}
