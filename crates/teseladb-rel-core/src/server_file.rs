//! The files of the machine of the server that a statement names, for a role that may use them.

use crate::error::SqlState;
use crate::session::Session;
use crate::states;

/// Why a file failed. The caller says what it was doing: `could not open server file "f": ` and the reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileError {
    /// The class of the error.
    pub code: SqlState,
    /// What the system said, such as `No such file or directory`.
    pub reason: String,
}

/// What a file is opened for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileUse {
    /// To read it from its start.
    Read,
    /// To write it from its start, new or without what it had. Only the owner can write it later.
    Write,
}

/// An open file.
pub trait ServerFile {
    /// Fills `into` with the next bytes and says how many there were; 0 is the end.
    fn read(&mut self, s: &mut Session, into: &mut [u8]) -> Result<usize, FileError>;
    /// Adds bytes at the end.
    fn write(&mut self, s: &mut Session, bytes: &[u8]) -> Result<(), FileError>;
    /// How many bytes it has, when that is known before it is read.
    fn size(&self) -> Option<u64> {
        None
    }
    /// Closes it.
    fn close(self: Box<Self>, s: &mut Session) -> Result<(), FileError>;
}

/// How a file is opened by its path.
pub type OpenFile = fn(&mut Session, &str, FileUse) -> Result<Box<dyn ServerFile>, FileError>;

/// The slot of the session where the server leaves how to open its files.
#[derive(Clone, Copy)]
pub struct ServerFiles(pub OpenFile);

impl Default for ServerFiles {
    fn default() -> ServerFiles {
        ServerFiles(|_, _, _| {
            let reason = String::from("this server does not open files");
            Err(FileError { code: states::FEATURE_NOT_SUPPORTED, reason })
        })
    }
}

/// The slot of the session where the server leaves how to start a program, by the line a shell runs, and read what it
/// writes or write what it reads as a file. When it did not end well, closing it fails with `external_routine_exception`
/// and how it ended.
#[derive(Clone, Copy)]
pub struct ServerPrograms(pub OpenFile);

impl Default for ServerPrograms {
    fn default() -> ServerPrograms {
        ServerPrograms(|_, _, _| {
            let reason = String::from("this server does not start programs");
            Err(FileError { code: states::FEATURE_NOT_SUPPORTED, reason })
        })
    }
}
