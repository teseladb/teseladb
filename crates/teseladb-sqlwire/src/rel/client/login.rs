//! Translated from the steps of fe-connect.c and from fe-auth.c of the client library of the reference (see the NOTICE of
//! teseladb-rel-session): from the first byte of a connection to the moment the server takes orders.

use std::rc::Rc;

use teseladb_auth::scram::Mechanism;
use teseladb_crypto::md5;
use teseladb_names::rel::ALPN;
use teseladb_rel_core::remote::Answer;
use teseladb_rel_core::{SqlError, states};
use teseladb_tls::{ClientConfig, ENTROPY_LEN};

use super::super::message::Body;
use super::super::out::Writer;
use super::super::start::packet;
use super::super::{PROTOCOL_3_0, tag};
use super::channel::Channel;
use super::conversation::{Conversation, Input, LOST, Taken, error_text, read_error};
use super::options::{Binding, Options, Place, SslMode, Way};
use super::scram::{Bound, Exchange, NONCE, Proof};

const SSL_REQUEST: [u8; 8] = [0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f];
const NO_PASSWORD: &str = "fe_sendauth: no password supplied";
const NEGOTIATION: &str = "received invalid protocol negotiation message";
const PROTOCOL_3_1: u32 = (3 << 16) | 1;
const GREASE: u32 = (3 << 16) | 9999;
const LONGEST_REQUEST: i32 = 2_000;
const LONGEST_ERROR: i32 = 30_000;

/// The bytes of random a login needs.
pub const RANDOM: usize = ENTROPY_LEN + NONCE;

/// What to do after a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Again {
    /// Nothing: the connection cannot be opened.
    No,
    /// To try once more the same server, with encryption or without it.
    Encryption(bool),
    /// To try the next host.
    NextHost,
}

/// Why a login did not go on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    /// Its text.
    pub text: String,
    /// What follows.
    pub again: Again,
}

fn no(text: impl Into<String>) -> Failure {
    Failure { text: text.into(), again: Again::No }
}

/// A text and its zero.
fn zero(text: &[u8]) -> Vec<u8> {
    [text, b"\0"].concat()
}

enum State {
    /// The answer to whether it encrypts.
    Asked,
    /// The encryption is being agreed on.
    Encrypting,
    /// The server says how to prove who the client is.
    Authenticating,
    /// The cancellation was sent.
    Cancelled,
}

/// A login that goes on.
pub struct Login {
    options: Rc<Options>,
    place: Place,
    password: Option<String>,
    cancel: Option<Vec<u8>>,
    tls: Option<Rc<ClientConfig>>,
    random: [u8; RANDOM],
    now_ms: i64,
    channel: Channel,
    input: Input,
    state: State,
    /// Whether this attempt is one with encryption.
    encrypts: bool,
    protocol: u32,
    negotiated: bool,
    scram: Option<Exchange>,
    password_used: bool,
    proved: bool,
}

/// Where a login is.
pub enum Step {
    /// It needs more from the server.
    More(Box<Login>),
    /// The server says it is almost ready: it is a conversation that waits for its first end.
    Opened(Box<Conversation>),
}

/// Whether the first attempt with a server is one with encryption.
pub fn encrypts_first(o: &Options, place: &Place) -> bool {
    !place.is_local() && o.ssl >= SslMode::Prefer
}

impl Login {
    /// Starts a login with a server the wire is open to, with its password. With the packet of a cancellation, it is sent in
    /// its place and that is all.
    pub fn new(
        options: Rc<Options>,
        (place, password): (Place, Option<String>),
        tls: Option<Rc<ClientConfig>>,
        cancel: Option<Vec<u8>>,
        now_ms: i64,
        random: [u8; RANDOM],
    ) -> Result<Login, Failure> {
        let encrypts = tls.is_some();
        let mut login = Login {
            protocol: options.protocols.1,
            options,
            place,
            password,
            cancel,
            tls,
            random,
            now_ms,
            channel: Channel::default(),
            input: Input::default(),
            state: State::Asked,
            encrypts,
            negotiated: false,
            scram: None,
            password_used: false,
            proved: false,
        };
        if !encrypts {
            login.greet()?;
        } else if login.options.direct {
            login.encrypt()?;
        } else {
            login.channel.send(&SSL_REQUEST).map_err(no)?;
        }
        Ok(login)
    }

    /// The bytes to put on the wire.
    pub fn output(&mut self) -> Vec<u8> {
        self.channel.output()
    }

    /// The failure of an attempt that another way of the same server may not have.
    fn failed(&self, text: impl Into<String>) -> Failure {
        let again = match (self.options.ssl, self.encrypts) {
            (SslMode::Prefer, true) => Again::Encryption(false),
            (SslMode::Allow, false) if !self.place.is_local() => Again::Encryption(true),
            _ => Again::No,
        };
        Failure { text: text.into(), again }
    }

