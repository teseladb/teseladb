//! The client of the protocol against the start and the authentication of the server, in memory, and what it does with a
//! server that says anything (036 T015).

use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use teseladb_crypto::ec::NamedCurve;
use teseladb_names::rel::ALPN;
use teseladb_rel_core::remote::{Answer, Block, Copied, Request};
use teseladb_sqlwire::rel::auth::{Exchange, Known, Next};
use teseladb_sqlwire::rel::client::{
    Again, Conversation, Files, Login, Options, RANDOM, Start as Opening, Step, Taken, tls_config,
};
use teseladb_sqlwire::rel::frame::Frames;
use teseladb_sqlwire::rel::hba::{self, Peer};
use teseladb_sqlwire::rel::out::{self, AuthRequest};
use teseladb_sqlwire::rel::password::build_secret;
use teseladb_sqlwire::rel::start::{self, Start};
use teseladb_tls::{CertifiedKey, Connection, ENTROPY_LEN, ServerConfig, Version};
use teseladb_x509::ext::GeneralName;
use teseladb_x509::generate::{self, CertificateParams};
use teseladb_x509::{Certificate, Name, PrivateKey, oid};

const NOW_MS: i64 = 1_800_000_000_000;
const HOST: &str = "db.test";
const PASSWORD: &str = "pencil";

struct Pki {
    config: Arc<ServerConfig>,
    ca: Certificate,
    leaf: Certificate,
}

/// The one file there is: the certificate of the authority.
struct Root(Certificate);

impl Files for Root {
    fn read(&self, path: &str) -> Option<Result<String, String>> {
        (path == "ca").then(|| Ok(self.0.to_pem()))
    }

    fn is_shared(&self, _: &str) -> bool {
        false
    }

    fn system_roots(&self) -> Result<Vec<Certificate>, String> {
        Ok(vec![self.0.clone()])
    }
}

fn pki() -> Pki {
    pki_of(1)
}

fn pki_of(seed: u8) -> Pki {
    let key = |n| PrivateKey::generate_ec(NamedCurve::P256, &[seed + n; 40]).expect("a key");
    let now = NOW_MS / 1000;
    let params = |serial, name| {
        let name = Name::build(&[(oid::COMMON_NAME, name)]);
        CertificateParams::node([serial; 16], name, now - 60, now + 86_400)
    };
    let mut p = params(1, "CA");
    p.ca = Some(None);
    p.ext_key_usage.clear();
    let ca_key = key(1);
    let ca = generate::self_signed(&p, &ca_key).expect("an authority");
    let mut p = params(2, "common.test");
    p.alt_names = vec![GeneralName::Dns(HOST.into()), GeneralName::Dns("*.wild.test".into())];
    let leaf = generate::issue(&p, &key(2).public_key(), &ca, &ca_key).expect("a certificate");
    let config = ServerConfig {
        alpn: vec![ALPN.as_bytes().to_vec()],
        min_version: Version::Tls12,
        ..ServerConfig::new(CertifiedKey { chain: vec![leaf.clone()], key: key(2) })
    };
    Pki { config: Arc::new(config), ca, leaf }
}

/// A server that lets in whoever its rule says.
struct Server<'a> {
    pki: &'a Pki,
    rule: &'a str,
    tls: Option<Connection>,
    start: Start,
    frames: Frames,
    login: Option<Exchange>,
}

