//! The programs that `COPY … PROGRAM` starts in the machine of the node (036 FR-006): each one is a process whose pipes the
//! shard polls, so a program that takes its time keeps no thread.

use std::path::Path;

use teseladb::engine::core::coroutine::make_coroutine;
use teseladb::engine::core::future::ExceptionPtr;
use teseladb::engine::core::iostream::{InputStream, OutputStream};
use teseladb::engine::core::reactor::internal_misc::run_in_background;
use teseladb::engine::core::sstring::Sstring;
use teseladb::engine::util::process::experimental::{Process, SpawnParameters, WaitStatus};
use teseladb_rel_catalog::known;
use teseladb_rel_core::server_file::{FileError, FileUse, ServerFile, ServerPrograms};
use teseladb_rel_core::{Session, states};

use super::server_files::{check_role, failed};

const SHELL: &str = "/bin/sh";
/// `SIGPIPE`: a program stops with it when nobody reads what it writes.
const PIPE_SIGNAL: i32 = 13;
/// What a shell ends with when it could not run a command.
const NOT_EXECUTABLE: i32 = 126;
const NOT_FOUND: i32 = 127;
/// What the system calls the signals from 1 on.
const SIGNALS: [&str; 15] = [
    "Hangup",
    "Interrupt",
    "Quit",
    "Illegal instruction",
    "Trace/breakpoint trap",
    "Aborted",
    "Bus error",
    "Floating point exception",
    "Killed",
    "User defined signal 1",
    "Segmentation fault",
    "User defined signal 2",
    "Broken pipe",
    "Alarm clock",
    "Terminated",
];

/// How the sessions of a node start its programs.
pub const SERVER_PROGRAMS: ServerPrograms = ServerPrograms(start);

fn failed_call(e: &ExceptionPtr) -> FileError {
    match e.downcast_ref::<std::io::Error>() {
        Some(e) => failed(e),
        None => FileError { code: states::INTERNAL_ERROR, reason: format!("{e:?}") },
    }
}

/// How a process ended, when it did not end well.
fn how_it_failed(status: &WaitStatus) -> Option<String> {
    match status {
        WaitStatus::Exited(e) => match e.exit_code {
            0 => None,
            NOT_EXECUTABLE => Some("command not executable".to_owned()),
            NOT_FOUND => Some("command not found".to_owned()),
            code => Some(format!("child process exited with exit code {code}")),
        },
        WaitStatus::Signaled(e) => {
            let signal = e.terminating_signal;
            let at = usize::try_from(signal - 1).unwrap_or(usize::MAX);
            let name = SIGNALS.get(at).copied().unwrap_or("unrecognized signal");
            Some(format!("child process was terminated by signal {signal}: {name}"))
        }
    }
}

/// Reads a stream to its end for nobody, so that who writes it never waits.
fn drain(mut stream: InputStream<u8>) {
    run_in_background(make_coroutine(async move {
        while !stream.read().await?.as_slice().is_empty() {}
        stream.close().await
    }));
}

/// The pipe of a program that the statement uses.
enum Pipe {
    Out(InputStream<u8>),
    In(OutputStream<u8>),
}

struct Program {
    process: Process,
    /// `None` once it is closed.
    pipe: Option<Pipe>,
    /// Whether everything it wrote was read.
    ended: bool,
}

fn start(s: &mut Session, line: &str, wanted: FileUse) -> Result<Box<dyn ServerFile>, FileError> {
    check_role(s, known::ROLE_PG_EXECUTE_SERVER_PROGRAM)?;
    let argv = ["sh", "-c", line].map(Sstring::from).to_vec();
    let env = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .map(|(name, value)| Sstring::from(format!("{name}={value}").as_str()))
        .collect();
    let spawned = Process::spawn_with(Path::new(SHELL), SpawnParameters { argv, env });
    let mut process = spawned.get().map_err(|e| failed_call(&e))?;
    drain(process.cerr());
    let mut into = process.cin();
    let pipe = if wanted == FileUse::Read {
        into.close().get().map_err(|e| failed_call(&e))?;
        Pipe::Out(process.cout())
    } else {
        drain(process.cout());
        Pipe::In(into)
    };
    Ok(Box::new(Program { process, pipe: Some(pipe), ended: false }))
}

impl ServerFile for Program {
    fn read(&mut self, _: &mut Session, into: &mut [u8]) -> Result<usize, FileError> {
        let Some(Pipe::Out(out)) = &mut self.pipe else { return Ok(0) };
        let bytes = out.read_up_to(into.len()).get().map_err(|e| failed_call(&e))?;
        let bytes = bytes.as_slice();
        self.ended = bytes.is_empty();
        into[..bytes.len()].copy_from_slice(bytes);
        Ok(bytes.len())
    }

    fn write(&mut self, _: &mut Session, bytes: &[u8]) -> Result<(), FileError> {
        let Some(Pipe::In(into)) = &mut self.pipe else { return Ok(()) };
        into.write(bytes).get().map_err(|e| failed_call(&e))
    }

    fn close(mut self: Box<Self>, _: &mut Session) -> Result<(), FileError> {
        let closed = match self.pipe.take() {
            Some(Pipe::Out(mut out)) => out.close().get(),
            Some(Pipe::In(mut into)) => into.close().get(),
            None => Ok(()),
        };
        let status = self.process.wait().get().map_err(|e| failed_call(&e))?;
        // A program that is not read to its end stops when it writes more, and that is no failure.
        let stopped_here = !self.ended
            && matches!(&status, WaitStatus::Signaled(e) if e.terminating_signal == PIPE_SIGNAL);
        if let Some(reason) = how_it_failed(&status).filter(|_| !stopped_here) {
            return Err(FileError { code: states::EXTERNAL_ROUTINE_EXCEPTION, reason });
        }
        closed.map_err(|e| failed_call(&e))
    }
}

impl Drop for Program {
    /// That of a statement that failed: its pipe closes and nobody waits for how it ends.
    fn drop(&mut self) {
        let Some(pipe) = self.pipe.take() else { return };
        let ends = self.process.wait();
        run_in_background(make_coroutine(async move {
            let _ = match pipe {
                Pipe::Out(mut out) => out.close().await,
                Pipe::In(mut into) => into.close().await,
            };
            ends.await.map(|_| ())
        }));
    }
}