    fn encrypt(&mut self) -> Result<(), Failure> {
        let Some(config) = self.tls.clone() else { return Err(no("invalid connection state")) };
        let host = self.place.host.clone();
        if self.options.ssl == SslMode::VerifyFull && host.is_empty() {
            return Err(no("host name must be specified for a verified SSL connection"));
        }
        let mut entropy = [0; ENTROPY_LEN];
        entropy.copy_from_slice(&self.random[..ENTROPY_LEN]);
        let named = self.options.names_host || self.options.ssl == SslMode::VerifyFull;
        let host = named.then_some(host.as_str());
        self.channel.encrypt(&config, host, self.now_ms, &entropy).map_err(no)?;
        self.state = State::Encrypting;
        Ok(())
    }

    fn greet(&mut self) -> Result<(), Failure> {
        if let Some(packet) = &self.cancel {
            self.channel.send(packet).map_err(no)?;
            self.state = State::Cancelled;
            return Ok(());
        }
        let params: Vec<(&str, &str)> =
            self.options.params.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
        self.channel.send(&packet(self.protocol, &params)).map_err(no)?;
        self.state = State::Authenticating;
        Ok(())
    }

    /// Whether the cancellation was sent: the server closes the connection when it is done.
    pub fn has_cancelled(&self) -> bool {
        matches!(self.state, State::Cancelled)
    }

    /// The wire ended.
    pub fn lose(&self) -> Failure {
        match self.state {
            State::Encrypting => self.failed("SSL error: unexpected eof while reading"),
            State::Asked | State::Authenticating | State::Cancelled => no(LOST),
        }
    }

    /// Takes what came. What [`Login::output`] has goes on the wire also after a failure.
    pub fn receive(mut self: Box<Self>, bytes: &[u8]) -> (Vec<u8>, Result<Step, Failure>) {
        let done = self.advance(bytes);
        let out = self.output();
        let step = done.map(|proved| {
            if !proved {
                return Step::More(self);
            }
            let Login { channel, input, protocol, password_used, .. } = *self;
            Step::Opened(Box::new(Conversation::new(channel, input, protocol, password_used)))
        });
        (out, step)
    }

    fn advance(&mut self, bytes: &[u8]) -> Result<bool, Failure> {
        let plain = match self.channel.receive(bytes) {
            Ok(plain) => plain,
            Err(e) if matches!(self.state, State::Encrypting) => return Err(self.failed(e)),
            Err(e) => return Err(no(e)),
        };
        self.input.push(&plain);
        if matches!(self.state, State::Asked) {
            let Some(answer) = self.input.first() else { return Ok(false) };
            self.input.skip();
            match answer {
                b'S' if !self.input.is_empty() => {
                    return Err(no("received unencrypted data after SSL response"));
                }
                b'S' => self.encrypt()?,
                b'N' if self.options.ssl >= SslMode::Require => {
                    return Err(no("server does not support SSL, but SSL was required"));
                }
                b'N' => {
                    self.encrypts = false;
                    self.greet()?;
                }
                b'E' => return Err(no("server sent an error response during SSL exchange")),
                other => {
                    return Err(no(format!(
                        "received invalid response to SSL negotiation: {}",
                        char::from(other)
                    )));
                }
            }
            return Ok(false);
        }
        if matches!(self.state, State::Encrypting) {
            if self.channel.is_starting() {
                return Ok(false);
            }
            if self.options.ssl == SslMode::VerifyFull {
                self.channel.check_name(&self.place.host).map_err(|e| self.failed(e))?;
            }
            match self.channel.protocol() {
                None if self.options.direct => {
                    return Err(self.failed("direct SSL connection was established without ALPN protocol negotiation extension"));
                }
                Some(other) if other != ALPN.as_bytes() => {
                    return Err(
                        self.failed("SSL connection was established with unexpected ALPN protocol")
                    );
                }
                _ => self.greet()?,
            }
        }
        if self.has_cancelled() { Ok(false) } else { self.authenticate() }
    }

    /// Reads the messages before the server takes the client. Whether it did.
    fn authenticate(&mut self) -> Result<bool, Failure> {
        loop {
            let Some(kind) = self.input.first() else { return Ok(false) };
            if !matches!(kind, b'R' | b'E' | b'v') {
                return Err(no(format!(
                    "expected authentication request from server, but received {}",
                    char::from(kind)
                )));
            }
            let Some(length) = self.input.length() else { return Ok(false) };
            let most = if kind == b'E' { LONGEST_ERROR } else { LONGEST_REQUEST };
            if !(8..=most).contains(&length) {
                return Err(no(match kind {
                    b'R' => "received invalid authentication request",
                    b'v' => NEGOTIATION,
                    _ => "received invalid error message",
                }));
            }
            let Some((_, body)) = self.input.take().map_err(no)? else { return Ok(false) };
            match kind {
                b'E' => {
                    let e =
                        read_error(&body).ok_or_else(|| no("received invalid error message"))?;
                    let text = error_text(&e);
                    if e.code == states::CANNOT_CONNECT_NOW {
                        return Err(Failure { text, again: Again::NextHost });
                    }
                    return Err(self.failed(text));
                }
                b'v' => self.negotiate(&body)?,
                _ => {
                    if self.request(&body).map_err(no)? {
                        return Ok(true);
                    }
                }
            }
        }
    }