impl Server<'_> {
    fn says(&mut self, plain: Vec<u8>) -> Vec<u8> {
        match &mut self.tls {
            Some(tls) => {
                if !plain.is_empty() {
                    tls.write(&plain).expect("written");
                }
                tls.take_output()
            }
            None => plain,
        }
    }

    fn next(&mut self, next: Next, plain: &mut Vec<u8>) {
        match next {
            Next::Ask(request) => out::authentication(plain, &request),
            Next::Accepted(last) => {
                last.iter().for_each(|r| out::authentication(plain, r));
                out::authentication(plain, &AuthRequest::Ok);
                out::parameter_status(plain, "server_version", b"19.0");
                plain.extend_from_slice(b"K\0\0\0\x0c\0\0\0\x07abcd");
                plain.extend_from_slice(b"Z\0\0\0\x05I");
            }
            other => panic!("{other:?}"),
        }
    }

    /// Takes what a client sent and answers.
    fn hear(&mut self, bytes: &[u8]) -> Vec<u8> {
        if let Some(tls) = &mut self.tls {
            tls.feed(bytes).expect("the encryption");
            let plain = tls.read();
            self.frames.push(&plain);
            if !tls.is_handshaking() && !self.start.is_encrypted() {
                self.start.encrypted(true).expect("encrypted");
            }
        } else {
            self.frames.push(bytes);
        }
        let mut plain = Vec::new();
        if let Some(login) = &mut self.login {
            if let Some(message) = self.frames.read().expect("a message") {
                match login.answer(&message.body) {
                    Ok(next) => self.next(next, &mut plain),
                    Err(e) => out::error(&mut plain, &e, &|t| t.as_bytes().to_vec()),
                }
            }
            return self.says(plain);
        }
        if self.frames.waiting().is_empty() {
            return self.says(plain);
        }
        match self.start.receive(&mut self.frames, &mut plain).expect("a start") {
            start::Step::Wait | start::Step::Cancel(_) => {}
            start::Step::Tls => {
                self.tls =
                    Some(Connection::server(self.pki.config.clone(), NOW_MS, &[9; ENTROPY_LEN]));
                return plain;
            }
            start::Step::Started(startup) => {
                let encrypted = self.start.is_encrypted();
                let secret = build_secret(PASSWORD, b"0123456789abcdef", 4096);
                let known = Known {
                    secret: Some(&secret),
                    certificate: None,
                    binding: encrypted
                        .then(|| teseladb_crypto::sha256(self.pki.leaf.der()).to_vec()),
                    nonce: "servernonce".into(),
                    decoy_key: [3; 32],
                };
                let peer = Peer {
                    address: Some("10.0.0.1".parse().expect("an address")),
                    encrypted,
                    user: &startup.user,
                    database: &startup.database,
                    replication: startup.replication,
                };
                let rules = hba::parse(self.rule, "f").expect("a rule");
                match Exchange::new(&rules[0], &peer, known) {
                    Ok((login, next)) => {
                        self.frames.authenticating = true;
                        self.login = Some(login);
                        self.next(next, &mut plain);
                    }
                    Err(e) => out::error(&mut plain, &e, &|t| t.as_bytes().to_vec()),
                }
            }
        }
        self.says(plain)
    }
}

/// Logs in: the conversation when the server is ready, or why it is not.
fn login(
    pki: &Pki,
    rule: &str,
    encrypts: bool,
    given: &[(&str, &str)],
) -> Result<Conversation, (String, Again)> {
    let given: Vec<_> = given.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect();
    let options = Options::parse(&given, "ana").map_err(|e| (e, Again::No))?;
    let options = Rc::new(options);
    let place = options.places[0].clone();
    let files = Root(pki.ca.clone());
    let password = options.password(&place, &files);
    let with = teseladb_sqlwire::rel::client::encrypts_first(&options, &place);
    let tls = with.then(|| tls_config(&options, &files)).transpose();
    let tls = tls.map_err(|e| (e, Again::No))?;
    let mut server = Server {
        pki,
        rule,
        tls: None,
        start: Start::new(encrypts),
        frames: Frames::default(),
        login: None,
    };
    let login = Login::new(options, (place, password), tls, None, NOW_MS, [5; RANDOM]);
    let mut login = Box::new(login.map_err(|e| (e.text, e.again))?);
    let mut bytes = login.output();
    let mut talk = loop {
        let answer = server.hear(&bytes);
        assert!(!answer.is_empty(), "the server has nothing to say");
        let (sent, step) = login.receive(&answer);
        bytes = sent;
        match step.map_err(|e| (e.text, e.again))? {
            Step::More(more) => login = more,
            Step::Opened(talk) => break talk,
        }
    };
    assert_eq!(encrypts && with, talk.is_encrypted());
    match talk.start() {
        Opening::Ready => Ok(*talk),
        other => panic!("{other:?}"),
    }
}

const BASE: [(&str, &str); 2] = [("host", HOST), ("password", PASSWORD)];

