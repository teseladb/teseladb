//! Translated from libpq/auth.c, libpq/auth-scram.c and libpq/auth-oauth.c of the reference (see the NOTICE of
//! teseladb-rel-session): how a client proves that it is the role it asks for, by the method of its rule. What needs the
//! network (a directory, the keys of an issuer) is asked of the server and comes back with [`Exchange::checked`].

use teseladb_auth::scram::Credentials;
use teseladb_crypto::{HashAlgorithm, md5};
use teseladb_rel_core::{Severity, SqlError, SqlResult, SqlState, states};
use teseladb_x509::pem::base64_decode_strict;

use super::hba::{ClientCert, Method, Peer, Rule};
use super::message::Body;
use super::out::AuthRequest;
use super::password::{
    NOBODY, PasswordType, parse_secret, password_type, verify_challenge, verify_password,
};
use super::start::Replication;
use crate::auth::{SaslServer, SaslStep};
use crate::errors::sqlstate;

const OAUTH: &str = "OAUTHBEARER";
/// The bytes that go in a challenge.
const SALT_LEN: usize = 4;
const SEPARATOR: char = '\x01';

/// What follows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// Send the request and wait for the answer.
    Ask(AuthRequest),
    /// Check a password against the directory of the rule.
    CheckDirectory(String),
    /// Check a token against the issuer of the rule.
    CheckToken(String),
    /// The client is who it says. The requests, if any, go before the one that accepts it.
    Accepted(Vec<AuthRequest>),
}

enum State {
    Password,
    Scram(Box<SaslServer>),
    /// The digest with these bytes was asked for.
    Challenge([u8; SALT_LEN]),
    OAuth,
    /// The answer to a bad token was sent; the client has to acknowledge it.
    OAuthRefused,
    /// The server checks something.
    Checking,
    Ended,
}

/// The names of a certificate that an authority of the node signed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CertNames {
    /// Its common name.
    pub common: Option<String>,
    /// Its whole name, as RFC 2253 writes it.
    pub whole: Option<String>,
}

/// What the server knows of the client before it proves anything.
pub struct Known<'a> {
    /// The secret of the role; `None` when the role is not there, has none or it expired.
    pub secret: Option<&'a str>,
    /// Its certificate, if it gave one that is valid.
    pub certificate: Option<CertNames>,
    /// The hash of the server's certificate, on an encrypted connection.
    pub binding: Option<Vec<u8>>,
    /// The random part of the server.
    pub nonce: String,
    /// The key that makes up the salt of a role that is not there.
    pub decoy_key: [u8; 32],
}

/// What a client that does not speak the protocol gives to prove who it is.
#[derive(Clone, PartialEq, Eq)]
pub enum Given {
    /// Its password.
    Password(String),
    /// Its certificate, which is [`Known::certificate`].
    Certificate,
    /// A token.
    Token(String),
}

/// The authentication of a connection.
pub struct Exchange {
    rule: Rule,
    user: String,
    secret: Option<String>,
    state: State,
    by_md5: bool,
    /// What was said of SCRAM until the proof.
    said: String,
    keys: Option<Keys>,
}

/// The keys that a client with the password has: its own and that of the server.
pub type Keys = ([u8; 32], [u8; 32]);

#[cold]
fn fatal(code: SqlState, message: impl Into<String>) -> SqlError {
    SqlError::message(Severity::Fatal, code, message)
}

#[cold]
fn malformed(detail: &str) -> SqlError {
    fatal(states::PROTOCOL_VIOLATION, "malformed OAUTHBEARER message").detail(detail)
}

/// What the client sent as its password (`recv_password_packet`).
fn sent_password(body: &[u8]) -> SqlResult<&[u8]> {
    let mut b = Body::new(body);
    let text = b
        .string()
        .and_then(|text| b.end().map(|()| text))
        .map_err(|_| fatal(states::PROTOCOL_VIOLATION, "invalid password packet size"))?;
    if text.is_empty() {
        return Err(fatal(states::INVALID_PASSWORD, "empty password returned by client"));
    }
    Ok(text)
}

