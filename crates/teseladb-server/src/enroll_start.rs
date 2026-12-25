//! The start of a node that enrolls (013 FR-005): steps 1 to 3 of `pki-and-enrollment.md`. A step cut halfway (nobody
//! answers, the connection closes, the cluster takes too long) is asked again with the same key, which stays in the data
//! directory until the enrollment ends: a token already used by that key still serves it.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use teseladb_io::handshake::{HandshakeError, request_enroll};
use teseladb_io::peer::{EnrollAccepted, EnrollRequest};
use teseladb_tls::{ClientConfig, Trust};
use teseladb_x509::{Certificate, PrivateKey};

use crate::enroll::{self, Token};
use crate::log::Logger;
use crate::{error_text, pki};

/// Longest a node keeps asking before it gives up: as long as it keeps trying to join.
pub const DEADLINE: Duration = crate::node::JOIN_DEADLINE;
/// Pause between two rounds over the addresses of `--join`.
const PAUSE: Duration = Duration::from_millis(500);
/// Least time between two log lines about rounds that failed.
const REPORT: Duration = Duration::from_secs(10);

/// What a node enrolls with.
pub struct Enrollment<'a> {
    /// The text of `--enroll-token`.
    pub token: &'a str,
    /// The addresses of `--join`.
    pub seeds: &'a [String],
    /// The names of its certificate, comma separated.
    pub names: String,
    /// Its data directory.
    pub dir: &'a Path,
    /// Only the algorithms FIPS approves (`--tlsFIPSMode`).
    pub fips: bool,
}

/// Why an address did not enroll the node.
#[derive(Debug, PartialEq, Eq)]
enum Failure {
    /// The same request may be taken later.
    Later(String),
    /// This address will not take it, and another one may.
    Here(String),
    /// The cluster refuses it.
    Refused(String),
}

/// Enrolls the node and leaves its PKI in the data directory, asking for at most `within`. The error names the step.
pub fn enroll(
    e: &Enrollment<'_>,
    within: Duration,
    log: &Logger,
    random: &mut dyn FnMut(&mut [u8]) -> std::io::Result<()>,
) -> Result<(), String> {
    let token = Token::parse(e.token).map_err(error_text)?;
    if e.seeds.is_empty() {
        return Err("--enroll-token needs --join <ip:port>".to_owned());
    }
    let key = pki::enrolling_key(e.dir, random).map_err(error_text)?;
    let request = EnrollRequest {
        token_id: token.id,
        secret: token.secret,
        name: e.names.clone(),
        public_key: key.public_key().to_spki(),
    };
    let trust = Trust { pinned: Some(token.fingerprint), ..Trust::anchors(Vec::new()) };
    let client = ClientConfig::new(trust);
    let client = Arc::new(if e.fips { client.fips() } else { client });
    let report = |failures: &str| {
        log.info("enrollment not finished: asking again", &[("last", &failures)]);
    };
    let accepted =
        ask(e.seeds, within, &report, |seed| read(seed, request_enroll(seed, &request, &client)))?;
    write(e.dir, &token, &key, &accepted, random)
}

/// Asks each of `seeds` in turn, round after round, until one takes the node, the cluster refuses it, none may take it
/// later, or `within` passes.
fn ask<T>(
    seeds: &[String],
    within: Duration,
    report: &dyn Fn(&str),
    mut one: impl FnMut(&str) -> Result<T, Failure>,
) -> Result<T, String> {
    let end = Instant::now() + within;
    let mut next_report = Instant::now();
    loop {
        let mut failures = Vec::new();
        let mut again = false;
        for seed in seeds {
            match one(seed) {
                Ok(taken) => return Ok(taken),
                Err(Failure::Refused(why)) => return Err(why),
                Err(Failure::Here(why)) => failures.push(why),
                Err(Failure::Later(why)) => {
                    again = true;
                    failures.push(why);
                }
            }
        }
        let failures = failures.join("; ");
        if !again {
            return Err(failures);
        }
        let now = Instant::now();
        if now >= end {
            return Err(format!(
                "{failures}. Start the node again with the same options: the token serves this data directory until it \
                 expires"
            ));
        }
        if now >= next_report {
            report(&failures);
            next_report = now + REPORT;
        }
        std::thread::sleep(PAUSE);
    }
}

/// What the answer of `seed` means.
fn read(
    seed: &str,
    answer: Result<Result<EnrollAccepted, String>, HandshakeError>,
) -> Result<EnrollAccepted, Failure> {
    let step =
        |why: String| format!("enrollment, steps 1-2 (TLS with {seed} and the request): {why}");
    match answer {
        Ok(Ok(accepted)) => Ok(accepted),
        Ok(Err(why)) => {
            let step = |why: &str| format!("enrollment, step 3 ({seed} refused it): {why}");
            Err(match why.strip_prefix(enroll::LATER) {
                Some(why) => Failure::Later(step(why)),
                None => Failure::Refused(step(&why)),
            })
        }
        Err(HandshakeError::Io(e)) if teseladb_io::secure::distrusted(&e) => {
            Err(Failure::Here(step(format!(
                "{e}; check that --join and the token are of the same cluster, or create another token in that one with \
                 `teseladb admin token create`"
            ))))
        }
        Err(HandshakeError::Io(e)) => Err(Failure::Later(step(e.to_string()))),
        Err(e) => Err(Failure::Here(step(e.to_string()))),
    }
}

