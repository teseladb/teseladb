//! Translated from PQconnectPoll of fe-connect.c and from fe-cancel.c of the client library of the reference: the servers
//! and their addresses are tried in order until one takes the client.

use teseladb_sqlwire::rel::client::{
    Again, Failure, RANDOM, Start, Step, Wanted, encrypts_first, error_text,
};
use teseladb_tls::ClientConfig;

use super::*;

/// Milliseconds between 1970 and 2000.
const EPOCH_MS: i64 = 946_684_800_000;
const REFUSED: &str = "\n\tIs the server running on that host and accepting TCP/IP connections?";
const REFUSED_LOCAL: &str =
    "\n\tIs the server running locally and accepting connections on that socket?";
const EXPIRED: &str = "timeout expired";

/// How an attempt ended.
enum Tried {
    Opened(Box<Connection>),
    /// The next address of the host.
    NextAddress(String),
    Failed(Failure),
}

fn random(s: &Session) -> [u8; RANDOM] {
    let mut out = [0; RANDOM];
    for part in out.chunks_mut(8) {
        part.copy_from_slice(&s.env().random().to_le_bytes()[..part.len()]);
    }
    out
}

fn shuffle<T>(s: &Session, of: &mut [T]) {
    for i in 1..of.len() {
        let j = s.env().random() % (i as u64 + 1);
        of.swap(i, usize::try_from(j).unwrap_or(0));
    }
}

/// Opens a connection.
pub(super) fn connect(
    s: &mut Session,
    net: &Rc<dyn Transport>,
    options: &Rc<Options>,
) -> SqlResult<Result<Connection, String>> {
    let mut places = options.places.clone();
    if options.shuffled {
        shuffle(s, &mut places);
    }
    let passes: &[Wanted] = match options.wanted {
        // Without one that follows another, any will do.
        Wanted::PreferStandby => &[Wanted::Standby, Wanted::Any],
        ref one => std::slice::from_ref(one),
    };
    let mut errors = Vec::new();
    for wanted in passes {
        for place in &places {
            match host(s, net, options, place, *wanted, &mut errors)? {
                Some(Ok(opened)) => return Ok(Ok(*opened)),
                Some(Err(())) => return Ok(Err(errors.join("\n"))),
                None => {}
            }
        }
    }
    Ok(Err(errors.join("\n")))
}

/// The addresses of a server.
fn targets(
    s: &mut Session,
    net: &dyn Transport,
    place: &Place,
    port: u16,
) -> SqlResult<Result<Vec<Target>, String>> {
    if place.is_local() {
        // One that starts with an @ has no file.
        let path = format!("{}/.s.PGSQL.{port}", place.host);
        return Ok(Ok(vec![Target::Local(path)]));
    }
    if let Some(address) = &place.address {
        let unknown = "nodename nor servname provided, or not known";
        let parsed = address.parse().map(|ip| vec![Target::Address(SocketAddr::new(ip, port))]);
        return Ok(
            parsed.map_err(|_| format!("could not parse network address \"{address}\": {unknown}"))
        );
    }
    let found = net.resolve(s, &place.host, port)?;
    Ok(found
        .map(|all| all.into_iter().map(Target::Address).collect())
        .map_err(|e| format!("could not translate host name \"{}\" to address: {e}", place.host)))
}

/// Tries a server: `None` when the next one has to be tried, and an error when none has to.
fn host(
    s: &mut Session,
    net: &Rc<dyn Transport>,
    options: &Rc<Options>,
    place: &Place,
    wanted: Wanted,
    errors: &mut Vec<String>,
) -> SqlResult<Option<Result<Box<Connection>, ()>>> {
    let targets = match place.number() {
        Ok(port) => targets(s, &**net, place, port)?,
        Err(e) => Err(e),
    };
    let mut targets = match targets {
        Ok(targets) => targets,
        Err(e) => {
            errors.push(e);
            return Ok(None);
        }
    };
    if options.shuffled {
        shuffle(s, &mut targets);
    }
    for target in targets {
        let address = match &target {
            Target::Address(address) => Some(address.ip().to_string()),
            Target::Local(_) => None,
        };
        let until = Until::new(s, options.timeout);
        let mut encrypts = encrypts_first(options, place);
        loop {
            let mut attempt = Attempt { net, options, place, target: &target, until, cancel: None };
            let fail = |text: &str| format!("{}{text}", place.failed(address.as_deref()));
            match attempt.run(s, encrypts, wanted)? {
                Tried::Opened(opened) => return Ok(Some(Ok(opened))),
                Tried::NextAddress(e) => {
                    errors.push(fail(&e));
                    break;
                }
                Tried::Failed(Failure { text, again }) => {
                    errors.push(fail(&text));
                    match again {
                        Again::No => return Ok(Some(Err(()))),
                        Again::NextHost => return Ok(None),
                        Again::Encryption(with) => encrypts = with,
                    }
                }
            }
        }
    }
    Ok(None)
}

