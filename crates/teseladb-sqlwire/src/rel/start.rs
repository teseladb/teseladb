//! Translated from tcop/backend_startup.c and the switches of the main loop of tcop of the reference (see the NOTICE of teseladb-rel-session): from the
//! first byte of a connection to the parameters of its session.

use teseladb_names::rel as names;
use teseladb_rel_core::{Severity, SqlError, SqlResult, SqlState, states};

use super::cancel::{BackendId, CancelKey, MAX_KEY};
use super::frame::Frames;
use super::message::Body;
use super::{MAX_START, PROTOCOL_3_0, PROTOCOL_3_2, out};

const CANCEL_REQUEST: u32 = (1234 << 16) | 5678;
const TLS_REQUEST: u32 = (1234 << 16) | 5679;
const GSS_REQUEST: u32 = (1234 << 16) | 5680;
/// The first byte of a TLS handshake.
const TLS_HANDSHAKE: u8 = 0x16;
/// The protocol a direct TLS connection has to agree on (ALPN).
pub const ALPN: &str = names::ALPN;
/// The bytes of a name of the catalogs, without the zero that ends it.
pub const MAX_NAME: usize = 63;

/// Whether a connection is of replication, and of what kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Replication {
    /// Statements only.
    #[default]
    No,
    /// Of a whole server: without a database.
    Physical,
    /// Of a database.
    Database,
}

/// What the client asks for its session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Startup {
    /// The version both sides speak.
    pub protocol: u32,
    /// The role.
    pub user: String,
    /// The database; the name of the role when none was given.
    pub database: String,
    /// The switches of `options`, still in one text.
    pub options: Option<String>,
    /// The variables, in the order they came.
    pub settings: Vec<(String, String)>,
    /// Whether it is of replication.
    pub replication: Replication,
}

/// What the server does next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Read more.
    Wait,
    /// Send the output and start TLS, then call [`Start::encrypted`].
    Tls,
    /// Cancel the statement of another connection and close this one without an answer.
    Cancel(CancelKey),
    /// Authenticate.
    Started(Box<Startup>),
}

/// The start of a connection.
#[derive(Clone, Copy, Debug, Default)]
pub struct Start {
    tls_available: bool,
    encrypted: bool,
    direct: bool,
    tls_done: bool,
    gss_done: bool,
}

#[cold]
fn fatal(code: SqlState, message: impl Into<String>) -> SqlError {
    SqlError::message(Severity::Fatal, code, message)
}

#[cold]
fn violation(message: &str) -> SqlError {
    fatal(states::PROTOCOL_VIOLATION, message)
}

/// A name cut to the length of a name of the catalogs, never inside a character.
fn clip(name: &str) -> String {
    let mut end = name.len().min(MAX_NAME);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name[..end].to_owned()
}

impl Start {
    /// The start of a connection just accepted.
    pub fn new(tls_available: bool) -> Start {
        Start { tls_available, ..Start::default() }
    }

    /// The start of a connection that began with TLS, whose handshake the port already ended.
    ///
    /// # Errors
    ///
    /// It did not agree on [`ALPN`].
    pub fn direct(alpn: bool) -> SqlResult<Start> {
        let mut start = Start { tls_available: true, direct: true, ..Start::default() };
        start.encrypted(alpn).map(|()| start)
    }

    /// Whether the connection is encrypted.
    pub fn is_encrypted(&self) -> bool {
        self.encrypted
    }

    /// The handshake of TLS ended. A connection that did not ask first has to have agreed on [`ALPN`].
    pub fn encrypted(&mut self, alpn: bool) -> SqlResult<()> {
        (self.encrypted, self.gss_done) = (true, true);
        if self.direct && !alpn {
            return Err(violation(
                "received direct SSL connection request without ALPN protocol negotiation extension",
            ));
        }
        Ok(())
    }

    /// Goes on with what was received.
    pub fn receive(&mut self, frames: &mut Frames, output: &mut Vec<u8>) -> SqlResult<Step> {
        loop {
            let waiting = frames.waiting();
            let untouched = !self.encrypted && !self.tls_done && !self.gss_done;
            if untouched && waiting.first() == Some(&TLS_HANDSHAKE) {
                if !self.tls_available {
                    return Err(violation("direct SSL connection rejected"));
                }
                self.direct = true;
                return Ok(Step::Tls);
            }
            let Some(length) = waiting.first_chunk::<4>() else { return Ok(Step::Wait) };
            let length = u32::from_be_bytes(*length) as usize;
            if !(8..=MAX_START + 4).contains(&length) {
                return Err(violation("invalid length of startup packet"));
            }
            let Some(packet) = waiting.get(4..length) else { return Ok(Step::Wait) };
            let mut body = Body::new(packet);
            let step = match body.u32()? {
                CANCEL_REQUEST => Step::Cancel(cancel_request(body)?),
                TLS_REQUEST if !self.tls_done => {
                    frames.consume(length);
                    self.tls_done = true;
                    if !self.tls_available || self.encrypted {
                        output.push(b'N');
                        continue;
                    }
                    output.push(b'S');
                    if !frames.waiting().is_empty() {
                        return Err(violation("received unencrypted data after SSL request").detail(
                            "This could be either a client-software bug or evidence of an attempted man-in-the-middle attack.",
                        ));
                    }
                    return Ok(Step::Tls);
                }
                GSS_REQUEST if !self.gss_done => {
                    frames.consume(length);
                    self.gss_done = true;
                    output.push(b'N');
                    continue;
                }
                version => Step::Started(Box::new(startup(version, body, output)?)),
            };
            frames.consume(length);
            return Ok(step);
        }
    }
}