/// The first message of the client, without how it is bound, and the answer.
fn agreed(body: &[u8], answer: &[u8]) -> String {
    let first = body.iter().position(|b| *b == 0).and_then(|at| body.get(at + 5..));
    let first = String::from_utf8_lossy(first.unwrap_or_default());
    let bare = first.splitn(3, ',').nth(2).unwrap_or_default();
    format!("{bare},{}", String::from_utf8_lossy(answer))
}

/// The keys of a proof that is good.
fn proved(kept: &Credentials, said: &str, body: &[u8]) -> Option<Keys> {
    let (last, proof) = std::str::from_utf8(body).ok()?.rsplit_once(",p=")?;
    let proof: [u8; 32] = base64_decode_strict(proof.as_bytes()).ok()?.try_into().ok()?;
    let signed = HashAlgorithm::Sha256.hmac(&kept.stored_key, format!("{said},{last}").as_bytes());
    let mut client = proof;
    client.iter_mut().zip(signed.as_ref()).for_each(|(a, b)| *a ^= b);
    Some((client, kept.server_key.as_slice().try_into().ok()?))
}

fn encryption(encrypted: bool) -> &'static str {
    if encrypted { "SSL encryption" } else { "no encryption" }
}

fn describe(peer: &Peer<'_>) -> (String, String) {
    let host =
        peer.address.map_or_else(|| "[local]".to_owned(), |ip| ip.to_canonical().to_string());
    let rest = match peer.replication {
        Replication::Physical => {
            format!("host \"{host}\", user \"{}\", {}", peer.user, encryption(peer.encrypted))
        }
        _ => format!(
            "host \"{host}\", user \"{}\", database \"{}\", {}",
            peer.user,
            peer.database,
            encryption(peer.encrypted)
        ),
    };
    let kind = match peer.replication {
        Replication::Physical => "replication connection",
        _ => "connection",
    };
    (kind.to_owned(), rest)
}

/// The error of a connection no rule fits.
pub fn no_rule(peer: &Peer<'_>) -> SqlError {
    let (kind, rest) = describe(peer);
    let message = match peer.replication {
        Replication::Physical => format!("no pg_hba.conf entry for {kind} from {rest}"),
        _ => format!("no pg_hba.conf entry for {rest}"),
    };
    fatal(states::INVALID_AUTHORIZATION_SPECIFICATION, message)
}

impl Exchange {
    /// Starts the method of a rule.
    pub fn new(rule: &Rule, peer: &Peer<'_>, known: Known<'_>) -> SqlResult<(Exchange, Next)> {
        let mut exchange = Exchange {
            rule: rule.clone(),
            user: peer.user.to_owned(),
            secret: known.secret.map(str::to_owned),
            state: State::Ended,
            by_md5: false,
            said: String::new(),
            keys: None,
        };
        if rule.client_cert != ClientCert::Off && known.certificate.is_none() {
            return Err(fatal(
                states::INVALID_AUTHORIZATION_SPECIFICATION,
                "connection requires a valid client certificate",
            ));
        }
        if rule.client_cert == ClientCert::Full {
            let names = known.certificate.unwrap_or_default();
            let name = if rule.whole_name { names.whole } else { names.common };
            // The node has no maps of names, and nobody is in a map that is not there.
            if rule.has_map() || name.as_deref() != Some(peer.user) {
                return Err(exchange.failed());
            }
        }
        let next = match rule.method {
            Method::Reject => {
                let (kind, rest) = describe(peer);
                return Err(fatal(
                    states::INVALID_AUTHORIZATION_SPECIFICATION,
                    format!("pg_hba.conf rejects {kind} for {rest}"),
                ));
            }
            Method::Trust | Method::Cert => Next::Accepted(Vec::new()),
            Method::Password | Method::Ldap => {
                exchange.state = State::Password;
                Next::Ask(AuthRequest::CleartextPassword)
            }
            Method::Md5 if known.secret.is_some_and(|s| password_type(s) == PasswordType::Md5) => {
                let mut salt = [0; SALT_LEN];
                salt.copy_from_slice(&md5(known.nonce.as_bytes())[..SALT_LEN]);
                exchange.state = State::Challenge(salt);
                Next::Ask(AuthRequest::Md5Password(salt))
            }
            Method::Md5 | Method::Scram => {
                let bound = known.binding.is_some();
                let sasl = SaslServer::new(known.binding, known.nonce, known.decoy_key);
                exchange.state = State::Scram(Box::new(sasl));
                let plain = [crate::auth::SCRAM_SHA_256];
                let all = [crate::auth::SCRAM_SHA_256_PLUS, crate::auth::SCRAM_SHA_256];
                Next::Ask(AuthRequest::Sasl(if bound { all.to_vec() } else { plain.to_vec() }))
            }
            Method::OAuth => {
                exchange.state = State::OAuth;
                Next::Ask(AuthRequest::Sasl(vec![OAUTH]))
            }
        };
        Ok((exchange, next))
    }