    fn negotiate(&mut self, body: &[u8]) -> Result<(), Failure> {
        if std::mem::replace(&mut self.negotiated, true) {
            return Err(no("received duplicate protocol negotiation message"));
        }
        let mut body = Body::new(body);
        let bad = |what: &str| no(format!("{NEGOTIATION}: {what}"));
        let short = |_: SqlError| bad("message too short");
        let theirs = body.u32().map_err(short)?;
        let count = body.i32().map_err(short)?;
        let what = match theirs {
            GREASE => "server requested \"grease\" protocol version 3.9999",
            v if v > self.protocol => "server requested downgrade to a higher-numbered version",
            v if v < PROTOCOL_3_0 => "server requested downgrade to pre-3.0 protocol version",
            PROTOCOL_3_1 => "server requested downgrade to non-existent 3.1 protocol version",
            _ if count < 0 => "server reported negative number of unsupported parameters",
            v if v == self.protocol && count == 0 => "server negotiated but asks for no changes",
            _ => "",
        };
        if !what.is_empty() {
            return Err(bad(what));
        }
        let least = self.options.protocols.0;
        if theirs < least {
            return Err(no(format!(
                "server only supports protocol version {}.{}, but \"min_protocol_version\" was set to {}.{}",
                theirs >> 16,
                theirs & 0xffff,
                least >> 16,
                least & 0xffff
            )));
        }
        self.protocol = theirs;
        if count > 0 {
            let name = String::from_utf8_lossy(body.string().map_err(short)?);
            return Err(if name.starts_with("_pq_.") {
                bad(&format!(
                    "server reported an unsupported parameter that was not requested (\"{name}\")"
                ))
            } else {
                bad(&format!(
                    "server reported unsupported parameter name without a \"_pq_.\" prefix (\"{name}\")"
                ))
            });
        }
        Ok(())
    }

    /// Whether what the server asks for is one of the ways that are allowed.
    fn check(&self, request: u32) -> Result<(), String> {
        if let Some(ways) = &self.options.ways {
            let (allowed, reason) = match request {
                0 => (
                    ways.has(Way::Nothing) || self.proved,
                    "server did not complete authentication",
                ),
                3 => (ways.has(Way::Password), "server requested a cleartext password"),
                5 => (ways.has(Way::Md5), "server requested a hashed password"),
                7 | 8 => (
                    ways.has(Way::Gss) || ways.has(Way::Sspi),
                    "server requested GSSAPI authentication",
                ),
                9 => (ways.has(Way::Sspi), "server requested SSPI authentication"),
                10..=12 => (
                    ways.has(Way::Scram) || ways.has(Way::OAuth),
                    "server requested SASL authentication",
                ),
                _ => (false, "server requested an unknown authentication type"),
            };
            if !allowed {
                return Err(format!(
                    "authentication method requirement \"{}\" failed: {reason}",
                    ways.text
                ));
            }
        }
        if self.options.binding == Binding::Require {
            match request {
                10..=12 => {}
                0 if self.scram.as_ref().is_some_and(Exchange::is_bound) => {}
                0 => {
                    return Err("channel binding required, but server authenticated client without channel binding".into());
                }
                _ => {
                    return Err("channel binding required but not supported by server's authentication request".into());
                }
            }
        }
        Ok(())
    }

    fn password(&mut self) -> Result<String, String> {
        self.password_used = true;
        self.password.clone().ok_or_else(|| NO_PASSWORD.to_owned())
    }

    fn answer(&mut self, body: &[u8]) -> Result<(), String> {
        let mut out = Vec::new();
        Writer::new(&mut out, tag::AUTH).bytes(body);
        self.channel.send(&out)
    }

