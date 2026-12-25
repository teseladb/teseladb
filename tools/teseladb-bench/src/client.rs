//! The bench's client of the port of SQL (002 FR-019): messages built and read with `teseladb-sqlwire`, so that
//! TeselaDB and the reference server are measured with the same client and not with a different driver on each side.
//! `--target host:port` names the server, which must let the first role in without a password; without it the scenario
//! starts a development cluster of three nodes, each in a process of its own (`teseladb dev`, D4): the `teseladb`
//! binary next to this one, or the one `TESELADB_BIN` names.

use std::fmt;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_server::cli::DevOpts;
use teseladb_server::procs::NodeProc;
use teseladb_sqlwire::messages::{Backend, Frontend, Initial, read_backend};

use crate::cli::Args;

/// Longest a scenario's setup waits for a cluster, and a connection for its server.
const TIMEOUT: Duration = Duration::from_secs(60);
/// How often a refused session is asked for again.
const POLL: Duration = Duration::from_millis(50);
/// Bytes read from the server at once.
const READ_BYTES: usize = 64 << 10;
/// Nodes of the local cluster started without `--target`.
const LOCAL_NODES: u16 = 3;
/// The variable that names the `teseladb` binary of a local cluster's nodes.
const BIN_VAR: &str = "TESELADB_BIN";
/// `cannot_connect_now`: the cluster is still being made.
const NOT_YET: &str = "57P03";
/// `serialization_failure`: a transaction that its client repeats.
const SERIALIZATION: &str = "40001";
/// `deadlock_detected`: another one.
const DEADLOCK: &str = "40P01";

/// Where a scenario sends its requests.
pub enum Target {
    /// A server by address.
    Remote(SocketAddr),
    /// A development cluster of node processes, stopped when this is dropped.
    Local(Vec<NodeProc>),
}

impl Target {
    /// From `--target` (`host:port`), or a local cluster without it.
    pub fn open(uri: Option<&str>) -> Result<Target, String> {
        let Some(host) = uri else { return Target::local(LOCAL_NODES, 1) };
        if host.contains(['/', '?', ',']) {
            return Err(format!("--target is host:port, not {host}"));
        }
        let addr = host
            .to_socket_addrs()
            .map_err(|e| format!("{host}: {e}"))?
            .next()
            .ok_or(format!("{host}: no address"))?;
        Ok(Target::Remote(addr))
    }

    /// A cluster of `nodes` nodes of `cores` cores, each in a process of its own.
    pub fn local(nodes: u16, cores: u16) -> Result<Target, String> {
        let opts = DevOpts { nodes, cores, port: 0 };
        match teseladb_server::dev::start(&teseladb_binary()?, &opts, None) {
            Ok(nodes) => Ok(Target::Local(nodes)),
            Err(e) => Err(format!("local cluster: {e:?}")),
        }
    }

    /// Address of the server's port of SQL (the first node's of a local cluster).
    pub fn addr(&self) -> Result<SocketAddr, String> {
        match self {
            Target::Remote(a) => Ok(*a),
            Target::Local(nodes) => nodes
                .first()
                .and_then(|n| n.rel_addrs().first().copied())
                .ok_or("the local cluster has no port of SQL".into()),
        }
    }

    /// The administration port of a local cluster's first node (`None` for a remote server).
    pub fn admin_addr(&self) -> Option<SocketAddr> {
        match self {
            Target::Remote(_) => None,
            Target::Local(nodes) => nodes.first().and_then(NodeProc::admin_addr),
        }
    }

    /// The processes of a local cluster's nodes; none for a remote server.
    pub fn pids(&self) -> Vec<u32> {
        match self {
            Target::Remote(_) => Vec::new(),
            Target::Local(nodes) => nodes.iter().map(NodeProc::pid).collect(),
        }
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        if let Target::Local(nodes) = self {
            for n in nodes.drain(..) {
                n.stop();
            }
        }
    }
}

/// The target of a run as its notes name it.
pub fn described(args: &Args) -> String {
    format!("target {}", args.target.as_deref().unwrap_or("local cluster of three nodes"))
}

/// The `teseladb` binary of a local cluster's nodes: [`BIN_VAR`], or the one next to this binary
/// (`cargo build -p teseladb-server` puts it there).
pub fn teseladb_binary() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os(BIN_VAR) {
        return Ok(p.into());
    }
    let bin = program_dir()?.join("teseladb");
    if bin.is_file() {
        return Ok(bin);
    }
    Err(format!(
        "no {}: build it with `cargo build -p teseladb-server` or name it with {BIN_VAR}",
        bin.display()
    ))
}