fn cancel_request(mut body: Body<'_>) -> SqlResult<CancelKey> {
    let short = |_| violation("invalid length of cancel request packet");
    let backend = BackendId(body.i32().map_err(short)?);
    let secret = body.rest();
    if secret.is_empty() || secret.len() > MAX_KEY {
        return Err(violation("invalid length of cancel key in cancel request packet"));
    }
    Ok(CancelKey { backend, secret: secret.to_vec() })
}

/// A boolean as the variables take it: any beginning of its words that is only of one.
pub fn parse_bool(text: &str) -> Option<bool> {
    let text = text.to_ascii_lowercase();
    let starts = |word: &str, min: usize| text.len() >= min && word.starts_with(&text);
    match text.as_str() {
        "1" => Some(true),
        "0" => Some(false),
        _ if starts("true", 1) || starts("yes", 1) || text == "on" => Some(true),
        _ if starts("false", 1) || starts("no", 1) || starts("off", 2) => Some(false),
        _ => None,
    }
}

fn startup(version: u32, mut body: Body<'_>, output: &mut Vec<u8>) -> SqlResult<Startup> {
    let (major, minor) = (version >> 16, version & 0xffff);
    if major != 3 {
        return Err(fatal(
            states::FEATURE_NOT_SUPPORTED,
            format!("unsupported frontend protocol {major}.{minor}: server supports 3.0 to 3.2"),
        ));
    }
    let mut start = Startup { protocol: version.min(PROTOCOL_3_2), ..Startup::default() };
    let mut unknown = Vec::new();
    let layout = |_| violation("invalid startup packet layout: expected terminator as last byte");
    let text = |b: &[u8]| {
        String::from_utf8(b.to_vec()).map_err(|_| {
            fatal(
                states::CHARACTER_NOT_IN_REPERTOIRE,
                "invalid byte sequence for encoding \"UTF8\"",
            )
        })
    };
    loop {
        let name = body.string().map_err(layout)?;
        if name.is_empty() {
            break;
        }
        let (name, value) = (text(name)?, text(body.string().map_err(layout)?)?);
        match name.as_str() {
            "database" => start.database = value,
            "user" => start.user = value,
            "options" => start.options = Some(value),
            "replication" if value == "database" => start.replication = Replication::Database,
            "replication" => {
                let on = parse_bool(&value).ok_or_else(|| {
                    fatal(
                        states::INVALID_PARAMETER_VALUE,
                        format!("invalid value for parameter \"replication\": \"{value}\""),
                    )
                    .hint("Valid values are: \"false\", 0, \"true\", 1, \"database\".")
                })?;
                start.replication = if on { Replication::Physical } else { Replication::No };
            }
            _ if name.starts_with("_pq_.") => unknown.push(name),
            _ => start.settings.push((name, value)),
        }
    }
    body.end().map_err(layout)?;
    if version > PROTOCOL_3_2 || !unknown.is_empty() {
        out::negotiate(output, start.protocol, &unknown);
    }
    if start.user.is_empty() {
        return Err(fatal(
            states::INVALID_AUTHORIZATION_SPECIFICATION,
            format!("no {} user name specified in startup packet", names::PRODUCT),
        ));
    }
    if start.database.is_empty() {
        start.database.clone_from(&start.user);
    }
    (start.database, start.user) = (clip(&start.database), clip(&start.user));
    if start.replication == Replication::Physical {
        start.database.clear();
    }
    Ok(start)
}

/// The words of `options`: a backslash keeps the character after it.
fn split_options(text: &str) -> Vec<String> {
    let (mut words, mut word, mut inside) = (Vec::new(), String::new(), false);
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c.is_ascii_whitespace() {
            if std::mem::take(&mut inside) {
                words.push(std::mem::take(&mut word));
            }
            continue;
        }
        inside = true;
        if c == '\\' {
            word.extend(chars.next());
        } else {
            word.push(c);
        }
    }
    if inside {
        words.push(word);
    }
    words
}