    /// The rule of the connection.
    pub fn rule(&self) -> &Rule {
        &self.rule
    }

    /// The error of a client that is not who it says: the same whatever was wrong.
    pub fn failed(&self) -> SqlError {
        let (kind, code) = match self.rule.method {
            Method::Password | Method::Md5 | Method::Scram => {
                ("password", states::INVALID_PASSWORD)
            }
            Method::Ldap => ("LDAP", states::INVALID_AUTHORIZATION_SPECIFICATION),
            Method::Cert => ("certificate", states::INVALID_AUTHORIZATION_SPECIFICATION),
            Method::OAuth => ("OAuth bearer", states::INVALID_AUTHORIZATION_SPECIFICATION),
            Method::Trust => ("\"trust\"", states::INVALID_AUTHORIZATION_SPECIFICATION),
            Method::Reject => {
                let message =
                    format!("authentication failed for user \"{}\": host rejected", self.user);
                return fatal(states::INVALID_AUTHORIZATION_SPECIFICATION, message);
            }
        };
        fatal(code, format!("{kind} authentication failed for user \"{}\"", self.user))
    }

    /// Goes on with all that a client gives at once, which has to be what the method asks for.
    pub fn given(&mut self, given: &Given) -> SqlResult<Next> {
        match (given, self.rule.method) {
            (Given::Password(password), Method::Password | Method::Md5 | Method::Scram) => {
                let secret = self.secret.as_deref();
                let good = verify_password(&self.user, secret.unwrap_or(NOBODY), password);
                if good && secret.is_some() && !password.is_empty() {
                    return Ok(Next::Accepted(Vec::new()));
                }
                Err(self.failed())
            }
            (Given::Password(password), Method::Ldap) if !password.is_empty() => {
                self.state = State::Checking;
                Ok(Next::CheckDirectory(password.clone()))
            }
            (Given::Token(token), Method::OAuth) => {
                self.state = State::Checking;
                Ok(Next::CheckToken(token.clone()))
            }
            // Its name was looked at with the rule.
            (Given::Certificate, Method::Cert) => Ok(Next::Accepted(Vec::new())),
            _ => {
                let (line, user) = (self.rule.line, &self.user);
                Err(fatal(
                    states::INVALID_AUTHORIZATION_SPECIFICATION,
                    format!(
                        "line {line} of pg_hba.conf asks user \"{user}\" for another credential"
                    ),
                ))
            }
        }
    }

    /// Takes the answer of the client.
    pub fn answer(&mut self, body: &[u8]) -> SqlResult<Next> {
        match std::mem::replace(&mut self.state, State::Ended) {
            State::Password => self.password(body),
            State::Scram(sasl) => self.scram(sasl, body),
            State::Challenge(salt) => self.challenge(salt, body),
            State::OAuth => self.oauth(body),
            State::OAuthRefused if body == [SEPARATOR as u8] => Err(self.failed()),
            State::OAuthRefused => Err(malformed("Client did not send a kvsep response.")),
            State::Checking | State::Ended => Err(fatal(
                states::PROTOCOL_VIOLATION,
                "unexpected answer to a request of authentication",
            )),
        }
    }

