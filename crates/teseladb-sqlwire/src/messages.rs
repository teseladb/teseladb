//! The messages of the BI protocol, version 3 (025 FR-069, `contracts/bi-wire.md`): what each side sends, read as it
//! is written.
//!
//! A connection starts with an untagged message ([`Initial`]): a request of TLS or of GSS encryption, a cancellation
//! or the start with its parameters. After it every message is a type byte, a length of four bytes that counts
//! itself, and the body. A reader takes the bytes received so far and gives the message and the bytes it used, or
//! `None` while the message is not whole. Its length is checked as soon as the header has arrived, so a message
//! over the limit is refused without waiting for it. Text is UTF-8: the only encoding the node speaks.

mod read;
mod write;

pub use read::{read_backend, read_frontend, read_initial};
pub use write::write_data_row;

/// The version 3.0 of the protocol in the start message.
pub const PROTOCOL_V3: i32 = 3 << 16;
/// The code of a request of TLS.
pub const SSL_REQUEST: i32 = 80_877_103;
/// The code of a request of GSS encryption.
pub const GSSENC_REQUEST: i32 = 80_877_104;
/// The code of a cancellation.
pub const CANCEL_REQUEST: i32 = 80_877_102;
/// The most bytes a message may have before the connection is authenticated, its header included.
pub const UNAUTHENTICATED_MAX_MESSAGE: usize = 10_000;
/// The most bytes a message may have after: those of a message of the drivers' port (48,000,000).
pub const MAX_MESSAGE: usize = 48_000_000;
/// The most items a count of a message holds (16 signed bits): parameters of a statement, columns of a row. The
/// node checks a result against it before writing, since a writer past it has no count to write.
pub const MAX_COUNT: usize = 32_767;

const HEADER: usize = 5;

/// Why bytes are not a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireError {
    /// The bytes break the grammar of the message: what is wrong.
    Malformed(&'static str),
    /// A message over its limit.
    TooLarge {
        /// The length the message declares.
        len: usize,
        /// The most it could have.
        limit: usize,
    },
    /// Something the node does not speak: a version of the protocol or an encoding.
    Unsupported(&'static str),
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WireError::Malformed(what) => write!(f, "invalid message: {what}"),
            WireError::TooLarge { len, limit } => {
                write!(f, "a message of {len} bytes is over the limit of {limit}")
            }
            WireError::Unsupported(what) => write!(f, "unsupported {what}"),
        }
    }
}

impl std::error::Error for WireError {}

/// The first message of a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Initial {
    /// The client asks for TLS.
    SslRequest,
    /// The client asks for GSS encryption.
    GssEncRequest,
    /// The client asks, on a new connection, to cancel the statement of another.
    Cancel {
        /// The first field of the other connection's key.
        process_id: i32,
        /// The second field.
        secret_key: i32,
    },
    /// The start of a session, with its parameters in the order sent.
    Startup {
        /// `user`, `database`, `options`, `application_name`, `client_encoding` and the rest.
        params: Vec<(String, String)>,
    },
    /// The start of a session that asks for a later minor version of 3 (3.2): the node answers with
    /// `NegotiateProtocolVersion` and speaks 3.0.
    StartupNewer {
        /// The minor version asked for.
        minor: u16,
        /// The parameters, as in [`Initial::Startup`].
        params: Vec<(String, String)>,
    },
}

/// What a `Describe` or a `Close` names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// A prepared statement (`S`).
    Statement,
    /// A portal (`P`).
    Portal,
}

impl Target {
    fn byte(self) -> u8 {
        match self {
            Target::Statement => b'S',
            Target::Portal => b'P',
        }
    }

    fn from_byte(byte: u8) -> Result<Target, WireError> {
        match byte {
            b'S' => Ok(Target::Statement),
            b'P' => Ok(Target::Portal),
            _ => Err(WireError::Malformed("target of Describe or Close")),
        }
    }
}

