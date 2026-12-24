//! The files of the machine of the node that a statement of the relational SQL names (036 FR-006): those of `COPY`, of the
//! large objects and of the tables over files. Each call that blocks runs in a thread that is no shard while the thread of
//! the statement waits, and only the roles that may use the files of the server open one.

use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::time::Duration;

use teseladb_io::engine::wait::{off_shard, sleep};
use teseladb_rel_catalog::{acl, known};
use teseladb_rel_core::server_file::{FileError, FileUse, ServerFile, ServerFiles};
use teseladb_rel_core::{Oid, Session, SqlState, states};

/// Only the owner writes a new file.
const NEW_FILE_MODE: u32 = 0o644;
/// `O_NONBLOCK`: a pipe with a name does not hold the threads of the node while nobody is at its other end.
const NONBLOCK: i32 = if cfg!(target_os = "linux") { 0o4000 } else { 0x4 };
/// `ENXIO`: nobody reads a pipe opened to be written.
const NO_READER: i32 = 6;
/// `EACCES`.
const NOT_ALLOWED: i32 = 13;
/// `EIO`.
const BAD_DEVICE: i32 = 5;
/// `ENFILE` and `EMFILE`.
const TOO_MANY_FILES: [i32; 2] = [23, 24];
/// How long a statement waits before it tries a pipe again.
const RETRY: Duration = Duration::from_millis(5);

/// How the sessions of a node open its files.
pub const SERVER_FILES: ServerFiles = ServerFiles(open);

/// The class of the error of a call about a file.
fn code_of(e: &io::Error) -> SqlState {
    match e.kind() {
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => {
            states::INSUFFICIENT_PRIVILEGE
        }
        ErrorKind::NotFound => states::UNDEFINED_FILE,
        ErrorKind::AlreadyExists => states::DUPLICATE_FILE,
        ErrorKind::NotADirectory | ErrorKind::IsADirectory | ErrorKind::DirectoryNotEmpty => {
            states::WRONG_OBJECT_TYPE
        }
        ErrorKind::StorageFull => states::DISK_FULL,
        ErrorKind::OutOfMemory => states::OUT_OF_MEMORY,
        ErrorKind::InvalidFilename => states::FILE_NAME_TOO_LONG,
        _ => match e.raw_os_error() {
            Some(BAD_DEVICE) => states::IO_ERROR,
            Some(n) if TOO_MANY_FILES.contains(&n) => states::INSUFFICIENT_RESOURCES,
            _ => states::INTERNAL_ERROR,
        },
    }
}

/// The error of a call, with what the system says of it and without its number.
pub(super) fn failed(e: &io::Error) -> FileError {
    let text = e.to_string();
    let reason = text.split(" (os error").next().unwrap_or_default().to_owned();
    FileError { code: code_of(e), reason }
}

/// Fails unless the role of the session may do what `role` may.
pub(super) fn check_role(s: &mut Session, role: Oid) -> Result<(), FileError> {
    let user = s.user;
    match acl::has_privs_of_role(s, user, role) {
        Ok(true) => Ok(()),
        Ok(false) => Err(failed(&io::Error::from_raw_os_error(NOT_ALLOWED))),
        Err(e) => Err(FileError { code: e.code, reason: e.message }),
    }
}

/// Waits a little for the other end of a pipe, unless the statement has to stop.
fn wait_for_other_end(s: &mut Session) -> Result<(), FileError> {
    s.check().map_err(|e| FileError { code: e.code, reason: e.message })?;
    sleep(RETRY);
    Ok(())
}

struct NodeFile {
    /// `None` only while a call has it.
    file: Option<File>,
    /// Whether it is a pipe that nobody has written yet: having no bytes is not its end.
    is_waiting: bool,
}

/// Opens a file, and says whether it is a pipe.
fn open_blocking(path: &str, wanted: FileUse) -> io::Result<(File, bool)> {
    let mut options = OpenOptions::new();
    match wanted {
        FileUse::Read => options.read(true),
        FileUse::Write => options.write(true).create(true).truncate(true).mode(NEW_FILE_MODE),
    };
    let file = options.custom_flags(NONBLOCK).open(path)?;
    let kind = file.metadata()?.file_type();
    if kind.is_dir() {
        return Err(ErrorKind::IsADirectory.into());
    }
    Ok((file, kind.is_fifo()))
}

fn open(s: &mut Session, path: &str, wanted: FileUse) -> Result<Box<dyn ServerFile>, FileError> {
    let role = match wanted {
        FileUse::Read => known::ROLE_PG_READ_SERVER_FILES,
        FileUse::Write => known::ROLE_PG_WRITE_SERVER_FILES,
    };
    check_role(s, role)?;
    loop {
        let path = path.to_owned();
        match off_shard(move || open_blocking(&path, wanted)).and_then(|opened| opened) {
            Ok((file, is_pipe)) => {
                return Ok(Box::new(NodeFile { file: Some(file), is_waiting: is_pipe }));
            }
            Err(e) if e.raw_os_error() == Some(NO_READER) => wait_for_other_end(s)?,
            Err(e) => return Err(failed(&e)),
        }
    }
}

impl NodeFile {
    /// Runs a call with the file in a thread that may block.
    fn with<T: Send + 'static>(
        &mut self,
        call: impl FnOnce(&mut File) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        let mut file = self.file.take().ok_or_else(|| io::Error::other("the file is closed"))?;
        let (file, result) = off_shard(move || {
            let result = call(&mut file);
            (file, result)
        })?;
        self.file = Some(file);
        result
    }
}

impl ServerFile for NodeFile {
    fn size(&self) -> Option<u64> {
        // This asks the file system for what it has in memory of an open file.
        self.file.as_ref()?.metadata().ok().filter(std::fs::Metadata::is_file).map(|m| m.len())
    }

    fn read(&mut self, s: &mut Session, into: &mut [u8]) -> Result<usize, FileError> {
        let length = into.len();
        loop {
            let read = self.with(move |file| {
                let mut bytes = vec![0; length];
                let count = file.read(&mut bytes)?;
                bytes.truncate(count);
                Ok(bytes)
            });
            match read {
                Ok(bytes) if bytes.is_empty() && self.is_waiting && length > 0 => {}
                Ok(bytes) => {
                    self.is_waiting = false;
                    into[..bytes.len()].copy_from_slice(&bytes);
                    return Ok(bytes.len());
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                // Somebody is at the other end now, so the next time without bytes is the end.
                Err(e) if e.kind() == ErrorKind::WouldBlock => self.is_waiting = false,
                Err(e) => return Err(failed(&e)),
            }
            wait_for_other_end(s)?;
        }
    }

    fn write(&mut self, s: &mut Session, bytes: &[u8]) -> Result<(), FileError> {
        let mut left = bytes.to_vec();
        while !left.is_empty() {
            let written = self.with(move |file| {
                let result = file.write(&left);
                Ok((left, result))
            });
            let (rest, result) = written.map_err(|e| failed(&e))?;
            left = rest;
            match result {
                Ok(0) => return Err(failed(&ErrorKind::WriteZero.into())),
                Ok(count) => drop(left.drain(..count)),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => wait_for_other_end(s)?,
                Err(e) => return Err(failed(&e)),
            }
        }
        Ok(())
    }

    fn close(mut self: Box<Self>, _: &mut Session) -> Result<(), FileError> {
        let file = self.file.take();
        off_shard(move || drop(file)).map_err(|e| failed(&e))
    }
}

#[cfg(test)]
#[path = "server_files_tests.rs"]
mod tests;
