//! A connection of a session to another server of the same protocol, as its client: what a foreign server and a subscription
//! use. Its calls are those of the client library of the reference, and whoever has the network does them.
//!
//! The outer `Err` of a call is of this session, as when its statement is cancelled. What the other server says is in the
//! answers.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use crate::datum::Oid;
use crate::error::{SqlError, SqlResult};
use crate::session::Session;

/// The slot of the session where the server leaves how to open connections. Without it nothing can be opened.
#[derive(Clone, Default)]
pub struct Network(pub Option<Rc<dyn Dial>>);

impl Network {
    /// How connections are opened in a session.
    pub fn of(s: &mut Session) -> SqlResult<Rc<dyn Dial>> {
        let missing = || SqlError::unsupported("this server does not open connections to others");
        s.slot::<Network>().0.clone().ok_or_else(missing)
    }
}

/// What is known of the connection this session serves, for who opens others in the name of its client. In a slot of the
/// session, which 036 fills.
#[derive(Clone, Debug, Default)]
pub struct Served {
    /// The number of the process, as `pg_backend_pid` gives it.
    pub pid: i32,
    /// When it was opened, in seconds since 1970-01-01 UTC.
    pub started: i64,
    /// The role the client gave when it came; `None` when there is no client.
    pub user: Option<String>,
    /// The keys the client proved it had, when it came with SCRAM: its own and that of the server.
    pub scram: Option<([u8; 32], [u8; 32])>,
}

/// Opens connections.
pub trait Dial {
    /// Opens one with the values of its options, and waits until it can be used. When an option is twice, the last one
    /// holds. The inner `Err` is the text of why it was not opened.
    fn connect(
        &self,
        s: &mut Session,
        options: &[(String, String)],
    ) -> SqlResult<Result<Box<dyn Remote>, String>>;
    /// Waits until one of them has something to read, and says which; `None` when the time is over. With a
    /// limit of zero it only looks.
    fn wait(
        &self,
        s: &mut Session,
        of: &mut [&mut dyn Remote],
        limit: Option<Duration>,
    ) -> SqlResult<Option<usize>>;
}

/// A connection that several scans use; `None` once it is closed.
pub type SharedRemote = Rc<RefCell<Option<Box<dyn Remote>>>>;

/// An open connection. It is closed when it is dropped. When it is lost, the answer is an error of the class
/// `connection_failure`, and then it is not open.
pub trait Remote {
    /// Sends an order. The answers of the one before have to be taken first.
    fn send(&mut self, s: &mut Session, what: Request<'_>) -> SqlResult<()>;
    /// Whether `next` would have to wait.
    fn busy(&mut self, s: &mut Session) -> SqlResult<bool>;
    /// Waits for the next answer to an order; `None` when it has no more.
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<Answer>>;
    /// Sends data of a copy.
    fn put_copy(&mut self, s: &mut Session, data: &[u8]) -> SqlResult<()>;
    /// Ends the data this side sends; with an error, the copy fails there.
    fn end_copy(&mut self, s: &mut Session, error: Option<&str>) -> SqlResult<()>;
    /// The next data of a copy.
    fn get_copy(&mut self, s: &mut Session, wait: bool) -> SqlResult<Copied>;
    /// Asks the other server, with another connection, to stop what it does. The inner `Err` is the text of why it could not.
    fn cancel(&mut self, s: &mut Session, limit: Option<Duration>)
    -> SqlResult<Result<(), String>>;
    /// Where its transaction is.
    fn block(&self) -> Block;
    /// Whether it is not lost, as far as it is known.
    fn is_open(&self) -> bool;
    /// Whether the other side has cut it, looked at now and without using it: `pgfdw_conn_check`. It stays open until an
    /// order fails.
    fn is_cut(&mut self) -> bool {
        !self.is_open()
    }
    /// The value the other server last told of a parameter, such as `TimeZone`.
    fn parameter(&self, name: &str) -> Option<&str>;
    /// The version of the other server, such as 190000; 0 when it is not known.
    fn version(&self) -> i32;
    /// The number of the process that serves it there.
    fn pid(&self) -> i32;
    /// The host and the port it is connected to.
    fn peer(&self) -> (&str, u16);
    /// Whether the other server asked for a password and it was given.
    fn password_used(&self) -> bool;
    /// Whether it was opened with the credentials the client of this session delegated.
    fn delegation_used(&self) -> bool {
        false
    }
    /// The notices that came since the last time.
    fn notices(&mut self) -> Vec<SqlError>;
    /// The notifications that came since the last time: who sent them, the channel and the text.
    fn notifications(&mut self) -> Vec<(i32, String, String)>;
}

/// Where the transaction of a connection is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    /// There is none.
    Idle,
    /// An order has not ended.
    Active,
    /// There is one.
    InTransaction,
    /// There is one and it failed.
    InError,
    /// The connection is lost.
    Unknown,
}

