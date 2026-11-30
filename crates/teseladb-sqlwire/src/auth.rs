//! SASL authentication of the BI protocol (025 FR-071, research.md R10): SCRAM-SHA-256 and, over TLS,
//! SCRAM-SHA-256-PLUS bound to the server's certificate, on the SCRAM of `teseladb-auth` and the credentials the
//! node already stores for the drivers' port (salt, iterations, `StoredKey` and `ServerKey`): nothing new is stored.
//!
//! A user that does not exist, or that has no SCRAM-SHA-256 credentials, goes through the same exchange with a salt
//! and keys derived from its name by the node's key, and fails at the end with the same `28P01` as a wrong
//! password: the answers do not say whether a user exists.

use teseladb_auth::scram::{
    ClientFirst, Credentials, Mechanism, ScramError, ServerSession, TLS_SERVER_END_POINT,
};
use teseladb_crypto::HashAlgorithm;

use crate::errors::{SqlError, sqlstate};
use crate::messages::Backend;

/// The mechanism bound to the channel.
pub const SCRAM_SHA_256_PLUS: &str = "SCRAM-SHA-256-PLUS";
/// The mechanism without binding.
pub const SCRAM_SHA_256: &str = "SCRAM-SHA-256";
/// The message every failed authentication gets.
const FAILED: &str = "password authentication failed";

/// What the exchange answers to a client's message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaslStep {
    /// `AuthenticationSASLContinue` with these bytes.
    Continue(Vec<u8>),
    /// `AuthenticationSASLFinal` with these bytes; `AuthenticationOk` follows.
    Done(Vec<u8>),
}

enum State {
    Waiting,
    Started(ServerSession, bool),
    Finished,
}

/// The node's side of one SASL exchange.
pub struct SaslServer {
    binding: Option<Vec<u8>>,
    server_nonce: String,
    decoy_key: [u8; 32],
    state: State,
}

/// The failure every bad credential gets.
pub fn failed() -> SqlError {
    SqlError::fatal(sqlstate::INVALID_PASSWORD, FAILED)
}

fn malformed(e: ScramError) -> SqlError {
    match e {
        ScramError::AuthenticationFailed => failed(),
        other => SqlError::fatal(sqlstate::PROTOCOL_VIOLATION, other.to_string()),
    }
}

/// The SASL initial response: the mechanism and the client's first message.
fn initial_response(payload: &[u8]) -> Result<(&str, &[u8]), SqlError> {
    let bad = || SqlError::fatal(sqlstate::PROTOCOL_VIOLATION, "invalid SASL initial response");
    let nul = payload.iter().position(|&b| b == 0).ok_or_else(bad)?;
    let mechanism = std::str::from_utf8(&payload[..nul]).map_err(|_| bad())?;
    let rest = &payload[nul + 1..];
    let len_bytes: [u8; 4] = rest.get(..4).ok_or_else(bad)?.try_into().map_err(|_| bad())?;
    let len = i32::from_be_bytes(len_bytes);
    let data = &rest[4..];
    if usize::try_from(len).ok() != Some(data.len()) {
        return Err(bad());
    }
    Ok((mechanism, data))
}

impl SaslServer {
    /// An exchange on a connection. `binding` is the hash of the server's certificate when the connection runs
    /// over TLS (RFC 5929, `tls-server-end-point`): only then is the bound mechanism offered. `server_nonce` is
    /// the node's random part of the nonce and `decoy_key` the node's key for the users that do not exist.
    pub fn new(binding: Option<Vec<u8>>, server_nonce: String, decoy_key: [u8; 32]) -> SaslServer {
        SaslServer { binding, server_nonce, decoy_key, state: State::Waiting }
    }

    /// The mechanisms offered, the bound one first.
    pub fn offer(&self) -> Backend {
        let mut mechanisms = Vec::with_capacity(2);
        if self.binding.is_some() {
            mechanisms.push(SCRAM_SHA_256_PLUS.to_owned());
        }
        mechanisms.push(SCRAM_SHA_256.to_owned());
        Backend::AuthenticationSasl(mechanisms)
    }

    /// Credentials that never verify, the same for the same name: what an unknown user is answered with.
    fn decoy(&self, user: &str) -> Credentials {
        let mech = Mechanism::ScramSha256;
        let mac = |label: &[u8]| {
            let mut data = label.to_vec();
            data.extend_from_slice(user.as_bytes());
            HashAlgorithm::Sha256.hmac(&self.decoy_key, &data).as_ref().to_vec()
        };
        let mut salt = mac(b"salt");
        salt.truncate(mech.salt_len());
        Credentials {
            iterations: mech.default_iterations(),
            salt,
            stored_key: mac(b"stored"),
            server_key: mac(b"server"),
        }
    }

    /// Takes a client's `p` message. `user` and `credentials` are those of the start: `credentials` is `None` for a
    /// user that does not exist or has no SCRAM-SHA-256 credentials.
    pub fn step(
        &mut self,
        payload: &[u8],
        user: &str,
        credentials: Option<Credentials>,
    ) -> Result<SaslStep, SqlError> {
        match std::mem::replace(&mut self.state, State::Finished) {
            State::Waiting => {
                let (mechanism, data) = initial_response(payload)?;
                let first = ClientFirst::parse_with_channel_binding(data).map_err(malformed)?;
                let bound = match (mechanism, first.channel_binding()) {
                    (SCRAM_SHA_256_PLUS, Some(TLS_SERVER_END_POINT)) if self.binding.is_some() => {
                        true
                    }
                    // The client says it can bind but thinks the node cannot: over TLS it can, so the offer
                    // was changed on the way (RFC 5802, section 6).
                    (SCRAM_SHA_256, None)
                        if !(first.thinks_server_lacks_binding() && self.binding.is_some()) =>
                    {
                        false
                    }
                    (SCRAM_SHA_256 | SCRAM_SHA_256_PLUS, _) => return Err(failed()),
                    _ => {
                        return Err(SqlError::fatal(
                            sqlstate::PROTOCOL_VIOLATION,
                            format!("SASL mechanism {mechanism} is not offered"),
                        ));
                    }
                };
                // The user is the one of the start; the SCRAM user name, empty or not, is not used.
                let found = credentials.is_some();
                let creds = credentials.unwrap_or_else(|| self.decoy(user));
                let mech = Mechanism::ScramSha256;
                let (session, server_first) = match (&self.binding, bound) {
                    (Some(data), true) => ServerSession::start_with_channel_binding(
                        mech,
                        &first,
                        creds,
                        &self.server_nonce,
                        data.clone(),
                    ),
                    _ => ServerSession::start(mech, &first, creds, &self.server_nonce),
                };
                self.state = State::Started(session, found);
                Ok(SaslStep::Continue(server_first))
            }
            State::Started(mut session, found) => {
                let last = session.finish(payload).map_err(malformed)?;
                if !found {
                    return Err(failed());
                }
                Ok(SaslStep::Done(last))
            }
            State::Finished => {
                Err(SqlError::fatal(sqlstate::PROTOCOL_VIOLATION, "SASL message out of order"))
            }
        }
    }
}