/// Checks what the cluster answered and leaves it in the data directory.
fn write(
    dir: &Path,
    token: &Token,
    key: &PrivateKey,
    accepted: &EnrollAccepted,
    random: &mut dyn FnMut(&mut [u8]) -> std::io::Result<()>,
) -> Result<(), String> {
    let bad = |what: &str| format!("enrollment, step 3: the answer {what}");
    let ca = Certificate::from_der(&accepted.ca).map_err(|_| bad("has no CA"))?;
    if enroll::fingerprint(&ca) != token.fingerprint {
        return Err(bad("names another CA"));
    }
    let cert =
        Certificate::from_der(&accepted.certificate).map_err(|_| bad("has no certificate"))?;
    if cert.public_key != key.public_key() || cert.verify_signed_by(&ca.public_key).is_err() {
        return Err(bad("has a certificate that is not this node's"));
    }
    let (master, ca_key) = enroll::open_sealed(key, &accepted.sealed).map_err(error_text)?;
    pki::write_enrolled(dir, &master, &ca, &ca_key, key, &cert, random).map_err(error_text)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn seeds() -> Vec<String> {
        vec!["a:1".to_owned(), "b:2".to_owned()]
    }

    /// Asks with these answers, one each time: the outcome, how many were taken and the rounds reported.
    fn asked(
        within: Duration,
        answers: Vec<Result<u8, Failure>>,
    ) -> (Result<u8, String>, usize, usize) {
        let reports = std::cell::Cell::new(0);
        let report = |_: &str| reports.set(reports.get() + 1);
        let mut left = answers.into_iter();
        let mut taken = 0;
        let got = ask(&seeds(), within, &report, |_| {
            taken += 1;
            left.next().unwrap_or_else(|| Err(Failure::Later("cut".into())))
        });
        (got, taken, reports.get())
    }

    fn later() -> Result<u8, Failure> {
        Err(Failure::Later("cut".into()))
    }

    fn here() -> Result<u8, Failure> {
        Err(Failure::Here("another CA".into()))
    }

    #[test]
    fn a_cut_is_asked_again_until_someone_takes_the_node() {
        assert_eq!(asked(DEADLINE, vec![later(), Ok(1)]), (Ok(1), 2, 0));
        assert_eq!(asked(DEADLINE, vec![later(), here(), later(), Ok(1)]), (Ok(1), 4, 1));
    }

    #[test]
    fn what_does_not_change_ends_at_once() {
        let refused = || Err(Failure::Refused("used".into()));
        assert_eq!(asked(DEADLINE, vec![later(), refused()]), (Err("used".into()), 2, 0));
        let both = "another CA; another CA".to_owned();
        assert_eq!(asked(DEADLINE, vec![here(), here()]), (Err(both), 2, 0));
    }

    #[test]
    fn once_the_time_passes_it_says_how_to_go_on() {
        let (got, taken, _) = asked(Duration::ZERO, Vec::new());
        let why = got.unwrap_err();
        assert!(why.starts_with("cut; cut. ") && why.contains("same options"), "{why}");
        assert_eq!(taken, 2);
    }

    #[test]
    fn an_answer_says_whether_to_ask_again() {
        let io = |e: std::io::Error| read("a:1", Err(HandshakeError::Io(e))).unwrap_err();
        let Failure::Later(why) = io(std::io::ErrorKind::ConnectionReset.into()) else { panic!() };
        assert!(why.contains("steps 1-2") && why.contains("a:1"), "{why}");
        let untrusted = teseladb_tls::Error::Certificate(teseladb_x509::Error::UnknownIssuer);
        let distrusted = std::io::Error::new(std::io::ErrorKind::InvalidData, untrusted);
        let Failure::Here(why) = io(distrusted) else { panic!() };
        assert!(why.contains("token create"), "{why}");
        let refused = |why: &str| read("a:1", Ok(Err(why.to_owned()))).unwrap_err();
        let step = |why: &str| format!("enrollment, step 3 (a:1 refused it): {why}");
        assert_eq!(refused("no"), Failure::Refused(step("no")));
        assert_eq!(refused(&format!("{}busy", enroll::LATER)), Failure::Later(step("busy")));
        let other = read("a:1", Err(HandshakeError::UnexpectedFrame)).unwrap_err();
        assert!(matches!(other, Failure::Here(_)), "{other:?}");
    }
}