#[cold]
fn bad_switch(word: &str) -> SqlError {
    fatal(states::SYNTAX_ERROR, format!("invalid command-line argument for server process: {word}"))
        .hint(format!("Try \"{} --help\" for more information.", names::PRODUCT_LOWER))
}

/// The variable a switch without a value sets, and the value.
fn plain_switch(word: &str) -> Option<(&'static str, &'static str)> {
    Some(match word {
        "-e" => ("datestyle", "euro"),
        "-F" => ("fsync", "false"),
        "-O" => ("allow_system_table_mods", "true"),
        "-P" => ("ignore_system_indexes", "true"),
        "-s" => ("log_statement_stats", "true"),
        _ => return None,
    })
}

/// The variables the switches of `options` set.
pub fn switches(options: &str) -> SqlResult<Vec<(String, String)>> {
    let mut settings = Vec::new();
    let mut words = split_options(options).into_iter();
    while let Some(word) = words.next() {
        if let Some((name, value)) = plain_switch(&word) {
            settings.push((name.to_owned(), value.to_owned()));
            continue;
        }
        let mut chars = word.chars();
        let (Some('-'), Some(flag)) = (chars.next(), chars.next()) else {
            return Err(bad_switch(&word));
        };
        let name = match flag {
            'c' | '-' => None,
            'B' => Some("shared_buffers"),
            'N' => Some("max_connections"),
            'S' => Some("work_mem"),
            'W' => Some("post_auth_delay"),
            'h' => Some("listen_addresses"),
            'p' => Some("port"),
            _ => return Err(bad_switch(&word)),
        };
        let rest = chars.as_str().to_owned();
        let value = if rest.is_empty() { words.next() } else { Some(rest) };
        let value = value.ok_or_else(|| bad_switch(&word))?;
        if let Some(name) = name {
            settings.push((name.to_owned(), value));
            continue;
        }
        let Some((name, value)) = value.split_once('=') else {
            let switch = if flag == '-' { "--" } else { "-c " };
            return Err(fatal(states::SYNTAX_ERROR, format!("{switch}{value} requires a value")));
        };
        settings.push((name.replace('-', "_"), value.to_owned()));
    }
    Ok(settings)
}

/// The packet that starts a session, as a client writes it.
pub fn packet(protocol: u32, params: &[(&str, &str)]) -> Vec<u8> {
    let mut body = protocol.to_be_bytes().to_vec();
    for text in params.iter().flat_map(|(n, v)| [n, v]) {
        body.extend_from_slice(text.as_bytes());
        body.push(0);
    }
    body.push(0);
    let mut out = (body.len() as u32 + 4).to_be_bytes().to_vec();
    out.append(&mut body);
    out
}