/// The folder of the workspace's programs: this binary's, or its parent when this is a test
/// binary in Cargo's `deps/`.
pub fn program_dir() -> Result<PathBuf, String> {
    let me = std::env::current_exe().map_err(text)?;
    let dir = me.parent().ok_or("this program has no folder")?;
    Ok(match dir.file_name() {
        Some(name) if name == DEPS => dir.parent().unwrap_or(dir).to_path_buf(),
        _ => dir.to_path_buf(),
    })
}

/// The folder where Cargo puts test binaries, under the folder of the programs.
const DEPS: &str = "deps";

/// Why a statement failed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Failure {
    /// The state the server gave (`40001`); empty when the connection failed.
    pub code: String,
    /// Its message.
    pub message: String,
}

impl Failure {
    fn of(message: impl fmt::Display) -> Failure {
        Failure { code: String::new(), message: message.to_string() }
    }

    /// The error of the fields of an `ErrorResponse`.
    fn read(fields: &[(u8, String)]) -> Failure {
        let of = |key: u8| {
            fields.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone()).unwrap_or_default()
        };
        Failure { code: of(b'C'), message: of(b'M') }
    }

    /// Whether the transaction lost against another one and its client runs it again.
    pub fn conflict(&self) -> bool {
        self.code == SERIALIZATION || self.code == DEADLOCK
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.code.as_str() {
            "" => f.write_str(&self.message),
            code => write!(f, "{} ({code})", self.message),
        }
    }
}

impl From<Failure> for String {
    fn from(e: Failure) -> String {
        e.to_string()
    }
}

/// The rows of an answer: each value as text, `None` for NULL.
pub type Rows = Vec<Vec<Option<String>>>;

/// The first value of the first row, `None` without rows or for NULL.
pub fn first(rows: &Rows) -> Option<&str> {
    rows.first()?.first()?.as_deref()
}

/// The first value of the first row as a number.
pub fn number(rows: &Rows) -> Result<i64, String> {
    let value = first(rows).ok_or("an answer without a value")?;
    value.parse().map_err(|e| format!("{value}: {e}"))
}

/// The first column of `rows` as numbers.
pub fn numbers(rows: &Rows) -> Result<Vec<i64>, String> {
    rows.iter().map(|r| number(&vec![r.clone()])).collect()
}

/// `value` as a literal of a statement.
pub fn literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// A session.
pub struct Client {
    stream: TcpStream,
    /// What the server sent; what goes before `read` is used.
    bytes: Vec<u8>,
    read: usize,
}

impl Client {
    /// A session at `addr`, asked for again while the cluster is being made.
    pub fn connect(addr: SocketAddr) -> Result<Client, String> {
        Client::connect_within(addr, TIMEOUT)
    }

    fn connect_within(addr: SocketAddr, timeout: Duration) -> Result<Client, String> {
        let mut last = String::new();
        let got = retry(timeout, POLL, || match Client::enter(addr) {
            Err(e) if e.code == NOT_YET => {
                last = e.to_string();
                Ok(None)
            }
            other => other.map(Some).map_err(String::from),
        })?;
        got.map(|(c, _)| c).ok_or(format!("{addr}: {last}"))
    }

    fn enter(addr: SocketAddr) -> Result<Client, Failure> {
        let stream = TcpStream::connect_timeout(&addr, TIMEOUT)
            .map_err(|e| Failure::of(format!("{addr}: {e}")))?;
        stream.set_nodelay(true).map_err(Failure::of)?;
        let mut client = Client { stream, bytes: Vec::new(), read: 0 };
        let params =
            ["user", "database"].map(|k| (k.to_owned(), PRODUCT_LOWER.to_owned())).to_vec();
        let mut hello = Vec::new();
        Initial::Startup { params }.write(&mut hello);
        client.stream.write_all(&hello).map_err(Failure::of)?;
        client.answer().map(|_| client)
    }

    /// Runs `text`, one or more statements, and gives the rows of all of them.
    pub fn query(&mut self, text: &str) -> Result<Rows, Failure> {
        self.send(&[Frontend::Query(text.to_owned())])
    }

    /// [`Client::query`] for a statement whose rows do not matter.
    pub fn run(&mut self, text: &str) -> Result<(), Failure> {
        self.query(text).map(drop)
    }

    /// Prepares `text` as `name`.
    pub fn prepare(&mut self, name: &str, text: &str) -> Result<(), Failure> {
        let parse =
            Frontend::Parse { name: name.to_owned(), query: text.to_owned(), param_types: vec![] };
        self.send(&[parse, Frontend::Sync]).map(drop)
    }

    /// Runs the statement prepared as `name` with `params`, all of them as text.
    pub fn execute(&mut self, name: &str, params: &[&str]) -> Result<Rows, Failure> {
        let bind = Frontend::Bind {
            portal: String::new(),
            statement: name.to_owned(),
            param_formats: Vec::new(),
            params: params.iter().map(|p| Some(p.as_bytes().to_vec())).collect(),
            result_formats: Vec::new(),
        };
        let run = Frontend::Execute { portal: String::new(), max_rows: 0 };
        self.send(&[bind, run, Frontend::Sync])
    }

