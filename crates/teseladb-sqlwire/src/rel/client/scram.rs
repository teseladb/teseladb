//! Translated from fe-auth-scram.c of the client library of the reference (see the NOTICE of teseladb-rel-session): the
//! proof of a password, from the side of the client.

use teseladb_crypto::pbkdf2::pbkdf2;
use teseladb_crypto::{HashAlgorithm, Sha256, ct};
use teseladb_x509::pem::{base64_decode_strict, base64_encode};

use crate::rel::password::prepared;

/// The length of the keys.
pub(super) const KEY: usize = 32;
/// The bytes of random the exchange needs.
pub(super) const NONCE: usize = 18;

/// How the exchange is bound to the channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Bound {
    /// To the certificate of the server, with its hash.
    To(Vec<u8>),
    /// The client could, and believes the server cannot.
    ServerCannot,
    /// The client does not.
    No,
}

/// What proves who the client is.
#[derive(Clone)]
pub(super) enum Proof {
    /// The password.
    Password(String),
    /// The keys that come from it: that of the client and that of the server.
    Keys(Box<([u8; KEY], [u8; KEY])>),
}

/// The exchange.
pub(super) struct Exchange {
    proof: Proof,
    bound: Bound,
    nonce: String,
    bare: String,
    signature: Option<Vec<u8>>,
    finished: bool,
}

fn header(bound: &Bound) -> &'static str {
    match bound {
        Bound::To(_) => "p=tls-server-end-point,,",
        Bound::ServerCannot => "y,,",
        Bound::No => "n,,",
    }
}

/// Reads an attribute, and what follows it.
fn attribute(input: &str, name: char) -> Result<(&str, &str), String> {
    let rest = input
        .strip_prefix(name)
        .ok_or_else(|| format!("malformed SCRAM message (attribute \"{name}\" expected)"))?;
    let rest = rest.strip_prefix('=').ok_or_else(|| {
        format!("malformed SCRAM message (expected character \"=\" for attribute \"{name}\")")
    })?;
    Ok(rest.split_once(',').unwrap_or((rest, "")))
}

fn text(message: &[u8]) -> Result<&str, String> {
    if message.is_empty() {
        return Err("malformed SCRAM message (empty message)".into());
    }
    if message.contains(&0) {
        return Err("malformed SCRAM message (length mismatch)".into());
    }
    std::str::from_utf8(message).map_err(|_| "malformed SCRAM message (length mismatch)".into())
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    HashAlgorithm::Sha256.hmac(key, data).as_ref().to_vec()
}

impl Exchange {
    /// Starts one, with its first message.
    pub(super) fn new(proof: Proof, bound: Bound, random: &[u8; NONCE]) -> (Exchange, Vec<u8>) {
        let nonce = base64_encode(random);
        // The server uses the role of the packet that started the connection.
        let bare = format!("n=,r={nonce}");
        let first = format!("{}{bare}", header(&bound));
        let exchange = Exchange { proof, bound, nonce, bare, signature: None, finished: false };
        (exchange, first.into_bytes())
    }

    /// Whether the exchange ended bound to the channel.
    pub(super) fn is_bound(&self) -> bool {
        self.finished && matches!(self.bound, Bound::To(_))
    }

    /// Whether the server proved that it knows the password.
    pub(super) fn is_finished(&self) -> bool {
        self.finished
    }

    /// Answers a message of the server; nothing after the last one.
    pub(super) fn answer(&mut self, message: &[u8]) -> Result<Option<Vec<u8>>, String> {
        let message = text(message)?;
        match self.signature.take() {
            _ if self.finished => Err("invalid SCRAM exchange state".into()),
            None => self.prove(message).map(Some),
            Some(expected) => self.check(message, &expected).map(|()| None),
        }
    }