fn with<'a>(more: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    [&BASE[..], more].concat()
}

#[test]
fn a_password_is_proved_with_and_without_encryption() {
    let pki = pki();
    let scram = "host all all all scram-sha-256";
    for (encrypts, more) in [
        (false, vec![]),
        (false, vec![("sslmode", "disable")]),
        (true, vec![]),
        (true, vec![("channel_binding", "disable")]),
        (true, vec![("channel_binding", "require"), ("sslmode", "require")]),
        (true, vec![("sslmode", "verify-ca"), ("sslrootcert", "ca")]),
        (true, vec![("sslmode", "verify-full"), ("sslrootcert", "ca")]),
        (true, vec![("sslrootcert", "system")]),
        (true, vec![("ssl_max_protocol_version", "TLSv1.2")]),
        (true, vec![("require_auth", "scram-sha-256")]),
    ] {
        let talk = login(&pki, scram, encrypts, &with(&more));
        let talk = talk.unwrap_or_else(|(e, _)| panic!("{more:?}: {e}"));
        assert_eq!((talk.version(), talk.pid(), talk.block()), (190_000, 7, Block::Idle));
        assert!(talk.password_used() && talk.is_open());
        let packet = talk.cancel_packet().expect("a key");
        assert_eq!(packet, b"\0\0\0\x10\x04\xd2\x16\x2e\0\0\0\x07abcd");
    }
    let clear = "host all all all password";
    assert!(login(&pki, clear, true, &with(&[])).is_ok());
}

// The texts are those of the client of the reference.
#[test]
fn a_login_that_cannot_be_says_why_and_what_follows() {
    let pki = pki();
    let scram = "host all all all scram-sha-256";
    let fail = |encrypts, more: &[(&str, &str)]| {
        login(&pki, scram, encrypts, &with(more)).err().expect("a failure")
    };
    let wrong = "FATAL:  password authentication failed for user \"ana\"";
    let again = Again::Encryption(false);
    assert_eq!(fail(true, &[("password", "no")]), (wrong.into(), again));
    assert_eq!(
        fail(false, &[("password", "no"), ("sslmode", "disable")]),
        (wrong.into(), Again::No)
    );
    let cases: [(bool, &[(&str, &str)], &str); 9] = [
        (false, &[("sslmode", "require")], "server does not support SSL, but SSL was required"),
        (true, &[("password", "")], "fe_sendauth: no password supplied"),
        (false, &[("channel_binding", "require")], "channel binding required, but SSL not in use"),
        (
            true,
            &[("require_auth", "password")],
            "authentication method requirement \"password\" failed: server requested SASL authentication",
        ),
        (
            true,
            &[("require_auth", "none")],
            "authentication method requirement \"none\" failed: server requested SASL authentication",
        ),
        (
            true,
            &[("sslmode", "verify-full"), ("sslrootcert", "ca"), ("host", "other.test")],
            "server certificate for \"db.test\" (and 1 other name) does not match host name \"other.test\"",
        ),
        (
            true,
            &[("sslmode", "verify-full"), ("sslrootcert", "ca"), ("host", "a.b.wild.test")],
            "server certificate for \"db.test\" (and 1 other name) does not match host name \"a.b.wild.test\"",
        ),
        (
            true,
            &[("sslmode", "verify-full"), ("sslrootcert", "no")],
            "root certificate file \"no\" does not exist\nEither provide the file, use the system's trusted roots with sslrootcert=system, or change sslmode to disable server certificate verification.",
        ),
        (
            true,
            &[("sslrootcert", "ca"), ("sslcert", "ca"), ("sslkey", "no")],
            "certificate present, but not private key file \"no\"",
        ),
    ];
    for (encrypts, more, text) in cases {
        assert_eq!(fail(encrypts, more), (text.into(), Again::No), "{more:?}");
    }
    let wild = [("sslmode", "verify-full"), ("sslrootcert", "ca"), ("host", "a.wild.test")];
    assert!(login(&pki, scram, true, &with(&wild)).is_ok());
    let other = Pki { ca: pki_of(7).ca, ..pki_of(1) };
    let e = login(&other, scram, true, &with(&[("sslmode", "verify-ca"), ("sslrootcert", "ca")]));
    assert_eq!(e.err().expect("a failure").0, "SSL error: certificate verify failed");
}