    fn challenge(&mut self, salt: [u8; SALT_LEN], body: &[u8]) -> SqlResult<Next> {
        let answer = sent_password(body)?;
        let good = self.secret.as_deref().is_some_and(|s| verify_challenge(s, answer, salt));
        self.by_md5 = good;
        if good { Ok(Next::Accepted(Vec::new())) } else { Err(self.failed()) }
    }

    /// The keys the client proved it had, when it came with SCRAM: with them it can be the client of another server.
    pub fn keys(&self) -> Option<Keys> {
        self.keys
    }

    /// Whether the client proved that it is the role with a digest that is no longer safe.
    pub fn by_md5(&self) -> bool {
        self.by_md5
    }

    fn password(&mut self, body: &[u8]) -> SqlResult<Next> {
        let text = sent_password(body)?;
        let password = std::str::from_utf8(text).map_err(|_| self.failed())?;
        if self.rule.method == Method::Ldap {
            self.state = State::Checking;
            return Ok(Next::CheckDirectory(password.to_owned()));
        }
        match &self.secret {
            Some(secret) if verify_password(&self.user, secret, password) => {
                Ok(Next::Accepted(Vec::new()))
            }
            _ => Err(self.failed()),
        }
    }

    fn scram(&mut self, mut sasl: Box<SaslServer>, body: &[u8]) -> SqlResult<Next> {
        let credentials = self.secret.as_deref().and_then(parse_secret);
        let kept = credentials.clone();
        let step = sasl.step(body, &self.user, credentials).map_err(|e| match e.code {
            sqlstate::PROTOCOL_VIOLATION => {
                fatal(states::PROTOCOL_VIOLATION, "malformed SCRAM message").detail(e.message)
            }
            _ => self.failed(),
        })?;
        Ok(match step {
            SaslStep::Continue(data) => {
                self.said = agreed(body, &data);
                self.state = State::Scram(sasl);
                Next::Ask(AuthRequest::SaslContinue(data))
            }
            SaslStep::Done(data) => {
                self.keys = kept.and_then(|c| proved(&c, &self.said, body));
                Next::Accepted(vec![AuthRequest::SaslFinal(data)])
            }
        })
    }

    fn oauth(&mut self, body: &[u8]) -> SqlResult<Next> {
        let mut b = Body::new(body);
        if b.string()? != OAUTH.as_bytes() {
            return Err(fatal(
                states::PROTOCOL_VIOLATION,
                "client selected an invalid SASL authentication mechanism",
            ));
        }
        let length = b.i32()?;
        if length == -1 {
            self.state = State::OAuth;
            return Ok(Next::Ask(AuthRequest::SaslContinue(Vec::new())));
        }
        let data = b.rest();
        if usize::try_from(length) != Ok(data.len()) || data.contains(&0) {
            return Err(malformed("Message length does not match input length."));
        }
        let text = std::str::from_utf8(data)
            .map_err(|_| malformed("Message contains an invalid value."))?;
        let header = bearer(text)?;
        match token(header) {
            Some(token) => {
                self.state = State::Checking;
                Ok(Next::CheckToken(token.to_owned()))
            }
            // Without a token the client asks where to get one.
            None => Ok(self.refuse()),
        }
    }

    /// Tells the client where to get a good token.
    fn refuse(&mut self) -> Next {
        let issuer = self.rule.option("issuer").unwrap_or_default();
        let known = if issuer.contains("/.well-known/") {
            issuer.to_owned()
        } else {
            format!("{issuer}/.well-known/openid-configuration")
        };
        let scope = self.rule.option("scope").unwrap_or_default();
        self.state = State::OAuthRefused;
        let answer = format!(
            "{{ \"status\": \"invalid_token\", \"openid-configuration\": {}, \"scope\": {} }}",
            quoted(&known),
            quoted(scope)
        );
        Next::Ask(AuthRequest::SaslContinue(answer.into_bytes()))
    }

    /// Goes on when the server has checked what it was asked to.
    pub fn checked(&mut self, good: bool) -> SqlResult<Next> {
        match (std::mem::replace(&mut self.state, State::Ended), good, self.rule.method) {
            (State::Checking, true, _) => Ok(Next::Accepted(Vec::new())),
            (State::Checking, false, Method::OAuth) => Ok(self.refuse()),
            _ => Err(self.failed()),
        }
    }
}