    /// Answers a request of authentication. Whether it was that there are no more.
    fn request(&mut self, body: &[u8]) -> Result<bool, String> {
        let mut body = Body::new(body);
        let short = |_: SqlError| "received invalid authentication request".to_owned();
        let request = body.u32().map_err(short)?;
        self.check(request)?;
        match request {
            0 => return Ok(true),
            1 => return Err("Kerberos 4 authentication not supported".into()),
            2 => return Err("Kerberos 5 authentication not supported".into()),
            4 => return Err("Crypt authentication not supported".into()),
            7 | 8 => return Err("GSSAPI authentication not supported".into()),
            9 => return Err("SSPI authentication not supported".into()),
            3 => {
                let password = self.password()?;
                self.answer(&zero(password.as_bytes()))?;
                self.proved = true;
            }
            5 => {
                let salt = body.take(4).map_err(short)?;
                let password = self.password()?;
                let hex = |bytes: &[u8]| {
                    bytes.iter().map(|b| format!("{b:02x}")).collect::<String>().into_bytes()
                };
                let inner =
                    hex(&md5(&[password.as_bytes(), self.options.user.as_bytes()].concat()));
                let hashed = hex(&md5(&[&inner, salt].concat()));
                self.answer(&zero(&[b"md5", hashed.as_slice()].concat()))?;
                self.proved = true;
            }
            10 => self.start_scram(&mut body)?,
            11 | 12 => {
                let Some(scram) = &mut self.scram else {
                    return Err("fe_sendauth: invalid authentication request from server: AUTH_REQ_SASL_CONT without AUTH_REQ_SASL".into());
                };
                let answer = scram.answer(body.rest())?;
                self.proved = scram.is_finished();
                match answer {
                    Some(_) if request == 12 => {
                        return Err("AuthenticationSASLFinal received from server, but SASL authentication was not completed".into());
                    }
                    Some(answer) => self.answer(&answer)?,
                    None => {}
                }
            }
            other => return Err(format!("authentication method {other} not supported")),
        }
        Ok(false)
    }

    fn start_scram(&mut self, body: &mut Body<'_>) -> Result<(), String> {
        let encrypted = self.channel.is_encrypted();
        let binding = self.options.binding;
        if binding == Binding::Require && !encrypted {
            return Err("channel binding required, but SSL not in use".into());
        }
        if self.scram.is_some() {
            return Err("duplicate SASL authentication request".into());
        }
        let (plain, plus) = (Mechanism::ScramSha256.name(), "SCRAM-SHA-256-PLUS");
        let mut chosen = None;
        loop {
            let name = body.string().map_err(|_| "fe_sendauth: invalid authentication request from server: invalid list of authentication mechanisms")?;
            if name.is_empty() {
                break;
            }
            if name == plus.as_bytes() {
                if !encrypted {
                    return Err(format!(
                        "server offered {plus} authentication over a non-SSL connection"
                    ));
                }
                if binding != Binding::Disable {
                    chosen = Some(plus);
                }
            } else if name == plain.as_bytes() && chosen.is_none() {
                chosen = Some(plain);
            }
        }
        let chosen =
            chosen.ok_or("none of the server's SASL authentication mechanisms are supported")?;
        if let Some(ways) = self.options.ways.as_ref().filter(|w| !w.has(Way::Scram)) {
            return Err(format!(
                "authentication method requirement \"{}\" failed: server requested {chosen} authentication",
                ways.text
            ));
        }
        if binding == Binding::Require && chosen != plus {
            return Err("channel binding is required, but server did not offer an authentication method that supports channel binding".into());
        }
        let proof = match self.options.keys.clone() {
            Some(keys) => {
                self.password_used = true;
                Proof::Keys(keys)
            }
            None => Proof::Password(self.password()?),
        };
        let bound = if chosen == plus {
            let hash = self.channel.end_point();
            Bound::To(hash.ok_or("could not determine server certificate signature algorithm")?)
        } else if encrypted && binding != Binding::Disable {
            Bound::ServerCannot
        } else {
            Bound::No
        };
        let mut nonce = [0; NONCE];
        nonce.copy_from_slice(&self.random[ENTROPY_LEN..]);
        let (exchange, first) = Exchange::new(proof, bound, &nonce);
        self.scram = Some(exchange);
        let length = i32::try_from(first.len()).unwrap_or(i32::MAX);
        self.answer(&[&zero(chosen.as_bytes()), &length.to_be_bytes()[..], &first].concat())
    }
}

/// How the start of a conversation goes.
#[derive(Debug)]
pub enum Start {
    /// It needs more from the server.
    More,
    /// It takes orders.
    Ready,
    /// The server did not want it.
    Failed(Failure),
}

impl Conversation {
    /// Goes on with what follows the authentication until the server takes orders.
    pub fn start(&mut self) -> Start {
        match self.take() {
            Taken::Wait => Start::More,
            Taken::End => Start::Ready,
            Taken::Answer(Answer::Error(e)) if self.is_open() => Start::Failed(no(error_text(&e))),
            Taken::Answer(Answer::Error(e)) => Start::Failed(no(e.message)),
            Taken::Answer(_) => Start::Failed(no("unexpected message from server during startup")),
        }
    }
}
