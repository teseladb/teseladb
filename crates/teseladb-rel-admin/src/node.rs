//! What the functions of this crate ask of the node they run in. The session leaves it in the slot [`Administration`].
//! What a node does not have is what the default methods answer: nothing for what is read, and an error for what is done.

use std::rc::Rc;

use teseladb_rel_core::server_file::FileError;
use teseladb_rel_core::{Datum, Session, SqlError, SqlResult, states};

use crate::control::Control;

/// A position in the log of changes: the mark of a commit of the group, with its milliseconds in the 48 high bits and its
/// counter in the 16 low ones. 0 is none.
pub type Lsn = u64;

/// Where the log is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Log {
    /// Where the next change goes.
    pub insert: Lsn,
    /// Up to where it was given to the system.
    pub write: Lsn,
    /// Up to where it is safe.
    pub flush: Lsn,
    /// From where a restart reads.
    pub redo: Lsn,
    /// The history it is of.
    pub timeline: u32,
    /// The bytes of each of the files it is cut in.
    pub segment: u64,
}

/// Whether the reading of the log of another node is stopped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pause {
    /// It is not.
    #[default]
    Running,
    /// It was asked for and it goes on yet.
    Requested,
    /// It is.
    Paused,
}

/// A node that follows another.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Recovery {
    /// Whether it was told to follow no more.
    pub promoted: bool,
    /// The start of the last change it made its own.
    pub replayed_read: Lsn,
    /// The end of it.
    pub replayed_end: Lsn,
    /// Its history.
    pub replayed_timeline: u32,
    /// The end of the change it is at.
    pub replay_end: Lsn,
    /// Its history.
    pub replay_timeline: u32,
    /// When the last transaction it replayed ended; 0 for none.
    pub last_transaction: i64,
    /// When it began with what it has at hand; 0 for never.
    pub chunk_start: i64,
    /// Whether it is stopped.
    pub pause: Pause,
    /// Whether the log it follows has what a logical slot needs.
    pub logical: bool,
}

/// The end of a backup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Backup {
    /// Up to where the log is needed.
    pub stop: Lsn,
    /// The file that says from where to restore.
    pub label: String,
    /// The file with the places of the tablespaces.
    pub tablespaces: String,
}

/// What the system knows of a file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileStat {
    /// Its bytes.
    pub size: i64,
    /// When it was read.
    pub access: i64,
    /// When it was written.
    pub modification: i64,
    /// When something of it changed.
    pub change: i64,
    /// Whether it is a folder.
    pub is_directory: bool,
    /// Whether it is a file and not a folder, a link or a device.
    pub is_regular: bool,
}

/// What failed when a file was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// To open it.
    Open(FileError),
    /// To go to the place where it is read from.
    Seek(FileError),
    /// To read it.
    Read(FileError),
}

fn unsupported<T>(what: &str) -> SqlResult<T> {
    Err(SqlError::unsupported(format!("{what} is not supported by this server")))
}

fn no_files() -> FileError {
    let reason = String::from("this server does not open files");
    FileError { code: states::FEATURE_NOT_SUPPORTED, reason }
}

/// The node of a session.
pub trait Node {
    /// Where the log is.
    fn log(&self) -> Log;
    /// When it started to count what it does.
    fn started(&self) -> i64;
    /// What it knows of itself.
    fn control(&self, s: &mut Session) -> SqlResult<Control>;
    /// Whom it follows, if it does.
    fn recovery(&self) -> Option<Recovery> {
        None
    }
    /// The position up to which it has the log of the node it follows; 0 for none.
    fn received(&self) -> Lsn {
        0
    }
    /// Asks the replay to stop or to go on.
    fn pause_recovery(&self, _: &mut Session, _pause: bool) -> SqlResult<()> {
        unsupported("pausing the recovery")
    }
    /// Stops following. With `wait`, the seconds to wait for it. Gives whether it was done, or only asked for.
    fn promote(&self, _: &mut Session, _wait: Option<i32>) -> SqlResult<bool> {
        unsupported("promoting a node")
    }
    /// Goes on in another file of the log.
    fn switch_log(&self, _: &mut Session) -> SqlResult<Lsn> {
        unsupported("switching to another file of the log")
    }
    /// Leaves a named place in the log.
    fn restore_point(&self, _: &mut Session, _name: &str) -> SqlResult<Lsn> {
        unsupported("creating a restore point")
    }
    /// Leaves in the log the transactions that run.
    fn standby_snapshot(&self, _: &mut Session) -> SqlResult<Lsn> {
        unsupported("logging a snapshot for the standbys")
    }
    /// Starts a backup of the files.
    fn start_backup(&self, _: &mut Session, _label: &str, _fast: bool) -> SqlResult<Lsn> {
        unsupported("a backup of the files of a running server")
    }
    /// Ends it.
    fn stop_backup(&self, _: &mut Session, _wait: bool) -> SqlResult<Backup> {
        unsupported("a backup of the files of a running server")
    }
    /// Whether there is a replication slot with a name.
    fn has_slot(&self, _: &mut Session, _name: &str) -> SqlResult<bool> {
        Ok(false)
    }

    /// The folder of the node, without a `/` at the end.
    fn data_directory(&self) -> String {
        String::from("/")
    }
    /// What the system knows of a file. The relative paths start in the folder of the node.
    fn stat(&self, _: &mut Session, _path: &str) -> Result<FileStat, FileError> {
        Err(no_files())
    }
    /// The names in a folder, without `.` and `..`.
    fn list(&self, _: &mut Session, _path: &str) -> Result<Vec<String>, FileError> {
        Err(no_files())
    }
    /// At most `most` bytes of a file from a place, counted from its end if it is negative.
    fn read(
        &self,
        _: &mut Session,
        _path: &str,
        _from: i64,
        _most: usize,
    ) -> Result<Vec<u8>, ReadError> {
        Err(ReadError::Open(no_files()))
    }

    /// Asks a session to write in the log of messages the memory it uses. `false` if there is no such session.
    fn log_memory(&self, _: &mut Session, _pid: i32) -> SqlResult<bool> {
        Ok(false)
    }
}

/// The slot of the session with its node.
#[derive(Clone, Default)]
pub struct Administration(pub Option<Rc<dyn Node>>);

/// The node of a session.
pub(crate) fn node(s: &mut Session) -> SqlResult<Rc<dyn Node>> {
    let node = s.slot::<Administration>().0.clone();
    node.ok_or_else(|| SqlError::unsupported("this session does not run in a node"))
}

/// A position as a value.
pub(crate) fn lsn(at: Lsn) -> Datum {
    Datum::Int8(at as i64)
}

/// The same, where 0 is null.
pub(crate) fn some_lsn(at: Lsn) -> Option<Datum> {
    (at != 0).then(|| lsn(at))
}

/// A time, where 0 is null.
pub(crate) fn some_time(at: i64) -> Option<Datum> {
    (at != 0).then_some(Datum::Int8(at))
}