/// A text of JSON.
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '\n' => out += "\\n",
            '\r' => out += "\\r",
            '\t' => out += "\\t",
            c if c < ' ' => out += &format!("\\u{:04x}", u32::from(c)),
            c => out.push(c),
        }
    }
    out + "\""
}

fn shown(c: Option<char>) -> String {
    match c {
        Some(c @ '!'..='~') => format!("'{c}'"),
        c => format!("0x{:02x}", c.map_or(0, |c| c.to_string().as_bytes()[0])),
    }
}

/// The value of `auth` in the first message of the client.
fn bearer(text: &str) -> SqlResult<&str> {
    let mut chars = text.chars();
    match chars.next() {
        None => return Err(malformed("The message is empty.")),
        Some('p') => {
            return Err(malformed(
                "The server does not support channel binding for OAuth, but the client message includes channel binding data.",
            ));
        }
        Some('y' | 'n') => {}
        flag => {
            let flag = shown(flag);
            return Err(malformed(&format!("Unexpected channel-binding flag \"{flag}\".")));
        }
    }
    let comma = chars.next();
    if comma != Some(',') {
        let found = shown(comma);
        return Err(malformed(&format!("Comma expected, but found character \"{found}\".")));
    }
    match chars.next() {
        Some(',') => {}
        Some('a') => {
            return Err(fatal(
                states::FEATURE_NOT_SUPPORTED,
                "client uses authorization identity, but it is not supported",
            ));
        }
        other => {
            let found = shown(other);
            let detail = format!("Unexpected attribute \"{found}\" in client-first-message.");
            return Err(malformed(&detail));
        }
    }
    let separator = chars.next();
    if separator != Some(SEPARATOR) {
        let found = shown(separator);
        let detail = format!("Key-value separator expected, but found character \"{found}\".");
        return Err(malformed(&detail));
    }
    pairs(chars.as_str())
}

fn pairs(mut rest: &str) -> SqlResult<&str> {
    let mut auth = None;
    loop {
        if rest.is_empty() {
            return Err(malformed("Message did not contain a final terminator."));
        }
        let (pair, after) = rest
            .split_once(SEPARATOR)
            .ok_or_else(|| malformed("Message contains an unterminated key/value pair."))?;
        rest = after;
        if pair.is_empty() {
            break;
        }
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| malformed("Message contains a key without a value."))?;
        if key.is_empty() {
            return Err(malformed("Message contains an empty key name."));
        }
        if !key.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Err(malformed("Message contains an invalid key name."));
        }
        if !value.bytes().all(|b| matches!(b, b'!'..=b'~' | b' ' | b'\t' | b'\r' | b'\n')) {
            return Err(malformed("Message contains an invalid value."));
        }
        if key == "auth" && auth.replace(value).is_some() {
            return Err(malformed("Message contains multiple auth values."));
        }
    }
    let auth = auth.ok_or_else(|| malformed("Message does not contain an auth value."))?;
    if rest.is_empty() {
        Ok(auth)
    } else {
        Err(malformed("Message contains additional data after the final terminator."))
    }
}

/// The token of a header, if it has the form of one.
fn token(header: &str) -> Option<&str> {
    let (scheme, token) = header.split_at_checked(7)?;
    let token = token.trim_start_matches(' ');
    let body = token.trim_end_matches('=');
    let good = |b: u8| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b);
    (scheme.eq_ignore_ascii_case("bearer ") && !token.is_empty() && body.bytes().all(good))
        .then_some(token)
}

#[cfg(test)]
mod tests {
    use super::super::password::{build_secret, prepared};
    use super::*;
    use teseladb_auth::scram::{ClientSession, Mechanism};

    fn start(rule: &str, known: Known<'_>) -> SqlResult<(Exchange, Next)> {
        let rules = super::super::hba::parse(rule, "f").unwrap();
        let peer = Peer {
            address: Some("10.0.0.1".parse().unwrap()),
            encrypted: true,
            user: "ana",
            database: "app",
            replication: Replication::No,
        };
        Exchange::new(&rules[0], &peer, known)
    }

