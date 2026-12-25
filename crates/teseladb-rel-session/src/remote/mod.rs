//! A session as the client of another server (036 T015): the calls of `teseladb_rel_core::remote` over the client of
//! `teseladb-sqlwire` and a network that never waits by itself. The session waits here, where it can be cancelled.

mod connect;

use core::net::SocketAddr;
use std::rc::Rc;
use std::time::Duration;

use teseladb_rel_core::remote::{Answer, Block, Copied, Dial, Remote, Request};
use teseladb_rel_core::services::SchemaInUse;
use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_sqlwire::rel::client::{
    Conversation, Files, Keepalive, Login, Options, Place, Taken, tls_config,
};
use teseladb_tls::ClientConfig;

/// How much can wait to be sent before the session waits.
const UNSENT: usize = 256 << 10;

/// Where a connection goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// An address.
    Address(SocketAddr),
    /// A socket of this machine, by its path.
    Local(String),
}

/// What a stream has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Came {
    /// Bytes.
    Bytes(Vec<u8>),
    /// Nothing yet.
    Nothing,
    /// Its end, with why when it was not the other side that closed it.
    End(Option<String>),
}

/// A stream of bytes that is opened, read and written on its own while the session does other things.
pub trait Stream {
    /// Whether it is open yet, or why it was not opened.
    fn is_open(&self) -> Result<bool, String>;
    /// What came.
    fn take(&mut self) -> Came;
    /// Leaves bytes to be sent. When they cannot be, it ends.
    fn send(&mut self, bytes: Vec<u8>);
    /// How many bytes are still to be sent.
    fn unsent(&self) -> usize;
    /// Closes it after these last bytes, without anybody waiting.
    fn close(self: Box<Self>, last: Vec<u8>);
}

/// The network of a server, as a session uses it.
pub trait Transport {
    /// The addresses of a host, or why there are none.
    fn resolve(
        &self,
        s: &mut Session,
        host: &str,
        port: u16,
    ) -> SqlResult<Result<Vec<SocketAddr>, String>>;
    /// Starts to open a stream.
    fn open(&self, to: &Target, keepalive: Keepalive) -> Box<dyn Stream>;
    /// A number that grows each time something happens to one of its streams.
    fn events(&self) -> u64;
    /// Waits until that number is not `seen`, or for some time, or less: whoever calls looks again.
    fn wait(&self, s: &mut Session, seen: u64, limit: Option<Duration>) -> SqlResult<()>;
    /// The files the options name.
    fn files(&self) -> &dyn Files;
    /// The role of a connection that names none.
    fn user(&self) -> String;
}

/// Opens connections over a network.
pub struct Client(pub Rc<dyn Transport>);

impl Dial for Client {
    fn connect(
        &self,
        s: &mut Session,
        options: &[(String, String)],
    ) -> SqlResult<Result<Box<dyn Remote>, String>> {
        let options = match Options::parse(options, &self.0.user()) {
            Ok(options) => Rc::new(options),
            Err(e) => return Ok(Err(e)),
        };
        let opened = connect::connect(s, &self.0, &options)?;
        Ok(opened.map(|c| Box::new(c) as Box<dyn Remote>))
    }

    fn wait(
        &self,
        s: &mut Session,
        of: &mut [&mut dyn Remote],
        limit: Option<Duration>,
    ) -> SqlResult<Option<usize>> {
        let until = Until::new(s, limit);
        loop {
            let seen = self.0.events();
            for (i, remote) in of.iter_mut().enumerate() {
                if !remote.busy(s)? {
                    return Ok(Some(i));
                }
            }
            if !until.wait(s, &*self.0, seen)? {
                return Ok(None);
            }
        }
    }
}

/// When a wait ends.
#[derive(Clone, Copy)]
struct Until(Option<i64>);

impl Until {
    fn new(s: &Session, limit: Option<Duration>) -> Until {
        let micros = limit.map(|l| i64::try_from(l.as_micros()).unwrap_or(i64::MAX));
        Until(micros.map(|m| s.env().now().saturating_add(m)))
    }

    /// Waits until something happens; false when the time is over.
    fn wait(self, s: &mut Session, net: &dyn Transport, seen: u64) -> SqlResult<bool> {
        s.env().check()?;
        let left = self.0.map(|at| at - s.env().now());
        if left.is_some_and(|l| l <= 0) {
            return Ok(false);
        }
        // The other server can wait for who changes the schema here.
        s.slot::<SchemaInUse>().let_go();
        net.wait(s, seen, left.map(|l| Duration::from_micros(l.unsigned_abs())))?;
        Ok(true)
    }
}

/// An open connection.
struct Connection {
    net: Rc<dyn Transport>,
    /// `None` once it is closed.
    wire: Option<Box<dyn Stream>>,
    talk: Conversation,
    /// Why nothing more will come.
    over: Option<Option<String>>,
    /// The answer that came while nobody waited for it.
    ready: Option<Taken>,
    /// What came of a copy while nobody waited for it.
    copied: Option<Copied>,
    options: Rc<Options>,
    place: Place,
    target: Target,
    tls: Option<Rc<ClientConfig>>,
}

impl Connection {
    /// Leaves on the wire what there is to send.
    fn flush(&mut self) {
        let bytes = self.talk.output();
        if let Some(wire) = self.wire.as_mut().filter(|_| !bytes.is_empty()) {
            wire.send(bytes);
        }
    }

