//! The connections of a session to other servers (036 T015), over the engine: each one has a task that reads and another
//! that writes, and the session that uses it waits in its own thread for what they tell.

use std::cell::{Cell, RefCell};
use std::io;
use std::net::SocketAddr;
use std::os::unix::fs::MetadataExt;
use std::pin::Pin;
use std::rc::Rc;
use std::time::Duration;

use teseladb::engine::core::condition_variable::ConditionVariable;
use teseladb::engine::core::coroutine::make_coroutine;
use teseladb::engine::core::future::ExceptionPtr;
use teseladb::engine::core::iostream::{DataSink, DataSource};
use teseladb::engine::core::reactor::internal_misc::run_in_background;
use teseladb::engine::core::reactor::make_socket;
use teseladb::engine::net::api::{
    ConnectedSocket, ConnectedSocketInputStreamConfig, KeepaliveParams, TcpKeepaliveParams,
};
use teseladb::engine::net::socket_defs::{
    SocketAddress, SocketAddressU, Transport as Kind, sockaddr_un,
};
use teseladb_io::engine::connect::connect;
use teseladb_io::engine::{blocking, wait};
use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_session::remote::{Came, Stream, Target, Transport};
use teseladb_sqlwire::rel::client::{Files, Keepalive};
use teseladb_x509::Certificate;

use super::listener::shut;
use super::side::Side;
use crate::https;
use crate::shard_port::packet;

/// The bytes that wait for the session before nothing more is read.
const HIGH: usize = 1 << 20;
/// The buffer of what is written, which is always sent at once.
const OUTPUT: usize = 0;
/// How long a system takes at most to say that nobody answers at an address.
const CONNECT: Duration = Duration::from_secs(600);
/// How long the name of a host is looked for.
const LOOKUP: Duration = Duration::from_secs(30);
/// How long the last bytes of a connection have to leave.
const LAST: Duration = Duration::from_secs(5);
/// How often a session that waits looks whether something else happened.
const LOOK: Duration = Duration::from_millis(500);
/// What a key with others who can read it has of these bits.
const SHARED: u32 = 0o077;
/// The same when it is of the administrator, whose group can read it.
const SHARED_OF_ROOT: u32 = 0o037;
/// The probes of a connection when its options do not say: those of the system.
const PROBES: (u64, u64, u32) = (7_200, 75, 9);
const AF_UNIX: u16 = 1;

/// Tells a session that something happened to one of its streams.
struct Bell {
    count: Cell<u64>,
    news: Pin<Rc<ConditionVariable>>,
}

impl Bell {
    fn ring(&self) {
        self.count.set(self.count.get() + 1);
        self.news.signal();
    }
}

/// The network of a session.
pub(super) struct Network {
    side: Rc<Side>,
    bell: Rc<Bell>,
}

/// How far a connection got.
enum State {
    Opening,
    Open,
    Failed(String),
}

/// A connection.
struct Pipe {
    bell: Rc<Bell>,
    socket: Rc<RefCell<ConnectedSocket>>,
    state: RefCell<State>,
    came: RefCell<Vec<u8>>,
    unsent: RefCell<Vec<u8>>,
    /// How many bytes are being written.
    leaving: Cell<usize>,
    /// Whether nothing more will come.
    ended: Cell<bool>,
    /// Whether nobody uses it.
    closed: Cell<bool>,
    /// Whether nothing more can be written.
    broken: Cell<bool>,
    /// Tells the task that writes, and the one that reads.
    more: Pin<Rc<ConditionVariable>>,
    room: Pin<Rc<ConditionVariable>>,
    /// Tells that everything was written after it was closed.
    done: Pin<Rc<ConditionVariable>>,
}

/// What a session has of a connection.
struct Wire(Rc<Pipe>);

/// The text of an error, as the system says it.
fn reason(e: &ExceptionPtr) -> String {
    let Some(e) = e.downcast_ref::<io::Error>() else { return e.to_string() };
    if e.kind() == io::ErrorKind::ConnectionRefused {
        return "Connection refused".into();
    }
    let text = e.to_string();
    // The address is told by whoever tried it.
    let text = text.split_once(": ").map_or(text.as_str(), |(_, rest)| rest);
    text.split(" (os error").next().unwrap_or_default().to_owned()
}

