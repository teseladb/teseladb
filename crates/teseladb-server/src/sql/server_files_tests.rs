//! The files of the node over a real directory. A thread that is no shard makes the calls itself.

use std::path::PathBuf;

use teseladb_rel_core::ids::pg_database;
use teseladb_rel_core::server_file::{FileError, FileUse, ServerFile, ServerFiles};
use teseladb_rel_core::{Row, states};
use teseladb_rel_testkit::Kit;

use super::{Oid, SERVER_FILES, Session};

/// A directory of a test, which goes with it.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("teseladb-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a directory");
        Dir(dir)
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().expect("a text").to_owned()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open(s: &mut Session, path: &str, wanted: FileUse) -> Result<Box<dyn ServerFile>, FileError> {
    let ServerFiles(open) = SERVER_FILES;
    open(s, path, wanted)
}

fn error(s: &mut Session, path: &str, wanted: FileUse) -> FileError {
    open(s, path, wanted).err().expect("an error")
}

fn read_all(s: &mut Session, path: &str) -> Vec<u8> {
    let mut file = open(s, path, FileUse::Read).expect("the file");
    let (mut all, mut part) = (Vec::new(), [0; 7]);
    loop {
        match file.read(s, &mut part).expect("some bytes") {
            0 => break,
            count => all.extend_from_slice(&part[..count]),
        }
    }
    file.close(s).expect("closed");
    all
}

#[test]
fn what_is_written_is_read_and_a_new_write_starts_again() {
    let (dir, mut kit) = (Dir::new("server-files"), Kit::new(&[]));
    let (s, path) = (&mut kit.session, dir.path("t"));
    for text in ["a longer text than the next one", "short"] {
        let mut file = open(s, &path, FileUse::Write).expect("the file");
        let (first, second) = text.split_at(3);
        file.write(s, first.as_bytes()).expect("written");
        file.write(s, second.as_bytes()).expect("written");
        file.close(s).expect("closed");
        assert_eq!(read_all(s, &path), text.as_bytes());
    }
}

#[test]
fn a_file_that_does_not_open_says_why() {
    let (dir, mut kit) = (Dir::new("server-files-why"), Kit::new(&[]));
    let s = &mut kit.session;
    let missing = error(s, &dir.path("no"), FileUse::Read);
    let reason = "No such file or directory".to_owned();
    assert_eq!(missing, FileError { code: states::UNDEFINED_FILE, reason });
    let path = dir.path("");
    assert_eq!(error(s, &path, FileUse::Read).code, states::WRONG_OBJECT_TYPE);
    let reason = "Is a directory".to_owned();
    let expected = FileError { code: states::WRONG_OBJECT_TYPE, reason };
    assert_eq!(error(s, &path, FileUse::Write), expected);
}

/// A database of the session's, which says who is its owner.
fn database(s: &mut Session) {
    let row = Row(vec![None; pg_database::NATTS_PG_DATABASE as usize])
        .with(pg_database::OID, Some(s.database.into()))
        .with(pg_database::DATDBA, Some(s.user.into()));
    s.catalog().insert(s, pg_database::DATABASE_RELATION_ID, row).expect("the database");
}

#[test]
fn a_role_without_the_right_one_opens_nothing() {
    let (dir, mut kit) = (Dir::new("server-files-role"), Kit::new(&[]));
    let (s, path) = (&mut kit.session, dir.path("t"));
    std::fs::write(&path, "kept").expect("a file");
    database(s);
    s.user = Oid(77);
    for wanted in [FileUse::Read, FileUse::Write] {
        assert_eq!(error(s, &path, wanted).code, states::INSUFFICIENT_PRIVILEGE);
    }
    assert_eq!(std::fs::read(&path).expect("the file"), b"kept");
}

fn pipe(path: &str) {
    let made = std::process::Command::new("mkfifo").arg(path).status().expect("a pipe");
    assert!(made.success());
}

/// The other end of a pipe, in a process of its own.
fn shell(script: &str, path: &str) -> std::process::Child {
    let mut command = std::process::Command::new("/bin/sh");
    command.args(["-c", script, "sh", path]).stdout(std::process::Stdio::piped());
    command.spawn().expect("a shell")
}

#[test]
fn a_pipe_is_read_from_when_somebody_writes_it_to_its_end() {
    let (dir, mut kit) = (Dir::new("server-files-pipe"), Kit::new(&[]));
    let path = dir.path("pipe");
    pipe(&path);
    let script = "sleep 0.03; { printf 'one, '; sleep 0.03; printf two; } > \"$1\"";
    let mut writer = shell(script, &path);
    assert_eq!(read_all(&mut kit.session, &path), b"one, two");
    assert!(writer.wait().expect("the writer").success());
}

#[test]
fn a_pipe_is_written_when_somebody_reads_it() {
    let (dir, mut kit) = (Dir::new("server-files-into-pipe"), Kit::new(&[]));
    let (s, path) = (&mut kit.session, dir.path("pipe"));
    pipe(&path);
    let reader = shell("sleep 0.03; wc -c < \"$1\"", &path);
    // More than a pipe holds.
    let mut file = open(s, &path, FileUse::Write).expect("the pipe");
    file.write(s, &vec![b'x'; 300_000]).expect("written");
    file.close(s).expect("closed");
    let read = reader.wait_with_output().expect("the reader").stdout;
    assert_eq!(String::from_utf8_lossy(&read).trim(), "300000");
}
