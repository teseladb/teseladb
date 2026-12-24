//! The files of this machine that `COPY` names: the data of the battery is read by its path.

use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};

use teseladb_rel_core::server_file::{FileError, FileUse, ServerFile, ServerFiles};
use teseladb_rel_core::{Session, states};

pub const FILES: ServerFiles = ServerFiles(open);

struct Local(File);

fn failed(e: &io::Error) -> FileError {
    let code = match e.kind() {
        ErrorKind::NotFound => states::UNDEFINED_FILE,
        ErrorKind::PermissionDenied => states::INSUFFICIENT_PRIVILEGE,
        _ => states::IO_ERROR,
    };
    let text = e.to_string();
    FileError { code, reason: text.split(" (os error").next().unwrap_or_default().to_owned() }
}

fn open(_: &mut Session, path: &str, usage: FileUse) -> Result<Box<dyn ServerFile>, FileError> {
    let file = match usage {
        FileUse::Read => File::open(path),
        FileUse::Write => File::create(path),
    };
    file.map(|f| Box::new(Local(f)) as Box<dyn ServerFile>).map_err(|e| failed(&e))
}

impl ServerFile for Local {
    fn size(&self) -> Option<u64> {
        self.0.metadata().ok().filter(std::fs::Metadata::is_file).map(|m| m.len())
    }
    fn read(&mut self, _: &mut Session, into: &mut [u8]) -> Result<usize, FileError> {
        self.0.read(into).map_err(|e| failed(&e))
    }
    fn write(&mut self, _: &mut Session, bytes: &[u8]) -> Result<(), FileError> {
        self.0.write_all(bytes).map_err(|e| failed(&e))
    }
    fn close(self: Box<Self>, _: &mut Session) -> Result<(), FileError> {
        Ok(())
    }
}