    /// Sends `messages` at once and gives the answer.
    fn send(&mut self, messages: &[Frontend]) -> Result<Rows, Failure> {
        let mut bytes = Vec::new();
        for m in messages {
            m.write(&mut bytes);
        }
        self.stream.write_all(&bytes).map_err(Failure::of)?;
        self.answer()
    }

    /// The rows until the server waits for the client; its first error once it does, or when it closes.
    fn answer(&mut self) -> Result<Rows, Failure> {
        let mut rows = Vec::new();
        let mut failed = None;
        loop {
            match self.next() {
                Ok(Backend::DataRow(values)) => rows.push(
                    values
                        .into_iter()
                        .map(|v| v.map(|b| String::from_utf8_lossy(&b).into_owned()))
                        .collect(),
                ),
                Ok(Backend::ErrorResponse(fields)) => {
                    failed.get_or_insert_with(|| Failure::read(&fields));
                }
                Ok(Backend::AuthenticationSasl(_)) => {
                    return Err(Failure::of("the server asks for a password"));
                }
                Ok(Backend::ReadyForQuery(_)) => return failed.map_or(Ok(rows), Err),
                Ok(_) => {}
                Err(e) => return Err(failed.unwrap_or(e)),
            }
        }
    }

    fn next(&mut self) -> Result<Backend, Failure> {
        loop {
            if let Some((message, used)) =
                read_backend(&self.bytes[self.read..]).map_err(Failure::of)?
            {
                self.read += used;
                return Ok(message);
            }
            self.bytes.drain(..self.read);
            self.read = 0;
            let held = self.bytes.len();
            self.bytes.resize(held + READ_BYTES, 0);
            let got = self.stream.read(&mut self.bytes[held..]);
            self.bytes.truncate(held + got.as_ref().map_or(0, |n| *n));
            if got.map_err(Failure::of)? == 0 {
                return Err(Failure::of("the server closed the connection"));
            }
        }
    }
}

/// Calls `step` every `every` until it gives a value, at most `timeout` (it runs at least once):
/// the value and how many calls came before it, or `None` past the timeout. An error of `step`
/// ends the wait.
pub fn retry<T>(
    timeout: Duration,
    every: Duration,
    mut step: impl FnMut() -> Result<Option<T>, String>,
) -> Result<Option<(T, u32)>, String> {
    let until = Instant::now() + timeout;
    let mut before = 0u32;
    loop {
        if let Some(v) = step()? {
            return Ok(Some((v, before)));
        }
        if Instant::now() >= until {
            return Ok(None);
        }
        before += 1;
        std::thread::sleep(every);
    }
}

/// An error as its message.
pub fn text(e: impl fmt::Display) -> String {
    e.to_string()
}

/// An error as its message after `what`, the step that failed.
pub fn context<E: fmt::Display>(what: impl fmt::Display) -> impl FnOnce(E) -> String {
    move |e| format!("{what}: {e}")
}

