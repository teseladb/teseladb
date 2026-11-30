//! The store of a `file://` archive URL (025 FR-063): the same operations as the object store,
//! each one file action the caller runs. The tests run the actions on a folder of their own.

use std::path::{Path, PathBuf};

use teseladb_objstore::client::{ObjError, Op, Reply};
use teseladb_objstore::local::{FileAction, FileResult, LocalStore};
use teseladb_objstore::multipart::{MIN_PART_BYTES, Upload};

/// A folder of its own for each test.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("teseladb-objstore-{name}-{}", std::process::id()));
    if dir.exists() {
        std::fs::remove_dir_all(&dir).unwrap();
    }
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs `action` on the file system, as the node's I/O would.
fn run(action: FileAction) -> FileResult {
    let io = |r: std::io::Result<FileResult>| match r {
        Ok(done) => done,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => FileResult::NotFound,
        Err(e) => FileResult::Failed(e.to_string()),
    };
    match action {
        FileAction::Answer(_) => FileResult::Done,
        FileAction::Write { path, temp, bytes } => io((|| {
            std::fs::create_dir_all(Path::new(&path).parent().unwrap())?;
            std::fs::create_dir_all(Path::new(&temp).parent().unwrap())?;
            std::fs::write(&temp, &bytes)?;
            std::fs::rename(&temp, &path)?;
            Ok(FileResult::Done)
        })()),
        FileAction::Read { path, range } => io((|| {
            let all = std::fs::read(&path)?;
            let (start, end) = range.unwrap_or((0, all.len() as u64));
            let end = end.min(all.len() as u64) as usize;
            let start = (start as usize).min(end);
            Ok(FileResult::Bytes(all[start..end].to_vec()))
        })()),
        FileAction::Stat { path } => {
            io(std::fs::metadata(&path).map(|m| FileResult::Size(m.len())))
        }
        FileAction::List { root, prefix } => {
            let mut found = Vec::new();
            let mut stack = vec![PathBuf::from(&root)];
            while let Some(dir) = stack.pop() {
                let Ok(entries) = std::fs::read_dir(&dir) else { continue };
                for e in entries {
                    let e = e.unwrap();
                    let p = e.path();
                    if p.is_dir() {
                        stack.push(p);
                        continue;
                    }
                    let key = p.strip_prefix(&root).unwrap().to_string_lossy().into_owned();
                    if key.starts_with(&prefix) {
                        found.push((key, e.metadata().unwrap().len()));
                    }
                }
            }
            FileResult::Entries(found)
        }
        FileAction::Remove { path } => io(std::fs::remove_file(&path).map(|()| FileResult::Done)),
        FileAction::RemoveAll { path } => {
            io(std::fs::remove_dir_all(&path).map(|()| FileResult::Done))
        }
        FileAction::Concat { parts, path, temp, upload } => io((|| {
            let mut all = Vec::new();
            for p in &parts {
                all.extend(std::fs::read(p)?);
            }
            std::fs::create_dir_all(Path::new(&path).parent().unwrap())?;
            std::fs::create_dir_all(Path::new(&temp).parent().unwrap())?;
            std::fs::write(&temp, &all)?;
            std::fs::rename(&temp, &path)?;
            std::fs::remove_dir_all(&upload)?;
            Ok(FileResult::Done)
        })()),
    }
}

fn apply(store: &mut LocalStore, op: &Op) -> Result<Reply, ObjError> {
    let action = store.action(op)?;
    if let FileAction::Answer(reply) = action {
        return Ok(reply);
    }
    store.reply(op, run(action))
}