/// A connection that speaks 3.0 with nothing but its role.
impl From<&str> for Startup {
    fn from(user: &str) -> Startup {
        Startup {
            protocol: PROTOCOL_3_0,
            user: user.into(),
            database: user.into(),
            ..Startup::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(start: &mut Start, bytes: &[u8]) -> (SqlResult<Step>, Vec<u8>) {
        let (mut frames, mut output) = (Frames::default(), Vec::new());
        frames.push(bytes);
        let step = start.receive(&mut frames, &mut output);
        (step, output)
    }

    fn started(bytes: &[u8]) -> (Startup, Vec<u8>) {
        match run(&mut Start::new(false), bytes) {
            (Ok(Step::Started(s)), out) => (*s, out),
            other => panic!("{other:?}"),
        }
    }

    fn request(code: u32) -> Vec<u8> {
        [8u32.to_be_bytes(), code.to_be_bytes()].concat()
    }

    #[test]
    fn a_start_gives_its_parameters() {
        let params = [("user", "ana"), ("application_name", "x"), ("options", "-c a=1")];
        let (s, out) = started(&packet(PROTOCOL_3_0, &params));
        assert_eq!((s.user.as_str(), s.database.as_str()), ("ana", "ana"));
        assert_eq!(s.settings, [("application_name".to_owned(), "x".to_owned())]);
        assert_eq!((s.options.as_deref(), s.protocol), (Some("-c a=1"), PROTOCOL_3_0));
        assert!(out.is_empty());
        let long = "ñ".repeat(40);
        let (s, _) = started(&packet(PROTOCOL_3_2, &[("user", &long), ("replication", "on")]));
        assert_eq!((s.user.len(), s.database.as_str()), (62, ""));
        assert_eq!(s.replication, Replication::Physical);
    }

    #[test]
    fn a_connection_that_began_with_tls_needs_its_protocol() {
        assert!(Start::direct(false).is_err());
        let mut start = Start::direct(true).unwrap();
        assert!(start.is_encrypted());
        let (step, out) = run(&mut start, &packet(PROTOCOL_3_0, &[("user", "ana")]));
        assert!(matches!(step, Ok(Step::Started(s)) if s.user == "ana"));
        assert!(out.is_empty());
    }

    #[test]
    fn a_later_version_and_unknown_options_are_negotiated() {
        let (s, out) = started(&packet((3 << 16) | 9999, &[("user", "a"), ("_pq_.x", "1")]));
        assert_eq!(s.protocol, PROTOCOL_3_2);
        assert_eq!(out, b"v\0\0\0\x13\0\x03\0\x02\0\0\0\x01_pq_.x\0");
        let (s, out) = started(&packet((3 << 16) | 1, &[("user", "a")]));
        assert_eq!((s.protocol, out.len()), ((3 << 16) | 1, 0));
    }

    #[test]
    fn a_start_that_cannot_be_is_told() {
        let fail = |bytes: &[u8]| run(&mut Start::new(false), bytes).0.unwrap_err();
        assert_eq!(fail(&[0, 0, 0, 7]).message, "invalid length of startup packet");
        assert_eq!(fail(b"GET / HTTP").message, "invalid length of startup packet");
        let old = fail(&packet(2 << 16, &[("user", "a")]));
        assert_eq!(old.message, "unsupported frontend protocol 2.0: server supports 3.0 to 3.2");
        let nobody = fail(&packet(PROTOCOL_3_0, &[("database", "a")]));
        assert_eq!(nobody.code, states::INVALID_AUTHORIZATION_SPECIFICATION);
        let mut open = packet(PROTOCOL_3_0, &[("user", "a")]);
        open.pop();
        open[3] -= 1;
        assert!(fail(&open).message.starts_with("invalid startup packet layout"));
        let bad = fail(&packet(PROTOCOL_3_0, &[("user", "a"), ("replication", "maybe")]));
        assert_eq!(bad.code, states::INVALID_PARAMETER_VALUE);
        assert_eq!(fail(&[0x16, 3, 1]).code, states::PROTOCOL_VIOLATION);
    }

    #[test]
    fn encryption_is_negotiated_in_any_order() {
        let mut start = Start::new(true);
        assert_eq!(run(&mut start, &request(GSS_REQUEST)), (Ok(Step::Wait), b"N".to_vec()));
        assert_eq!(run(&mut start, &request(TLS_REQUEST)), (Ok(Step::Tls), b"S".to_vec()));
        start.encrypted(false).unwrap();
        assert!(start.is_encrypted());
        // A second request is read as a version of the protocol.
        let again = run(&mut start, &request(TLS_REQUEST)).0.unwrap_err();
        assert!(again.message.starts_with("unsupported frontend protocol 1234.5679"));
        let both = [request(TLS_REQUEST), packet(PROTOCOL_3_0, &[("user", "a")])].concat();
        let injected = run(&mut Start::new(true), &both).0.unwrap_err();
        assert_eq!(injected.message, "received unencrypted data after SSL request");
        let (step, out) = run(&mut Start::new(false), &both);
        assert!(matches!(step, Ok(Step::Started(_))) && out == b"N");
    }

    #[test]
    fn a_direct_handshake_needs_its_protocol() {
        let mut start = Start::new(true);
        assert_eq!(run(&mut start, &[0x16]).0, Ok(Step::Tls));
        let mut agreed = start;
        assert!(agreed.encrypted(true).is_ok());
        assert!(start.encrypted(false).is_err());
    }

    #[test]
    fn a_cancellation_brings_a_key_of_either_length() {
        let cancel = |key: &[u8]| {
            let mut b = (12 + key.len() as u32).to_be_bytes().to_vec();
            b.extend_from_slice(&CANCEL_REQUEST.to_be_bytes());
            b.extend_from_slice(&[0, 0, 0, 9]);
            b.extend_from_slice(key);
            run(&mut Start::new(false), &b).0
        };
        let key = |n| Step::Cancel(CancelKey { backend: BackendId(9), secret: vec![1; n] });
        assert_eq!(cancel(&[1; 4]), Ok(key(4)));
        assert_eq!(cancel(&[1; 32]), Ok(key(32)));
        assert!(cancel(&[]).is_err() && cancel(&[1; 257]).is_err());
    }

    #[test]
    fn switches_set_variables() {
        let set = |text| {
            switches(text).map(|s| {
                s.into_iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join(" ")
            })
        };
        assert_eq!(
            set("-c geqo=off --search-path=a\\ b -cx=1 -S 64 -e").unwrap(),
            "geqo=off search_path=a b x=1 work_mem=64 datestyle=euro"
        );
        assert_eq!(set("-c geqo").unwrap_err().message, "-c geqo requires a value");
        assert_eq!(set("--geqo").unwrap_err().message, "--geqo requires a value");
        let bad = set("geqo=1").unwrap_err();
        assert_eq!(bad.message, "invalid command-line argument for server process: geqo=1");
    }
}