fn message(tag: u8, body: &[u8]) -> Vec<u8> {
    [&[tag], &(body.len() as u32 + 4).to_be_bytes()[..], body].concat()
}

fn ready() -> Conversation {
    static PKI: OnceLock<Pki> = OnceLock::new();
    login(PKI.get_or_init(pki), "host all all all trust", false, &BASE)
        .map_err(|e| e.0)
        .expect("ready")
}

/// Every answer that the server gave, until there is no more to read.
fn answers(talk: &mut Conversation, bytes: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    // Cut anywhere, it is the same.
    for piece in bytes.chunks(3) {
        talk.receive(piece).expect("received");
        while talk.block() == Block::Active {
            match talk.take() {
                Taken::Wait | Taken::End => break,
                Taken::Answer(Answer::Tuples(t)) => {
                    let names: Vec<_> = t.columns.iter().map(|c| c.name.as_str()).collect();
                    out.push(format!("{names:?} {:?} {}", t.rows, t.tag));
                }
                Taken::Answer(answer) => out.push(format!("{answer:?}")),
            }
        }
    }
    out
}

#[test]
fn the_answers_of_an_order_come_one_by_one() {
    let mut talk = ready();
    talk.send(Request::Query("a; b; c")).expect("sent");
    assert_eq!(talk.output(), message(b'Q', b"a; b; c\0"));
    let busy = talk.send(Request::Query("d")).unwrap_err();
    assert_eq!(busy.message, "another command is already in progress");
    let column = b"\0\x01a\0\0\0\0\x05\0\x01\0\0\0\x17\0\x04\xff\xff\xff\xff\0\0";
    let bytes = [
        message(b'T', column),
        message(b'D', b"\0\x01\0\0\0\x017"),
        message(b'D', b"\0\x01\xff\xff\xff\xff"),
        message(b'N', b"SNOTICE\0VNOTICE\0C00000\0Mhello\0\0"),
        message(b'C', b"SELECT 2\0"),
        message(b'C', b"BEGIN\0"),
        message(b'I', b""),
        message(b'D', b"\0\0"),
        message(b'E', b"SERROR\0VERROR\0C22012\0Mdivision by zero\0\0"),
        message(b'A', b"\0\0\0\x09ch\0text\0"),
        message(b'Z', b"T"),
    ]
    .concat();
    assert_eq!(
        answers(&mut talk, &bytes),
        [
            "[\"a\"] [[Some([55])], [None]] SELECT 2",
            "Command(\"BEGIN\")",
            "Empty",
            "Error(Error 08P01: server sent data (\"D\" message) without prior row description (\"T\" message))",
            "Error(Error 22012: division by zero)",
        ]
    );
    assert_eq!(talk.block(), Block::InTransaction);
    assert_eq!(talk.notices()[0].message, "hello");
    assert_eq!(talk.notifications(), [(9, "ch".into(), "text".into())]);
}

#[test]
fn data_of_a_copy_go_both_ways() {
    let mut talk = ready();
    assert_eq!(talk.put_copy(b"x").unwrap_err().message, "no COPY in progress");
    talk.send(Request::Query("replicate")).expect("sent");
    talk.output();
    talk.receive(&[message(b'W', b"\0\0\0"), message(b'd', b"one")].concat()).expect("received");
    assert!(matches!(talk.take(), Taken::Answer(Answer::CopyBoth(_))));
    assert_eq!(talk.take_copy().unwrap(), Copied::Data(b"one".to_vec()));
    assert_eq!(talk.take_copy().unwrap(), Copied::Nothing);
    talk.put_copy(b"status").expect("sent");
    assert_eq!(talk.output(), message(b'd', b"status"));
    // This side ends first and still reads what was on its way.
    talk.end_copy(None).expect("ended");
    assert_eq!(talk.output(), message(b'c', b""));
    let rest = [message(b'd', b"two"), message(b'c', b""), message(b'C', b"COPY 0\0")];
    talk.receive(&rest.concat()).expect("received");
    assert_eq!(talk.take_copy().unwrap(), Copied::Data(b"two".to_vec()));
    assert_eq!(talk.take_copy().unwrap(), Copied::Done);
    assert!(matches!(talk.take(), Taken::Answer(Answer::Command(tag)) if tag == "COPY 0"));
    talk.receive(&message(b'Z', b"I")).expect("received");
    assert!(matches!(talk.take(), Taken::End));
    // One that fails is told to the server; in the extended flow it waits for a synchronization.
    talk.send(Request::Params { text: "copy", types: &[], values: &[], binary: false })
        .expect("sent");
    talk.output();
    talk.receive(&message(b'G', b"\0\0\x01\0\0")).expect("received");
    assert!(matches!(talk.take(), Taken::Answer(Answer::CopyIn(_))));
    talk.end_copy(Some("why")).expect("ended");
    assert_eq!(talk.output(), [message(b'f', b"why\0"), message(b'S', b"")].concat());
}