/// An order to the other server.
#[derive(Clone, Copy, Debug)]
pub enum Request<'a> {
    /// A text with one statement or several.
    Query(&'a str),
    /// A statement with parameters. A type that is missing or 0 is found out there.
    Params {
        /// The statement.
        text: &'a str,
        /// The types of the parameters.
        types: &'a [Oid],
        /// Their values, as texts.
        values: &'a [Option<&'a [u8]>],
        /// Whether the rows are wanted in binary.
        binary: bool,
    },
    /// Keeps a statement there.
    Prepare {
        /// Its name.
        name: &'a str,
        /// The statement.
        text: &'a str,
        /// The types of its parameters.
        types: &'a [Oid],
    },
    /// Runs one that is kept.
    Prepared {
        /// Its name.
        name: &'a str,
        /// The values of its parameters, as texts.
        values: &'a [Option<&'a [u8]>],
        /// Whether the rows are wanted in binary.
        binary: bool,
    },
    /// Asks for the columns of one that is kept.
    Describe {
        /// Its name.
        name: &'a str,
    },
}

/// What an order gave.
#[derive(Clone, Debug)]
pub enum Answer {
    /// Rows, though there may be none.
    Tuples(Tuples),
    /// It was done. This is its tag, such as `INSERT 0 1`.
    Command(String),
    /// There was no statement.
    Empty,
    /// It failed there.
    Error(SqlError),
    /// It waits for the data of a copy.
    CopyIn(CopyShape),
    /// The data of a copy come.
    CopyOut(CopyShape),
    /// Data go both ways, as in replication.
    CopyBoth(CopyShape),
}

/// The rows of an answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tuples {
    /// Their columns.
    pub columns: Vec<RemoteColumn>,
    /// Their values, `None` for a null.
    pub rows: Vec<Vec<Option<Vec<u8>>>>,
    /// The tag at the end.
    pub tag: String,
}

/// A column of the rows of an answer, with the numbers it has there.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteColumn {
    /// Its name.
    pub name: String,
    /// Its table, 0 when it is not of one.
    pub table: Oid,
    /// Its place in the table.
    pub number: i16,
    /// Its type.
    pub kind: Oid,
    /// The size of the type.
    pub len: i16,
    /// The modifier of the type.
    pub typmod: i32,
    /// Whether its values are in binary.
    pub binary: bool,
}

/// How the data of a copy are.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CopyShape {
    /// Whether they are in binary.
    pub binary: bool,
    /// The same of each column.
    pub columns: Vec<bool>,
}

/// What comes when the data of a copy are asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Copied {
    /// Some data.
    Data(Vec<u8>),
    /// Nothing yet.
    Nothing,
    /// The other side ended them. `next` says how.
    Done,
}

/// An option of a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteOption {
    /// Its name.
    pub name: &'static str,
    /// Who can see its value.
    pub shown: Shown,
}

/// Who can see the value of an option.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// Everybody.
    Always,
    /// Nobody: it is a password.
    Secret,
    /// It is not for a person to give.
    Internal,
}

const fn option(name: &'static str) -> RemoteOption {
    RemoteOption { name, shown: Shown::Always }
}

const fn secret(name: &'static str) -> RemoteOption {
    RemoteOption { name, shown: Shown::Secret }
}

const fn internal(name: &'static str) -> RemoteOption {
    RemoteOption { name, shown: Shown::Internal }
}

/// Every option there is, in the order of the reference.
pub const OPTIONS: &[RemoteOption] = &[
    option("service"),
    option("user"),
    secret("password"),
    option("passfile"),
    option("channel_binding"),
    option("connect_timeout"),
    option("dbname"),
    option("host"),
    option("hostaddr"),
    option("port"),
    option("client_encoding"),
    option("options"),
    option("application_name"),
    option("fallback_application_name"),
    option("keepalives"),
    option("keepalives_idle"),
    option("keepalives_interval"),
    option("keepalives_count"),
    option("tcp_user_timeout"),
    option("sslmode"),
    option("sslnegotiation"),
    option("sslcompression"),
    option("sslcert"),
    option("sslkey"),
    option("sslcertmode"),
    secret("sslpassword"),
    option("sslrootcert"),
    option("sslcrl"),
    option("sslcrldir"),
    option("sslsni"),
    option("requirepeer"),
    option("require_auth"),
    option("min_protocol_version"),
    option("max_protocol_version"),
    option("ssl_min_protocol_version"),
    option("ssl_max_protocol_version"),
    option("gssencmode"),
    option("krbsrvname"),
    option("gsslib"),
    option("gssdelegation"),
    internal("replication"),
    option("target_session_attrs"),
    option("load_balance_hosts"),
    internal("scram_client_key"),
    internal("scram_server_key"),
    option("oauth_issuer"),
    option("oauth_client_id"),
    secret("oauth_client_secret"),
    option("oauth_scope"),
    option("oauth_ca_file"),
    internal("sslkeylogfile"),
];