    /// Takes what came; whether there was something.
    fn pull(&mut self) -> bool {
        let Some(wire) = self.wire.as_mut().filter(|_| self.over.is_none()) else { return false };
        match wire.take() {
            Came::Nothing => return false,
            Came::End(why) => self.over = Some(why),
            Came::Bytes(bytes) => {
                if let Err(e) = self.talk.receive(&bytes) {
                    self.over = Some(Some(e));
                } else if self.talk.is_ended() {
                    self.over = Some(None);
                }
            }
        }
        true
    }

    /// Takes what comes while no order goes on; whether none does.
    fn listen(&mut self) -> bool {
        let idle = self.ready.is_none() && self.block() != Block::Active;
        while idle && self.pull() {}
        if idle {
            self.talk.idle();
        }
        idle
    }

    /// What there is for whoever waits for an answer, without waiting.
    fn poll(&mut self) -> Taken {
        if let Some(ready) = self.ready.take() {
            return ready;
        }
        loop {
            match self.talk.take() {
                Taken::Wait if self.pull() => {}
                Taken::Wait => {
                    return match self.over.clone() {
                        Some(why) => Taken::Answer(Answer::Error(self.talk.lose(why))),
                        None => Taken::Wait,
                    };
                }
                taken => return taken,
            }
        }
    }

    /// What there is of a copy, or that it ended, without waiting.
    fn copied_now(&mut self) -> SqlResult<Option<Copied>> {
        loop {
            match self.talk.take_copy()? {
                Copied::Nothing => {}
                copied => return Ok(Some(copied)),
            }
            if self.pull() {
                continue;
            }
            if self.over.is_some() {
                self.talk.cut_copy();
                return Ok(Some(Copied::Done));
            }
            return Ok(None);
        }
    }

    /// Waits until the other side has taken enough of what was sent.
    fn drain(&mut self, s: &mut Session) -> SqlResult<()> {
        loop {
            let seen = self.net.events();
            // What the other side says is read meanwhile: it may not read until it is.
            while self.pull() {}
            let unsent = self.wire.as_ref().map_or(0, |w| w.unsent());
            if self.over.is_some() || unsent <= UNSENT {
                return Ok(());
            }
            Until(None).wait(s, &*self.net, seen)?;
        }
    }
}

impl Remote for Connection {
    fn send(&mut self, s: &mut Session, what: Request<'_>) -> SqlResult<()> {
        self.listen();
        if self.ready.is_some() {
            return Err(SqlError::internal("another command is already in progress"));
        }
        self.talk.send(what)?;
        self.flush();
        self.drain(s)
    }

    fn busy(&mut self, _: &mut Session) -> SqlResult<bool> {
        if self.listen() {
            return Ok(false);
        }
        if self.ready.is_none() && self.talk.gives_copy() {
            if self.copied.is_none() {
                self.copied = self.copied_now()?;
            }
            return Ok(self.copied.is_none());
        }
        let taken = self.poll();
        let waits = matches!(taken, Taken::Wait);
        self.ready = (!waits).then_some(taken);
        Ok(waits)
    }

    fn next(&mut self, s: &mut Session) -> SqlResult<Option<Answer>> {
        loop {
            let seen = self.net.events();
            match self.poll() {
                Taken::Answer(answer) => return Ok(Some(answer)),
                Taken::End => return Ok(None),
                Taken::Wait => Until(None).wait(s, &*self.net, seen)?,
            };
        }
    }

    fn put_copy(&mut self, s: &mut Session, data: &[u8]) -> SqlResult<()> {
        self.talk.put_copy(data)?;
        self.flush();
        self.drain(s)
    }

    fn end_copy(&mut self, s: &mut Session, error: Option<&str>) -> SqlResult<()> {
        self.talk.end_copy(error)?;
        // An answer that said that a copy goes on is of before.
        self.ready = None;
        self.flush();
        self.drain(s)
    }

    fn get_copy(&mut self, s: &mut Session, wait: bool) -> SqlResult<Copied> {
        self.ready = None;
        if let Some(copied) = self.copied.take() {
            return Ok(copied);
        }
        loop {
            let seen = self.net.events();
            if let Some(copied) = self.copied_now()? {
                return Ok(copied);
            }
            if !wait {
                return Ok(Copied::Nothing);
            }
            Until(None).wait(s, &*self.net, seen)?;
        }
    }

    fn cancel(
        &mut self,
        s: &mut Session,
        limit: Option<Duration>,
    ) -> SqlResult<Result<(), String>> {
        let Some(packet) = self.talk.cancel_packet() else {
            return Ok(Err("no cancellation key received".into()));
        };
        connect::cancel(s, self, packet, limit)
    }

    fn block(&self) -> Block {
        self.talk.block()
    }

    fn is_open(&self) -> bool {
        self.talk.is_open()
    }

    fn is_cut(&mut self) -> bool {
        self.listen();
        self.over.is_some() || !self.talk.is_open()
    }

    fn parameter(&self, name: &str) -> Option<&str> {
        self.talk.parameter(name)
    }

    fn version(&self) -> i32 {
        self.talk.version()
    }

    fn pid(&self) -> i32 {
        self.talk.pid()
    }

    fn peer(&self) -> (&str, u16) {
        (&self.place.host, self.place.number().unwrap_or(0))
    }

    fn password_used(&self) -> bool {
        self.talk.password_used()
    }

    fn notices(&mut self) -> Vec<SqlError> {
        self.talk.notices()
    }

    fn notifications(&mut self) -> Vec<(i32, String, String)> {
        self.listen();
        self.talk.notifications()
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.talk.end();
        let last = self.talk.output();
        if let Some(wire) = self.wire.take() {
            wire.close(last);
        }
    }
}