fn local(path: &str) -> Option<SocketAddress> {
    let mut un = sockaddr_un { sun_family: AF_UNIX, sun_path: [0; 108] };
    if path.len() >= un.sun_path.len() {
        return None;
    }
    // One that starts with an @ has no file: its name starts with a zero.
    let bytes = path.bytes().enumerate().map(|(i, b)| if i == 0 && b == b'@' { 0 } else { b });
    for (to, from) in un.sun_path.iter_mut().zip(bytes) {
        *to = from.cast_signed() as _;
    }
    let abstract_name = path.starts_with('@');
    let length = 2 + path.len() + usize::from(!abstract_name);
    Some(SocketAddress { addr_length: u32::try_from(length).ok()?, u: SocketAddressU { un } })
}

async fn open(to: Target) -> Result<ConnectedSocket, ExceptionPtr> {
    let path = match to {
        Target::Address(address) => return connect(address, CONNECT).await,
        Target::Local(path) => path,
    };
    let Some(address) = local(&path) else {
        let text = format!("{path}: Unix-domain socket path is too long (maximum 107 bytes)");
        return Err(ExceptionPtr::from(io::Error::new(io::ErrorKind::InvalidInput, text)));
    };
    let mut socket = make_socket();
    socket.connect(address, SocketAddress::from_port(0), Kind::TCP).await
}

fn keep(socket: &mut ConnectedSocket, keepalive: Keepalive) {
    // A socket of the machine has none of these, and the connection works without them.
    let _ = socket.set_nodelay(true);
    if !keepalive.on {
        return;
    }
    let or = |given: i32, default| u64::try_from(given).ok().filter(|n| *n > 0).unwrap_or(default);
    let _ = socket.set_keepalive(true);
    let _ = socket.set_keepalive_parameters(&KeepaliveParams::Tcp(TcpKeepaliveParams {
        idle: Duration::from_secs(or(keepalive.idle, PROBES.0)),
        interval: Duration::from_secs(or(keepalive.interval, PROBES.1)),
        count: u32::try_from(or(keepalive.count, PROBES.2.into())).unwrap_or(PROBES.2),
    }));
}

impl Pipe {
    fn streams(&self) -> Result<(DataSource, DataSink), ExceptionPtr> {
        let mut socket = self.socket.borrow_mut();
        let input = socket.input(ConnectedSocketInputStreamConfig::default()).detach()?;
        Ok((input, socket.output(OUTPUT).detach()?))
    }

    /// Opens it and then moves its bytes, until it is closed.
    async fn run(self: Rc<Self>, to: Target, keepalive: Keepalive) -> Result<(), ExceptionPtr> {
        let opened = open(to).await.map(|mut socket| {
            keep(&mut socket, keepalive);
            *self.socket.borrow_mut() = socket;
        });
        let streams = match opened {
            Ok(()) => self.streams(),
            Err(e) => Err(e),
        };
        let (input, output) = match streams {
            Ok(streams) => streams,
            Err(e) => {
                self.state.replace(State::Failed(reason(&e)));
                self.bell.ring();
                return Ok(());
            }
        };
        self.state.replace(State::Open);
        self.bell.ring();
        run_in_background(make_coroutine(self.clone().read(input)));
        self.write(output).await;
        Ok(())
    }

    async fn read(self: Rc<Self>, mut input: DataSource) -> Result<(), ExceptionPtr> {
        while !self.closed.get() {
            // While this side writes, the other one may be waiting to be read.
            if self.came.borrow().len() >= HIGH && self.left() == 0 {
                self.room.as_ref().wait().await?;
                continue;
            }
            match input.get().await {
                Ok(bytes) if !bytes.empty() => {
                    self.came.borrow_mut().extend_from_slice(bytes.as_slice());
                    self.bell.ring();
                }
                _ => break,
            }
        }
        self.ended.set(true);
        self.bell.ring();
        Ok(())
    }

    async fn write(&self, mut output: DataSink) {
        loop {
            let bytes = self.unsent.take();
            if !bytes.is_empty() {
                self.leaving.set(bytes.len());
                let wrote = output.put(packet(bytes)).await;
                self.leaving.set(0);
                self.broken.set(self.broken.get() || wrote.is_err());
                self.bell.ring();
                self.room.signal();
                continue;
            }
            let over = self.closed.get() || self.broken.get();
            if over || self.more.as_ref().wait().await.is_err() {
                break;
            }
        }
        // What was written before it broke has its answer: the task that reads finds the end by itself.
        if self.closed.get() {
            shut(&self.socket);
            self.done.signal();
        }
    }

    fn left(&self) -> usize {
        self.unsent.borrow().len() + self.leaving.get()
    }

    /// Nobody uses it any more: its last bytes leave, and it ends.
    fn close(self: &Rc<Self>, last: Vec<u8>) {
        if self.closed.replace(true) {
            return;
        }
        if !self.broken.get() {
            self.unsent.borrow_mut().extend(last);
        }
        self.more.signal();
        self.room.signal();
        let pipe = self.clone();
        run_in_background(make_coroutine(async move {
            // It fails when the time is over.
            let _ = pipe.done.as_ref().wait_for(LAST).await;
            shut(&pipe.socket);
            Ok(())
        }));
    }
}