/// A message the client sends after the start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frontend {
    /// A simple query: one or more statements.
    Query(String),
    /// Prepares a statement.
    Parse {
        /// The statement's name; empty for the unnamed one.
        name: String,
        /// Its text.
        query: String,
        /// The type of each parameter the client fixes; 0 leaves it to the node.
        param_types: Vec<u32>,
    },
    /// Binds a statement's parameters into a portal.
    Bind {
        /// The portal's name.
        portal: String,
        /// The statement's name.
        statement: String,
        /// The format of the parameters: none (all text), one for all, or one each; 0 text, 1 binary.
        param_formats: Vec<i16>,
        /// Each parameter's value; `None` is NULL.
        params: Vec<Option<Vec<u8>>>,
        /// The format of the result's columns, by the same rule.
        result_formats: Vec<i16>,
    },
    /// Asks for the description of a statement or a portal.
    Describe {
        /// Which of the two.
        target: Target,
        /// Its name.
        name: String,
    },
    /// Runs a portal.
    Execute {
        /// The portal's name.
        portal: String,
        /// The most rows to send before suspending it; 0 is no limit.
        max_rows: i32,
    },
    /// Closes a statement or a portal.
    Close {
        /// Which of the two.
        target: Target,
        /// Its name.
        name: String,
    },
    /// Ends an extended query.
    Sync,
    /// Asks for what is pending to be sent.
    Flush,
    /// Ends the connection.
    Terminate,
    /// A password or a SASL message (`p`), read by the authentication by its state.
    Password(Vec<u8>),
    /// Data of a copy.
    CopyData(Vec<u8>),
    /// The end of a copy.
    CopyDone,
    /// A copy the client abandons, with why.
    CopyFail(String),
    /// A call of a function by its identifier, which the node refuses.
    FunctionCall(Vec<u8>),
}

/// The state of the session that `ReadyForQuery` announces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxStatus {
    /// Outside a transaction (`I`).
    Idle,
    /// In a transaction block (`T`).
    InTransaction,
    /// In a failed transaction block (`E`).
    Failed,
}

impl TxStatus {
    fn byte(self) -> u8 {
        match self {
            TxStatus::Idle => b'I',
            TxStatus::InTransaction => b'T',
            TxStatus::Failed => b'E',
        }
    }
}

/// A column of a `RowDescription`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldDescription {
    /// The column's name.
    pub name: String,
    /// The table it comes from, or 0.
    pub table_oid: u32,
    /// Its number in that table, or 0.
    pub column: i16,
    /// The type's identifier.
    pub type_oid: u32,
    /// The type's size, negative when it varies.
    pub type_size: i16,
    /// The type's modifier, -1 for none.
    pub type_modifier: i32,
    /// 0 text, 1 binary.
    pub format: i16,
}

/// A message the node sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Backend {
    /// The authentication succeeded.
    AuthenticationOk,
    /// The SASL mechanisms the node offers, in its order.
    AuthenticationSasl(Vec<String>),
    /// A step of the SASL exchange.
    AuthenticationSaslContinue(Vec<u8>),
    /// The last data of the SASL exchange.
    AuthenticationSaslFinal(Vec<u8>),
    /// The key a cancellation of this connection must give.
    BackendKeyData {
        /// Its first field.
        process_id: i32,
        /// Its second field.
        secret_key: i32,
    },
    /// `Bind` done.
    BindComplete,
    /// `Close` done.
    CloseComplete,
    /// A statement done, with its tag (`SELECT 3`).
    CommandComplete(String),
    /// A row: each column's bytes, `None` for NULL.
    DataRow(Vec<Option<Vec<u8>>>),
    /// The query was empty.
    EmptyQueryResponse,
    /// An error: its fields by their code (`S` severity, `C` SQLSTATE, `M` message, `P` position...).
    ErrorResponse(Vec<(u8, String)>),
    /// A notice, with the fields of an error.
    NoticeResponse(Vec<(u8, String)>),
    /// The statement or portal described gives no rows.
    NoData,
    /// The newest minor version of 3 the node speaks, and the options of the start (`_pq_.*`) it does not know.
    NegotiateProtocolVersion {
        /// The minor version.
        newest_minor: i32,
        /// The options it leaves out.
        unrecognized: Vec<String>,
    },
    /// The types of a statement's parameters.
    ParameterDescription(Vec<u32>),
    /// The value of a parameter of the session the client follows.
    ParameterStatus {
        /// Its name.
        name: String,
        /// Its value.
        value: String,
    },
    /// `Parse` done.
    ParseComplete,
    /// The portal stopped at its rows and can go on.
    PortalSuspended,
    /// The node waits for the next query.
    ReadyForQuery(TxStatus),
    /// The columns of the rows that follow.
    RowDescription(Vec<FieldDescription>),
}