/// An attempt with an address.
struct Attempt<'a> {
    net: &'a Rc<dyn Transport>,
    options: &'a Rc<Options>,
    place: &'a Place,
    target: &'a Target,
    until: Until,
    cancel: Option<Vec<u8>>,
}

/// What happened while a stream was waited for.
enum Event {
    Bytes(Vec<u8>),
    End(Option<String>),
    Expired,
}

impl Attempt<'_> {
    /// Waits for the stream to be open. The inner `Err` is of the address.
    fn open(&self, s: &mut Session, wire: &dyn Stream) -> SqlResult<Result<(), String>> {
        loop {
            let seen = self.net.events();
            match wire.is_open() {
                Ok(true) => return Ok(Ok(())),
                Ok(false) => {}
                Err(e) if e == "Connection refused" => {
                    let hint = if self.place.is_local() { REFUSED_LOCAL } else { REFUSED };
                    return Ok(Err(e + hint));
                }
                Err(e) => return Ok(Err(e)),
            }
            if !self.until.wait(s, &**self.net, seen)? {
                return Ok(Err(EXPIRED.into()));
            }
        }
    }

    fn next(&self, s: &mut Session, wire: &mut dyn Stream) -> SqlResult<Event> {
        loop {
            let seen = self.net.events();
            match wire.take() {
                Came::Bytes(bytes) => return Ok(Event::Bytes(bytes)),
                Came::End(why) => return Ok(Event::End(why)),
                Came::Nothing => {}
            }
            if !self.until.wait(s, &**self.net, seen)? {
                return Ok(Event::Expired);
            }
        }
    }

    fn login(
        &mut self,
        s: &mut Session,
        tls: Option<Rc<ClientConfig>>,
    ) -> Result<Box<Login>, Failure> {
        let password = self.options.password(self.place, self.net.files());
        let now = s.env().now().div_euclid(1000) + EPOCH_MS;
        let (options, place) = (self.options.clone(), self.place.clone());
        let cancel = self.cancel.take();
        Login::new(options, (place, password), tls, cancel, now, random(s)).map(Box::new)
    }

    fn run(&mut self, s: &mut Session, encrypts: bool, wanted: Wanted) -> SqlResult<Tried> {
        let stop = |text: String| Tried::Failed(Failure { text, again: Again::No });
        if self.options.peer.is_some() && self.place.is_local() {
            let text = "requirepeer parameter is not supported on this platform";
            return Ok(stop(text.into()));
        }
        let mut wire = self.net.open(self.target, self.options.keepalive);
        if let Err(e) = self.open(s, &*wire)? {
            return Ok(Tried::NextAddress(e));
        }
        let tls = match encrypts.then(|| tls_config(self.options, self.net.files())).transpose() {
            Ok(tls) => tls,
            Err(e) => return Ok(stop(e)),
        };
        let mut login = match self.login(s, tls.clone()) {
            Ok(login) => login,
            Err(e) => return Ok(Tried::Failed(e)),
        };
        wire.send(login.output());
        let mut talk = loop {
            let bytes = match self.next(s, &mut *wire)? {
                Event::Expired => return Ok(Tried::NextAddress(EXPIRED.into())),
                Event::End(why) => {
                    let lost = login.lose();
                    let text = why.unwrap_or(lost.text);
                    return Ok(Tried::Failed(Failure { text, ..lost }));
                }
                Event::Bytes(bytes) => bytes,
            };
            let (out, step) = login.receive(&bytes);
            if !out.is_empty() {
                wire.send(out);
            }
            match step {
                Ok(Step::More(more)) => login = more,
                Ok(Step::Opened(talk)) => break talk,
                Err(failure) => return Ok(Tried::Failed(failure)),
            }
        };
        loop {
            match talk.start() {
                Start::Ready => break,
                Start::Failed(failure) => return Ok(Tried::Failed(failure)),
                Start::More => {}
            }
            match self.next(s, &mut *wire)? {
                Event::Expired => return Ok(Tried::NextAddress(EXPIRED.into())),
                Event::End(why) => return Ok(stop(talk.lose(why).message)),
                Event::Bytes(bytes) => {
                    if let Err(e) = talk.receive(&bytes) {
                        return Ok(stop(e));
                    }
                }
            }
        }
        let mut opened = Box::new(Connection {
            net: self.net.clone(),
            wire: Some(wire),
            talk: *talk,
            over: None,
            ready: None,
            copied: None,
            options: self.options.clone(),
            place: self.place.clone(),
            target: self.target.clone(),
            tls,
        });
        Ok(match check(s, &mut opened, wanted)? {
            None => Tried::Opened(opened),
            Some(text) => Tried::Failed(Failure { text, again: Again::NextHost }),
        })
    }
}