    fn known(secret: Option<&str>) -> Known<'_> {
        Known {
            secret,
            certificate: None,
            binding: None,
            nonce: "servernonce".into(),
            decoy_key: [3; 32],
        }
    }

    #[test]
    fn a_password_in_the_clear_is_checked() {
        let secret = build_secret("pw", b"0123456789abcdef", 4096);
        let rule = "host all all all password";
        let (mut e, next) = start(rule, known(Some(&secret))).unwrap();
        assert_eq!(next, Next::Ask(AuthRequest::CleartextPassword));
        assert_eq!(e.answer(b"pw\0").unwrap(), Next::Accepted(vec![]));
        let fail = |secret, body: &[u8]| start(rule, known(secret)).unwrap().0.answer(body);
        let wrong = fail(Some(&secret), b"no\0").unwrap_err();
        assert_eq!(wrong.message, "password authentication failed for user \"ana\"");
        assert_eq!((wrong.code, wrong.severity), (states::INVALID_PASSWORD, Severity::Fatal));
        assert_eq!(fail(None, b"pw\0").unwrap_err(), wrong);
        assert_eq!(fail(None, b"\0").unwrap_err().message, "empty password returned by client");
        assert_eq!(fail(None, b"a\0b\0").unwrap_err().message, "invalid password packet size");
    }

    #[test]
    fn a_digest_is_asked_for_when_the_role_has_one() {
        let hex = |of: &[u8]| md5(of).iter().map(|b| format!("{b:02x}")).collect::<String>();
        let secret = format!("md5{}", hex(b"pencilana"));
        let rule = "host all all all md5";
        let answer = |password: &str| {
            let (mut e, next) = start(rule, known(Some(&secret))).unwrap();
            let Next::Ask(AuthRequest::Md5Password(salt)) = next else { panic!("{next:?}") };
            let inner = hex(&[password.as_bytes(), b"ana"].concat());
            let body = format!("md5{}\0", hex(&[inner.as_bytes(), &salt].concat()));
            let accepted = e.answer(body.as_bytes());
            (accepted, e.by_md5())
        };
        assert_eq!(answer("pencil"), (Ok(Next::Accepted(vec![])), true));
        let (wrong, by_md5) = answer("pen");
        assert_eq!(wrong.unwrap_err().message, "password authentication failed for user \"ana\"");
        assert!(!by_md5);
        // Without a digest it is as the rule of the secrets.
        let (_, next) = start(rule, known(None)).unwrap();
        assert!(matches!(next, Next::Ask(AuthRequest::Sasl(_))));
    }

    fn scram(secret: Option<&str>, password: &str) -> SqlResult<Next> {
        let rule = "hostssl all all all scram-sha-256";
        let (mut e, next) = start(rule, known(secret)).unwrap();
        assert_eq!(next, Next::Ask(AuthRequest::Sasl(vec!["SCRAM-SHA-256"])));
        let mech = Mechanism::ScramSha256;
        let (mut client, first) =
            ClientSession::start(mech, "", &prepared(password), "clientnonce");
        let mut body = b"SCRAM-SHA-256\0".to_vec();
        body.extend_from_slice(&(first.len() as i32).to_be_bytes());
        body.extend_from_slice(&first);
        let Next::Ask(AuthRequest::SaslContinue(data)) = e.answer(&body)? else { panic!() };
        let last = client.respond(&data).unwrap();
        let next = e.answer(&last)?;
        // The digest of the key of the client is what the role keeps.
        let (own, server) = e.keys().unwrap();
        let kept = parse_secret(secret.unwrap()).unwrap();
        assert_eq!(HashAlgorithm::Sha256.hash(&own).as_ref(), kept.stored_key);
        assert_eq!(server.as_slice(), kept.server_key);
        Ok(next)
    }

    #[test]
    fn a_challenge_is_answered_without_sending_the_password() {
        let secret = build_secret("pw", b"0123456789abcdef", 4096);
        assert!(matches!(
            scram(Some(&secret), "pw").unwrap().clone(),
            Next::Accepted(last) if matches!(last[..], [AuthRequest::SaslFinal(_)])
        ));
        let wrong = scram(Some(&secret), "no").unwrap_err();
        assert_eq!(wrong.message, "password authentication failed for user \"ana\"");
        assert_eq!(scram(None, "pw").unwrap_err(), wrong);
    }

    #[test]
    fn a_rule_rejects_or_asks_for_a_certificate() {
        let e = start("host all all all reject", known(None)).err().unwrap();
        assert_eq!(
            e.message,
            "pg_hba.conf rejects connection for host \"10.0.0.1\", user \"ana\", database \"app\", SSL encryption"
        );
        let rule = "hostssl all all all cert";
        let none = start(rule, known(None)).err().unwrap();
        assert_eq!(none.message, "connection requires a valid client certificate");
        let with = |name: &str| {
            let certificate = Some(CertNames { common: Some(name.into()), whole: None });
            start(rule, Known { certificate, ..known(None) }).map(|(_, next)| next)
        };
        assert_eq!(with("ana").unwrap(), Next::Accepted(vec![]));
        let other = with("bob").unwrap_err();
        assert_eq!(other.message, "certificate authentication failed for user \"ana\"");
    }

    #[test]
    fn a_map_of_names_that_is_not_there_lets_nobody_in() {
        let certificate = Some(CertNames { common: Some("ana".into()), whole: None });
        let known = Known { certificate, ..known(None) };
        let e = start("hostssl all all all cert map=m", known).err().unwrap();
        assert_eq!(e.message, "certificate authentication failed for user \"ana\"");
    }

    fn first(text: &str) -> Vec<u8> {
        [b"OAUTHBEARER\0", &(text.len() as i32).to_be_bytes()[..], text.as_bytes()].concat()
    }

    #[test]
    fn a_token_is_checked_by_the_server_and_a_bad_one_says_where_to_get_another() {
        let rule = "host all all all oauth issuer=https://id.example.com scope=openid";
        let begin = || start(rule, known(None)).unwrap().0;
        let token = first("n,,\x01auth=Bearer abc.def=\x01\x01");
        let mut e = begin();
        assert_eq!(e.answer(&token).unwrap(), Next::CheckToken("abc.def=".into()));
        assert_eq!(e.checked(true).unwrap(), Next::Accepted(vec![]));
        let mut e = begin();
        e.answer(&token).unwrap();
        let Next::Ask(AuthRequest::SaslContinue(json)) = e.checked(false).unwrap() else {
            panic!()
        };
        assert_eq!(
            String::from_utf8(json).unwrap(),
            "{ \"status\": \"invalid_token\", \"openid-configuration\": \"https://id.example.com/.well-known/openid-configuration\", \"scope\": \"openid\" }"
        );
        let refused = e.answer(b"\x01").unwrap_err();
        assert_eq!(refused.message, "OAuth bearer authentication failed for user \"ana\"");
        let detail = |text| begin().answer(&first(text)).unwrap_err().fields.detail.unwrap();
        for (text, expected) in [
            ("x,,", "Unexpected channel-binding flag \"'x'\"."),
            ("n;", "Comma expected, but found character \"';'\"."),
            ("n,b", "Unexpected attribute \"'b'\" in client-first-message."),
            ("n,,\x01auth", "Message contains an unterminated key/value pair."),
            ("n,,\x01auth=a\x01", "Message did not contain a final terminator."),
            ("n,,\x01auth=a\x01auth=b\x01\x01", "Message contains multiple auth values."),
            ("n,,\x01x=a\x01\x01", "Message does not contain an auth value."),
        ] {
            assert_eq!(detail(text), expected);
        }
    }

    #[test]
    fn a_directory_is_asked_by_the_server() {
        let rule = "host all all all ldap ldapserver=d ldapprefix=cn=";
        let (mut e, _) = start(rule, known(None)).unwrap();
        assert_eq!(e.answer(b"pw\0").unwrap(), Next::CheckDirectory("pw".into()));
        let failed = e.checked(false).unwrap_err();
        assert_eq!(failed.message, "LDAP authentication failed for user \"ana\"");
    }
}
