//! The files of the node that `COPY` reads and writes, with the errors of the reference (see NOTICE).

use teseladb_rel_catalog::bootstrap::BOOTSTRAP_SUPERUSER;
use teseladb_rel_core::security::{SecurityContext, as_user};
use teseladb_rel_core::server_file::{FileError, FileUse, ServerFile, ServerFiles, ServerPrograms};
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::CopyStmt;

/// The bytes that are read at once.
const BLOCK: usize = 64 * 1024;

/// A file, or a program that is read or written as one.
pub struct Open {
    file: Box<dyn ServerFile>,
    path: String,
    is_program: bool,
}

fn told(e: &FileError, what: &str) -> SqlError {
    SqlError::new(e.code, format!("{what}: {}", e.reason))
}

/// The error of a file that cannot be opened.
fn not_open(e: &FileError, path: &str, writes: bool) -> SqlError {
    if !writes && e.code == states::WRONG_OBJECT_TYPE {
        return SqlError::new(e.code, format!("\"{path}\" is a directory"));
    }
    let purpose = if writes { "writing" } else { "reading" };
    let error = told(e, &format!("could not open file \"{path}\" for {purpose}"));
    if e.code != states::UNDEFINED_FILE && e.code != states::INSUFFICIENT_PRIVILEGE {
        return error;
    }
    let product = teseladb_names::rel::PRODUCT;
    let (way, what) = if writes { ("TO", "write") } else { ("FROM", "read") };
    error.hint(format!(
        "COPY {way} instructs the {product} server process to {what} a file. You may want a client-side facility such \
         as psql's \\copy."
    ))
}

/// The error of a program at its end.
fn not_ended(e: FileError, line: &str) -> SqlError {
    if e.code == states::EXTERNAL_ROUTINE_EXCEPTION {
        return SqlError::new(e.code, format!("program \"{line}\" failed")).detail(e.reason);
    }
    told(&e, "could not close pipe to external command")
}

impl Open {
    /// Opens the file of a command, or starts its program.
    pub fn new(s: &mut Session, command: &CopyStmt, path: &str) -> SqlResult<Open> {
        let (is_program, writes) = (command.is_program, !command.is_from);
        let wanted = if writes { FileUse::Write } else { FileUse::Read };
        let path = path.to_owned();
        if is_program {
            let ServerPrograms(start) = *s.slot::<ServerPrograms>();
            let file = start(s, &path, wanted)
                .map_err(|e| told(&e, &format!("could not execute command \"{path}\"")))?;
            return Ok(Open { file, path, is_program });
        }
        if writes && !path.starts_with('/') {
            let message = "relative path not allowed for COPY to file";
            return Err(SqlError::new(states::INVALID_NAME, message));
        }
        let ServerFiles(open) = *s.slot::<ServerFiles>();
        let file = open(s, &path, wanted).map_err(|e| not_open(&e, &path, writes))?;
        Ok(Open { file, path, is_program })
    }

    /// The same for a file that a role with the right to choose it chose before: whoever reads its table needs no more than
    /// the right to read the table.
    pub fn chosen(s: &mut Session, command: &CopyStmt, path: &str) -> SqlResult<Open> {
        let context = SecurityContext::default();
        as_user(s, BOOTSTRAP_SUPERUSER, context, |s| Open::new(s, command, path))
    }

    /// How many bytes it has, 0 when that is not known.
    pub fn size(&self) -> i64 {
        self.file.size().and_then(|size| i64::try_from(size).ok()).unwrap_or(0)
    }

    /// Adds the bytes that follow, none at the end.
    pub fn read(&mut self, s: &mut Session, into: &mut Vec<u8>) -> SqlResult<()> {
        let before = into.len();
        into.resize(before + BLOCK, 0);
        let read = self.file.read(s, &mut into[before..]);
        into.truncate(before + read.as_ref().map_or(0, |count| *count));
        read.map(|_| ()).map_err(|e| told(&e, "could not read from COPY file"))
    }

    /// Writes some bytes.
    pub fn write(&mut self, s: &mut Session, bytes: &[u8]) -> SqlResult<()> {
        let what = if self.is_program { "program" } else { "file" };
        self.file.write(s, bytes).map_err(|e| told(&e, &format!("could not write to COPY {what}")))
    }

    /// Closes it. A program has to have ended well.
    pub fn close(self, s: &mut Session) -> SqlResult<()> {
        let Open { file, path, is_program } = self;
        file.close(s).map_err(|e| {
            if is_program {
                return not_ended(e, &path);
            }
            told(&e, &format!("could not close file \"{path}\""))
        })
    }
}