#[test]
fn a_folder_stores_reads_lists_and_deletes_objects() {
    let dir = folder("ops");
    let mut store = LocalStore::new(dir.to_str().unwrap());
    let put = |key: &str, body: &[u8]| Op::Put { key: key.into(), body: body.to_vec() };
    assert!(matches!(
        apply(&mut store, &put("c1/a.parquet", b"0123456789")),
        Ok(Reply::Stored { .. })
    ));
    apply(&mut store, &put("c1/b.parquet", b"xy")).unwrap();
    apply(&mut store, &put("c2/c.parquet", b"z")).unwrap();
    let get = Op::Get { key: "c1/a.parquet".into(), range: Some((2, 5)) };
    assert_eq!(apply(&mut store, &get), Ok(Reply::Bytes(b"234".to_vec())));
    let whole = Op::Get { key: "c1/a.parquet".into(), range: None };
    assert_eq!(apply(&mut store, &whole), Ok(Reply::Bytes(b"0123456789".to_vec())));
    let head = Op::Head { key: "c1/b.parquet".into() };
    assert!(matches!(apply(&mut store, &head), Ok(Reply::Head { size: 2, .. })));
    let list = Op::List { prefix: "c1/".into(), after: None };
    assert_eq!(
        apply(&mut store, &list),
        Ok(Reply::Listing {
            objects: vec![("c1/a.parquet".into(), 10), ("c1/b.parquet".into(), 2)],
            next: None
        })
    );
    let delete = Op::Delete { key: "c1/a.parquet".into() };
    assert_eq!(apply(&mut store, &delete), Ok(Reply::Deleted));
    assert_eq!(apply(&mut store, &delete), Ok(Reply::Deleted), "already gone");
    assert_eq!(apply(&mut store, &whole), Ok(Reply::Missing));
    assert_eq!(apply(&mut store, &Op::Head { key: "nothing".into() }), Ok(Reply::Missing));
}

#[test]
fn an_upload_in_parts_ends_as_one_file() {
    let dir = folder("parts");
    let mut store = LocalStore::new(dir.to_str().unwrap());
    let mut up = Upload::new("c/big.parquet".into(), MIN_PART_BYTES).unwrap();
    let bytes: Vec<u8> = (0..MIN_PART_BYTES * 2 + 3).map(|i| (i % 251) as u8).collect();
    up.push(&bytes);
    up.close();
    while let Some(op) = up.next_op() {
        let reply = apply(&mut store, &op).unwrap();
        up.done(reply).unwrap();
    }
    assert!(up.stored().is_some());
    let get = Op::Get { key: "c/big.parquet".into(), range: None };
    assert_eq!(apply(&mut store, &get), Ok(Reply::Bytes(bytes)));
    // The parts are gone once the upload is complete, and an abort removes them too.
    let list = Op::List { prefix: String::new(), after: None };
    let Ok(Reply::Listing { objects, .. }) = apply(&mut store, &list) else { panic!() };
    assert_eq!(objects.len(), 1, "{objects:?}");
    let mut up = Upload::new("c/other.parquet".into(), MIN_PART_BYTES).unwrap();
    up.push(&vec![1; MIN_PART_BYTES + 1]);
    let create = up.next_op().unwrap();
    up.done(apply(&mut store, &create).unwrap()).unwrap();
    let part = up.next_op().unwrap();
    up.done(apply(&mut store, &part).unwrap()).unwrap();
    let abort = up.abort().unwrap();
    assert_eq!(apply(&mut store, &abort), Ok(Reply::Deleted));
    let Ok(Reply::Listing { objects, .. }) = apply(&mut store, &list) else { panic!() };
    assert_eq!(objects.len(), 1, "{objects:?}");
    let work: Vec<_> = std::fs::read_dir(dir.join(".uploads")).unwrap().collect();
    assert!(work.is_empty(), "no part nor temporary file is left: {work:?}");
}

#[test]
fn a_key_that_leaves_the_folder_is_refused() {
    let mut store = LocalStore::new("/archive");
    for key in ["../etc/passwd", "a/../../b", "/abs", "a//b", "", "a/./b"] {
        let got = store.action(&Op::Get { key: key.into(), range: None });
        assert!(matches!(got, Err(ObjError::Config { .. })), "{key}: {got:?}");
    }
}

#[test]
fn a_failed_file_action_is_worth_a_retry() {
    let store = LocalStore::new("/archive");
    let op = Op::Put { key: "k".into(), body: Vec::new() };
    let got = store.reply(&op, FileResult::Failed("disk full".into()));
    assert!(matches!(got, Err(ObjError::Transient(_))), "{got:?}");
}