/// The value of a query with one.
fn ask(s: &mut Session, of: &mut Connection, query: &str) -> SqlResult<Result<bool, String>> {
    of.send(s, Request::Query(query))?;
    let mut value = Err(format!("\"{query}\" failed"));
    while let Some(answer) = of.next(s)? {
        match answer {
            Answer::Tuples(t) => {
                let first = t.rows.first().and_then(|r| r.first()?.as_deref());
                value = Ok(matches!(first, Some(b"on" | b"t")));
            }
            Answer::Error(e) => value = Err(error_text(&e)),
            _ => {}
        }
    }
    Ok(value)
}

/// Why a server is not the one that is wanted.
fn check(s: &mut Session, of: &mut Connection, wanted: Wanted) -> SqlResult<Option<String>> {
    let on = |name: &str| of.parameter(name).map(|v| v == "on");
    let (read_only, standby) = (on("default_transaction_read_only"), on("in_hot_standby"));
    let is = match wanted {
        Wanted::Any | Wanted::PreferStandby => return Ok(None),
        Wanted::ReadWrite | Wanted::ReadOnly => match read_only.zip(standby) {
            Some((read_only, standby)) => Ok(read_only || standby),
            None => ask(s, of, "SHOW transaction_read_only")?,
        },
        Wanted::Primary | Wanted::Standby => match standby {
            Some(standby) => Ok(standby),
            None => ask(s, of, "SELECT pg_catalog.pg_is_in_recovery()")?,
        },
    };
    let is = match is {
        Ok(is) => is,
        Err(e) => return Ok(Some(e)),
    };
    let text = match wanted {
        Wanted::ReadWrite if is => "session is read-only",
        Wanted::ReadOnly if !is => "session is not read-only",
        Wanted::Primary if is => "server is in hot standby mode",
        Wanted::Standby if !is => "server is not in hot standby mode",
        _ => return Ok(None),
    };
    Ok(Some(text.to_owned()))
}

/// Asks the server of a connection to stop what it does, with another connection like that one.
pub(super) fn cancel(
    s: &mut Session,
    of: &Connection,
    packet: Vec<u8>,
    limit: Option<Duration>,
) -> SqlResult<Result<(), String>> {
    let address = match &of.target {
        Target::Address(address) => Some(address.ip().to_string()),
        Target::Local(_) => None,
    };
    let fail = |text: &str| Ok(Err(format!("{}{text}", of.place.failed(address.as_deref()))));
    let until = Until::new(s, limit);
    let mut attempt = Attempt {
        net: &of.net,
        options: &of.options,
        place: &of.place,
        target: &of.target,
        until,
        cancel: Some(packet),
    };
    let mut wire = of.net.open(&of.target, of.options.keepalive);
    if let Err(e) = attempt.open(s, &*wire)? {
        return fail(&e);
    }
    let tls = of.tls.clone().filter(|_| of.talk.is_encrypted());
    let mut login = match attempt.login(s, tls) {
        Ok(login) => login,
        Err(e) => return fail(&e.text),
    };
    wire.send(login.output());
    loop {
        match attempt.next(s, &mut *wire)? {
            Event::Expired => return fail(EXPIRED),
            // The server closes it when the order was given.
            Event::End(None) if login.has_cancelled() => return Ok(Ok(())),
            Event::End(why) => return fail(&why.unwrap_or(login.lose().text)),
            Event::Bytes(bytes) => {
                let (out, step) = login.receive(&bytes);
                if !out.is_empty() {
                    wire.send(out);
                }
                login = match step {
                    Ok(Step::More(login)) => login,
                    Ok(Step::Opened(_)) => return fail("unexpected response from server"),
                    Err(e) => return fail(&e.text),
                };
            }
        }
    }
}