impl Stream for Wire {
    fn is_open(&self) -> Result<bool, String> {
        match &*self.0.state.borrow() {
            State::Opening => Ok(false),
            State::Open => Ok(true),
            State::Failed(why) => Err(why.clone()),
        }
    }

    fn take(&mut self) -> Came {
        let came = self.0.came.take();
        if !came.is_empty() {
            self.0.room.signal();
            return Came::Bytes(came);
        }
        if self.0.ended.get() { Came::End(None) } else { Came::Nothing }
    }

    fn send(&mut self, bytes: Vec<u8>) {
        if self.0.broken.get() {
            return;
        }
        self.0.unsent.borrow_mut().extend(bytes);
        self.0.more.signal();
        self.0.room.signal();
    }

    fn unsent(&self) -> usize {
        self.0.left()
    }

    fn close(self: Box<Self>, last: Vec<u8>) {
        self.0.close(last);
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        self.0.close(Vec::new());
    }
}

impl Network {
    /// The network of a session that waits for `news`, which are also told when it has to stop.
    pub(super) fn new(side: Rc<Side>, news: Pin<Rc<ConditionVariable>>) -> Network {
        Network { side, bell: Rc::new(Bell { count: Cell::new(0), news }) }
    }
}

impl Transport for Network {
    fn resolve(
        &self,
        _: &mut Session,
        host: &str,
        port: u16,
    ) -> SqlResult<Result<Vec<SocketAddr>, String>> {
        Ok(wait::get(blocking::resolve(host, port, LOOKUP)).map_err(|e| {
            match e.downcast_ref::<io::Error>().map(io::Error::kind) {
                Some(io::ErrorKind::NotFound) => "Name or service not known".into(),
                Some(io::ErrorKind::TimedOut) => "Temporary failure in name resolution".into(),
                _ => e.to_string(),
            }
        }))
    }

    fn open(&self, to: &Target, keepalive: Keepalive) -> Box<dyn Stream> {
        let condition = || Rc::pin(ConditionVariable::new());
        let pipe = Rc::new(Pipe {
            bell: self.bell.clone(),
            socket: Rc::default(),
            state: RefCell::new(State::Opening),
            came: RefCell::default(),
            unsent: RefCell::default(),
            leaving: Cell::new(0),
            ended: Cell::new(false),
            closed: Cell::new(false),
            broken: Cell::new(false),
            more: condition(),
            room: condition(),
            done: condition(),
        });
        run_in_background(make_coroutine(pipe.clone().run(to.clone(), keepalive)));
        Box::new(Wire(pipe))
    }

    fn events(&self) -> u64 {
        self.bell.count.get()
    }

    fn wait(&self, _: &mut Session, seen: u64, limit: Option<Duration>) -> SqlResult<()> {
        if self.events() != seen {
            return Ok(());
        }
        let limit = limit.map_or(LOOK, |l| l.min(LOOK));
        // Others run while this one waits.
        self.side.running.set(self.side.running.get().saturating_sub(1));
        self.side.places.signal();
        // It fails when the time is over, and whoever waits looks again.
        let _ = wait::get(self.bell.news.as_ref().wait_for(limit));
        self.side.running.set(self.side.running.get() + 1);
        Ok(())
    }

    fn files(&self) -> &dyn Files {
        self
    }

    fn user(&self) -> String {
        std::env::var("USER").unwrap_or_else(|_| "teseladb".into())
    }
}

impl Files for Network {
    fn read(&self, path: &str) -> Option<Result<String, String>> {
        let path = path.to_owned();
        let read = wait::off_shard(move || std::fs::read_to_string(path));
        match read.unwrap_or_else(Err) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            other => Some(other.map_err(|e| {
                e.to_string().split(" (os error").next().unwrap_or_default().to_owned()
            })),
        }
    }

    fn is_shared(&self, path: &str) -> bool {
        let path = path.to_owned();
        let about = wait::off_shard(move || std::fs::metadata(path));
        about
            .unwrap_or_else(Err)
            .is_ok_and(|m| m.mode() & (if m.uid() == 0 { SHARED_OF_ROOT } else { SHARED }) != 0)
    }

    fn system_roots(&self) -> Result<Vec<Certificate>, String> {
        let trust = wait::off_shard(https::system_trust).map_err(|e| e.to_string())?;
        trust.map(|t| t.anchors)
    }
}