    fn prove(&mut self, first: &str) -> Result<Vec<u8>, String> {
        let (nonce, rest) = attribute(first, 'r')?;
        if !nonce.starts_with(&self.nonce) {
            return Err("invalid SCRAM response (nonce mismatch)".into());
        }
        let (salt, rest) = attribute(rest, 's')?;
        let salt = base64_decode_strict(salt.as_bytes())
            .map_err(|_| "malformed SCRAM message (invalid salt)".to_owned())?;
        let (iterations, rest) = attribute(rest, 'i')?;
        let iterations = iterations
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=i32::MAX.unsigned_abs()).contains(n))
            .ok_or("malformed SCRAM message (invalid iteration count)")?;
        if !rest.is_empty() {
            return Err(
                "malformed SCRAM message (garbage at end of server-first-message)".to_owned()
            );
        }
        let (client, server) = match &self.proof {
            Proof::Keys(keys) => (keys.0.to_vec(), keys.1.to_vec()),
            Proof::Password(password) => {
                let mut salted = [0; KEY];
                pbkdf2::<Sha256>(&prepared(password), &salt, iterations, &mut salted);
                (hmac(&salted, b"Client Key"), hmac(&salted, b"Server Key"))
            }
        };
        let mut channel = header(&self.bound).as_bytes().to_vec();
        if let Bound::To(hash) = &self.bound {
            channel.extend_from_slice(hash);
        }
        let last = format!("c={},r={nonce}", base64_encode(&channel));
        let all = format!("{},{first},{last}", self.bare);
        let stored = HashAlgorithm::Sha256.hash(&client);
        let signed = hmac(stored.as_ref(), all.as_bytes());
        let proof: Vec<u8> = client.iter().zip(&signed).map(|(a, b)| a ^ b).collect();
        self.signature = Some(hmac(&server, all.as_bytes()));
        Ok(format!("{last},p={}", base64_encode(&proof)).into_bytes())
    }

    fn check(&mut self, last: &str, expected: &[u8]) -> Result<(), String> {
        if last.starts_with('e') {
            let (error, _) = attribute(last, 'e')?;
            return Err(format!("error received from server in SCRAM exchange: {error}"));
        }
        let (signature, rest) = attribute(last, 'v')?;
        if !rest.is_empty() {
            return Err(
                "malformed SCRAM message (garbage at end of server-final-message)".to_owned()
            );
        }
        let signature = base64_decode_strict(signature.as_bytes())
            .ok()
            .filter(|s| s.len() == KEY)
            .ok_or("malformed SCRAM message (invalid server signature)")?;
        if !ct::ct_eq(&signature, expected) {
            return Err("incorrect server signature".into());
        }
        self.finished = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The example of RFC 7677, whose first message carries the name of the user.
    #[test]
    fn the_example_of_the_standard_is_proved_and_checked() {
        let (mut e, first) =
            Exchange::new(Proof::Password("pencil".into()), Bound::No, &[7; NONCE]);
        assert_eq!(first, format!("n,,n=,r={}", base64_encode(&[7; NONCE])).into_bytes());
        e.nonce = "rOprNGfwEbeRWgbNEkqO".into();
        e.bare = "n=user,r=rOprNGfwEbeRWgbNEkqO".into();
        let server = "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
        let answer = e.answer(server.as_bytes()).unwrap().unwrap();
        assert_eq!(
            String::from_utf8(answer).unwrap(),
            "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ="
        );
        let last = b"v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=";
        assert_eq!(e.answer(last).unwrap(), None);
        assert!(e.is_finished() && !e.is_bound());
    }

    #[test]
    fn a_server_that_does_not_follow_the_exchange_is_told() {
        let start = || Exchange::new(Proof::Password("x".into()), Bound::No, &[1; NONCE]).0;
        let fail = |message: &str| start().answer(message.as_bytes()).unwrap_err();
        let nonce = base64_encode(&[1; NONCE]);
        assert_eq!(fail(""), "malformed SCRAM message (empty message)");
        assert_eq!(fail("x=1"), "malformed SCRAM message (attribute \"r\" expected)");
        assert_eq!(
            fail("r1"),
            "malformed SCRAM message (expected character \"=\" for attribute \"r\")"
        );
        assert_eq!(fail("r=other,s=,i=1"), "invalid SCRAM response (nonce mismatch)");
        assert_eq!(fail(&format!("r={nonce}z,s=*,i=1")), "malformed SCRAM message (invalid salt)");
        assert_eq!(
            fail(&format!("r={nonce}z,s=AAAA,i=0")),
            "malformed SCRAM message (invalid iteration count)"
        );
        let mut e = start();
        e.answer(format!("r={nonce}z,s=AAAA,i=1").as_bytes()).unwrap();
        assert_eq!(
            e.answer(b"e=no").unwrap_err(),
            "error received from server in SCRAM exchange: no"
        );
        let mut e = start();
        e.answer(format!("r={nonce}z,s=AAAA,i=1").as_bytes()).unwrap();
        let wrong = format!("v={}", base64_encode(&[0; KEY]));
        assert_eq!(e.answer(wrong.as_bytes()).unwrap_err(), "incorrect server signature");
        assert!(!e.is_finished());
    }
}