#[test]
fn a_server_that_goes_away_or_makes_no_sense_ends_the_connection() {
    let mut talk = ready();
    talk.send(Request::Query("x")).expect("sent");
    talk.receive(b"C\xff\xff\xff\xff").expect("received");
    let Taken::Answer(Answer::Error(e)) = talk.take() else { panic!("no error") };
    assert_eq!(e.message, "lost synchronization with server: got message type \"C\", length -1");
    assert!(!talk.is_open() && talk.block() == Block::Unknown);
    let gone = talk.send(Request::Query("x")).unwrap_err();
    assert_eq!(gone.message, "no connection to the server");
    let mut talk = ready();
    talk.send(Request::Query("x")).expect("sent");
    let short = answers(&mut talk, &message(b'T', b"\0\x02a\0"));
    assert_eq!(
        short,
        ["Error(Error 08P01: message contents do not agree with length in message type \"T\")"]
    );
}

#[test]
fn any_bytes_of_a_server_are_answers_or_errors() {
    let column = b"\0\x01a\0\0\0\0\x05\0\x01\0\0\0\x17\0\x04\0\0\0\0\0\0";
    let corpus = [
        [message(b'T', column), message(b'D', b"\0\x01\0\0\0\x017")].concat(),
        [message(b'W', b"\0\0\0"), message(b'd', b"one"), message(b'c', b"")].concat(),
        message(b'E', b"SERROR\0VERROR\0C22012\0Mdivision by zero\0P5\0\0"),
        [message(b'K', b"\0\0\0\x07abcd"), message(b'S', b"a\0b\0"), message(b'Z', b"I")].concat(),
        [message(b'R', b"\0\0\0\x0aSCRAM-SHA-256\0\0"), message(b'v', b"\0\x03\0\0\0\0\0\0")]
            .concat(),
    ];
    let text = |bytes: &Vec<u8>| String::from_utf8(bytes.clone()).expect("a text");
    let corpus: Vec<String> = corpus.iter().map(text).collect();
    let corpus: Vec<&str> = corpus.iter().map(String::as_str).collect();
    let options = Options::parse(&[("password".into(), "x".into())], "ana").expect("options");
    let options = Rc::new(options);
    teseladb_rel_testkit::fuzz::run(&corpus, 2_000, |bytes| {
        let place = (options.places[0].clone(), Some("x".into()));
        let login = Login::new(options.clone(), place, None, None, NOW_MS, [1; RANDOM]);
        drop(Box::new(login.expect("a login")).receive(bytes));
        let mut talk = ready();
        talk.send(Request::Query("x")).expect("sent");
        if talk.receive(bytes).is_err() {
            return;
        }
        for _ in 0..bytes.len() {
            match talk.take() {
                Taken::Wait | Taken::End => break,
                Taken::Answer(Answer::CopyOut(_) | Answer::CopyBoth(_)) => {
                    if !matches!(talk.take_copy(), Ok(Copied::Data(_) | Copied::Done)) {
                        break;
                    }
                }
                Taken::Answer(Answer::CopyIn(_)) => talk.end_copy(None).expect("ended"),
                Taken::Answer(_) => {}
            }
        }
    });
}