/// An error as its debug form.
pub fn debug(e: impl fmt::Debug) -> String {
    format!("{e:?}")
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_sqlwire::messages::{MAX_MESSAGE, TxStatus, read_frontend, read_initial};

    use super::*;

    /// The message that ends an answer.
    const READY: Backend = Backend::ReadyForQuery(TxStatus::Idle);

    fn refused(code: &str, message: &str) -> Backend {
        Backend::ErrorResponse(vec![(b'C', code.to_owned()), (b'M', message.to_owned())])
    }

    /// Reads from `s` until `read` finds a whole message.
    fn whole<T>(
        s: &mut TcpStream,
        bytes: &mut Vec<u8>,
        read: impl Fn(&[u8]) -> Option<(T, usize)>,
    ) -> T {
        loop {
            if let Some((message, used)) = read(bytes) {
                bytes.drain(..used);
                return message;
            }
            let mut more = [0; 512];
            let n = s.read(&mut more).unwrap();
            assert!(n > 0, "the client closed");
            bytes.extend_from_slice(&more[..n]);
        }
    }

    /// A server that answers the start of each session, and then each query or `Sync` of it, with the next of its
    /// answers.
    fn answering(sessions: Vec<Vec<Vec<Backend>>>) -> SocketAddr {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for answers in sessions {
                let (mut s, _) = listener.accept().unwrap();
                let mut bytes = Vec::new();
                whole(&mut s, &mut bytes, |b| read_initial(b).unwrap());
                for (n, answer) in answers.into_iter().enumerate() {
                    // The first answer is to the start of the session.
                    let mut asked = n == 0;
                    while !asked {
                        let message =
                            whole(&mut s, &mut bytes, |b| read_frontend(b, MAX_MESSAGE).unwrap());
                        asked = matches!(message, Frontend::Query(_) | Frontend::Sync);
                    }
                    let mut out = Vec::new();
                    answer.iter().for_each(|m| m.write(&mut out));
                    s.write_all(&out).unwrap();
                }
            }
        });
        addr
    }

    fn row(values: &[Option<&str>]) -> Backend {
        Backend::DataRow(values.iter().map(|v| v.map(|t| t.as_bytes().to_vec())).collect())
    }

    #[test]
    fn a_session_waits_for_its_cluster_and_gives_rows_and_errors() {
        let hello = vec![Backend::AuthenticationOk, READY];
        let rows = vec![row(&[Some("7"), None]), row(&[Some("8"), Some("x")]), READY];
        let lost = vec![row(&[Some("1")]), refused(SERIALIZATION, "again"), READY];
        let addr = answering(vec![
            vec![vec![refused(NOT_YET, "not made")]],
            vec![hello, rows, vec![Backend::ParseComplete, READY], lost],
        ]);
        let mut c = Client::connect(addr).unwrap();
        let got = c.query("select").unwrap();
        assert_eq!(got[1], [Some("8".to_owned()), Some("x".to_owned())]);
        assert_eq!((first(&got), number(&got)), (Some("7"), Ok(7)));
        assert_eq!(numbers(&got), Ok(vec![7, 8]));
        assert_eq!(c.prepare("s", "select $1"), Ok(()));
        let e = c.execute("s", &["1"]).unwrap_err();
        assert!(e.conflict());
        assert_eq!(e.to_string(), "again (40001)");
        // The server closes after its last answer.
        let e = c.run("select").unwrap_err();
        assert!(!e.conflict() && e.code.is_empty(), "{e}");
    }

    #[test]
    fn a_session_that_is_not_let_in_is_an_error() {
        let addr = answering(vec![
            vec![vec![refused(NOT_YET, "not made")]],
            vec![vec![refused("28000", "no")]],
            vec![vec![Backend::AuthenticationSasl(vec!["SCRAM-SHA-256".into()])]],
        ]);
        let late = Client::connect_within(addr, Duration::ZERO).err().expect("error");
        assert!(late.contains("not made"), "{late}");
        assert_eq!(Client::connect(addr).err().expect("error"), "no (28000)");
        assert!(Client::connect(addr).err().expect("error").contains("password"));
    }

    #[test]
    fn values_are_read_and_written_as_text() {
        assert_eq!(first(&vec![]), None);
        assert!(number(&vec![]).unwrap_err().contains("without a value"));
        assert!(number(&vec![vec![Some("x".into())]]).is_err());
        assert_eq!(literal("it's"), "'it''s'");
    }

    #[test]
    fn retry_waits_for_a_value_until_its_timeout_or_an_error() {
        assert_eq!(retry(TIMEOUT, Duration::ZERO, || Ok(Some(7))), Ok(Some((7, 0))));
        let mut calls = 0;
        let third = retry(TIMEOUT, Duration::ZERO, || {
            calls += 1;
            Ok((calls == 3).then_some("done"))
        });
        assert_eq!(third, Ok(Some(("done", 2))));
        assert_eq!(retry(Duration::ZERO, Duration::ZERO, || Ok(None::<()>)), Ok(None));
        let failed = retry(TIMEOUT, Duration::ZERO, || Err::<Option<()>, _>("broken".into()));
        assert_eq!(failed, Err("broken".to_string()));
    }

    #[test]
    fn errors_read_as_their_message_with_the_step_that_failed() {
        assert_eq!(text("broken"), "broken");
        assert_eq!(debug("broken"), "\"broken\"");
        assert_eq!(context("loading")("broken"), "loading: broken");
    }

    #[test]
    fn the_programs_are_found_beside_a_test_binary() {
        let dir = program_dir().expect("the folder of the programs");
        assert_ne!(dir.file_name().and_then(|n| n.to_str()), Some(DEPS));
        let me = std::env::current_exe().expect("this program");
        assert!(me.starts_with(&dir), "{} under {}", me.display(), dir.display());
    }

    #[test]
    fn targets_are_host_and_port() {
        assert!(Target::open(Some("http://x")).err().expect("error").contains("is host:port"));
        let t = Target::open(Some("127.0.0.1:5432")).expect("target");
        assert_eq!(t.addr().expect("addr").port(), 5432);
        assert_eq!((t.admin_addr(), t.pids()), (None, vec![]));
        assert!(Client::connect(SocketAddr::from(([127, 0, 0, 1], 1))).is_err());
        let args = Args { target: Some("h:1".into()), ..Args::default() };
        assert_eq!(described(&args), "target h:1");
    }
}
