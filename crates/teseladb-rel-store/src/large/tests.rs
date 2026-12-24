use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::ids::pg_largeobject::LARGE_OBJECT_RELATION_ID;
use teseladb_rel_core::ids::pg_largeobject_metadata::LARGE_OBJECT_METADATA_RELATION_ID;
use teseladb_rel_core::large_object::{LargeObjectUse, LargeObjects};
use teseladb_rel_core::server_file::{FileError, FileUse, ServerFile, ServerFiles};
use teseladb_rel_core::services::{ScanSpec, WaitPolicy, WriteOutcome};
use teseladb_rel_core::{Datum, FnTable, HashMap, Oid, Row, Session, SqlResult, states};

use super::object::{INV_READ, INV_WRITE};
use crate::kv::memory::MemoryKv;
use crate::testing::Db;

const OPEN: u32 = 952;
const CLOSE: u32 = 953;
const READ: u32 = 954;
const WRITE: u32 = 955;
const SEEK: u32 = 956;
const SEEK64: u32 = 3170;
const TELL: u32 = 958;
const TELL64: u32 = 3171;
const CREATE: u32 = 715;
const RESIZE: u32 = 1004;
const RESIZE64: u32 = 3172;
const FROM_BYTES: u32 = 3457;
const GET: u32 = 3458;
const GET_PART: u32 = 3459;
const PUT: u32 = 3460;
const UNLINK: u32 = 964;
const IMPORT: u32 = 764;
const EXPORT: u32 = 765;

/// What the catalogs will say of who asks.
#[derive(Default)]
struct Rules {
    stranger: bool,
}

/// The files of the server, by their path.
#[derive(Clone, Default)]
struct Files(Rc<RefCell<HashMap<String, Vec<u8>>>>);

struct OpenFile(Files, String, usize);

impl ServerFile for OpenFile {
    fn read(&mut self, _: &mut Session, into: &mut [u8]) -> Result<usize, FileError> {
        let files = self.0.0.borrow();
        let left = &files[&self.1][self.2..];
        let count = left.len().min(into.len()).min(1000);
        into[..count].copy_from_slice(&left[..count]);
        self.2 += count;
        Ok(count)
    }
    fn write(&mut self, _: &mut Session, bytes: &[u8]) -> Result<(), FileError> {
        self.0.0.borrow_mut().get_mut(&self.1).unwrap().extend_from_slice(bytes);
        Ok(())
    }
    fn close(self: Box<Self>, _: &mut Session) -> Result<(), FileError> {
        Ok(())
    }
}

fn create(s: &mut Session, id: Oid) -> SqlResult<Oid> {
    let id = if id.is_valid() { id } else { Oid(20_000) };
    let rel = s.relation(LARGE_OBJECT_METADATA_RELATION_ID)?;
    let row = Row(vec![Some(id.into()), Some(s.user.into()), None]);
    let outcome = s.store().insert(s, &rel, &row, None)?;
    assert!(matches!(outcome, WriteOutcome::Done(_)));
    Ok(id)
}

fn remove(s: &mut Session, id: Oid) -> SqlResult<()> {
    for catalog in [LARGE_OBJECT_METADATA_RELATION_ID, LARGE_OBJECT_RELATION_ID] {
        let rel = s.relation(catalog)?;
        let mut scan = s.store().scan(s, &rel, ScanSpec::default())?;
        while let Some(row) = scan.next(s, Default::default())? {
            if row.row.oid(1)? == id {
                s.store().delete(s, &rel, &row.id, WaitPolicy::Block)?;
            }
        }
    }
    Ok(())
}

fn db(kv: &MemoryKv) -> Db {
    let mut table = FnTable::default();
    super::register(&mut table);
    let mut db = Db::with(kv, table);
    let s = &mut db.kit.session;
    *s.slot::<LargeObjects>() = LargeObjects {
        create,
        remove,
        owns: |s, _| Ok(!s.slot::<Rules>().stranger),
        allows: |s, _, wanted| Ok(wanted == LargeObjectUse::Read || !s.slot::<Rules>().stranger),
    };
    *s.slot::<ServerFiles>() = ServerFiles(|s, path, wanted| {
        let files = s.slot::<Files>().clone();
        if wanted == FileUse::Write {
            files.0.borrow_mut().insert(path.into(), Vec::new());
        } else if !files.0.borrow().contains_key(path) {
            let reason = "No such file or directory".into();
            return Err(FileError { code: states::UNDEFINED_FILE, reason });
        }
        Ok(Box::new(OpenFile(files, path.into(), 0)))
    });
    db
}

impl Db {
    fn lo(&mut self, function: u32, args: &[Datum]) -> SqlResult<Datum> {
        let args: Vec<_> = args.iter().cloned().map(Some).collect();
        let result = self.kit.session.call(Oid(function), Oid::INVALID, &args)?;
        self.next();
        Ok(result.unwrap())
    }
    fn int(&mut self, function: u32, args: &[Datum]) -> i32 {
        self.lo(function, args).unwrap().as_i32().unwrap()
    }
    fn long(&mut self, function: u32, args: &[Datum]) -> i64 {
        self.lo(function, args).unwrap().as_i64().unwrap()
    }
    fn bytes(&mut self, function: u32, args: &[Datum]) -> Vec<u8> {
        self.lo(function, args).unwrap().as_bytes().unwrap().to_vec()
    }
    fn fails(&mut self, function: u32, args: &[Datum]) -> String {
        self.lo(function, args).unwrap_err().message.to_string()
    }
}

fn id(n: u32) -> Datum {
    Oid(n).into()
}

const BOTH: i32 = INV_READ | INV_WRITE;

#[test]
fn an_object_is_read_and_written_where_it_is() {
    let mut db = db(&MemoryKv::new());
    db.begin();
    let text: Vec<u8> = (0..848).map(|i| b'a' + (i % 26) as u8).collect();
    db.lo(FROM_BYTES, &[id(42), text.clone().into()]).unwrap();
    let fd = db.lo(OPEN, &[id(42), BOTH.into()]).unwrap();
    assert_eq!(db.int(SEEK, &[fd.clone(), 104.into(), 0.into()]), 104);
    assert_eq!(db.bytes(READ, &[fd.clone(), 28.into()]), text[104..132]);
    assert_eq!(db.int(SEEK, &[fd.clone(), (-19).into(), 1.into()]), 113);
    assert_eq!(db.int(WRITE, &[fd.clone(), Datum::bytes(b"N")]), 1);
    assert_eq!(db.int(TELL, std::slice::from_ref(&fd)), 114);
    assert_eq!(db.int(SEEK, &[fd.clone(), (-744).into(), 2.into()]), 104);
    assert_eq!(db.bytes(READ, &[fd.clone(), 28.into()])[9], b'N');
    assert_eq!(db.int(CLOSE, std::slice::from_ref(&fd)), 0);
    assert_eq!(db.fails(CLOSE, &[fd]), "invalid large-object descriptor: 0");
}

#[test]
fn an_object_shrinks_and_grows_with_zeros() {
    let mut db = db(&MemoryKv::new());
    db.begin();
    db.lo(FROM_BYTES, &[id(42), Datum::bytes(b"\nI wandered lonely")]).unwrap();
    let fd = db.lo(OPEN, &[id(42), BOTH.into()]).unwrap();
    db.lo(RESIZE, &[fd.clone(), 11.into()]).unwrap();
    assert_eq!(db.bytes(READ, &[fd.clone(), 15.into()]), b"\nI wandered");
    db.lo(RESIZE, &[fd.clone(), 10_000.into()]).unwrap();
    assert_eq!(db.bytes(READ, &[fd.clone(), 10.into()]), [0; 10]);
    let end = |db: &mut Db| db.long(SEEK64, &[fd.clone(), 0i64.into(), 2.into()]);
    assert_eq!(end(&mut db), 10_000);
    db.lo(RESIZE, &[fd.clone(), 5000.into()]).unwrap();
    assert_eq!((end(&mut db), db.int(TELL, std::slice::from_ref(&fd))), (5000, 5000));
    let far = 4_294_967_296i64;
    assert_eq!(db.long(SEEK64, &[fd.clone(), far.into(), 0.into()]), far);
    db.lo(WRITE, &[fd.clone(), Datum::bytes(b"offset:4GB")]).unwrap();
    assert_eq!(db.long(TELL64, std::slice::from_ref(&fd)), far + 10);
    assert_eq!(db.long(SEEK64, &[fd.clone(), (-10i64).into(), 1.into()]), far);
    assert_eq!(db.bytes(READ, &[fd.clone(), 10.into()]), b"offset:4GB");
    assert!(db.fails(TELL, std::slice::from_ref(&fd)).starts_with("lo_tell result out of range"));
    for size in [5_000_000_000i64, 3_000_000_000] {
        db.lo(RESIZE64, &[fd.clone(), size.into()]).unwrap();
        assert_eq!(end(&mut db), size);
    }
    assert_eq!(
        db.fails(SEEK, &[fd.clone(), (-1).into(), 0.into()]),
        "invalid large object seek target: -1"
    );
    assert_eq!(db.fails(SEEK, &[fd, 0.into(), 3.into()]), "invalid whence setting: 3");
}

#[test]
fn a_file_comes_and_goes_whole() {
    let mut db = db(&MemoryKv::new());
    let file: Vec<u8> = (0..70_000u32).map(|i| (i / 7 % 251) as u8).collect();
    db.kit.session.slot::<Files>().0.borrow_mut().insert("/in".into(), file.clone());
    db.begin();
    let object = db.lo(IMPORT, &["/in".into()]).unwrap();
    let fd = db.lo(OPEN, &[object.clone(), BOTH.into()]).unwrap();
    // Half of it in one page and half in the next.
    db.lo(SEEK, &[fd.clone(), 2040.into(), 0.into()]).unwrap();
    db.lo(WRITE, &[fd.clone(), Datum::bytes(b"abcdefghijklmnop")]).unwrap();
    db.lo(SEEK, &[fd.clone(), 2030.into(), 0.into()]).unwrap();
    let wanted = [&file[2030..2040], b"abcdefghijklmnop", &file[2056..2066]].concat();
    assert_eq!(db.bytes(READ, &[fd, 36.into()]), wanted);
    assert_eq!(db.int(EXPORT, &[object.clone(), "/out".into()]), 1);
    let out = db.kit.session.slot::<Files>().0.borrow()["/out"].clone();
    assert_eq!((out.len(), &out[2056..]), (file.len(), &file[2056..]));
    assert_eq!(db.bytes(GET, &[object]), out);
    let error = db.lo(IMPORT, &["/none".into()]).unwrap_err();
    assert_eq!(error.code, states::UNDEFINED_FILE);
    assert_eq!(&*error.message, "could not open server file \"/none\": No such file or directory");
}

#[test]
fn a_part_of_an_object_is_read_and_written() {
    let mut db = db(&MemoryKv::new());
    db.begin();
    db.lo(FROM_BYTES, &[id(7), Datum::bytes(b"\xde\xad\xbe\xef")]).unwrap();
    let part = |db: &mut Db, from: i64, count: i32| {
        db.bytes(GET_PART, &[id(7), from.into(), count.into()])
    };
    assert_eq!(part(&mut db, 1, 2), b"\xad\xbe");
    assert_eq!(part(&mut db, 2, 100), b"\xbe\xef");
    assert!(part(&mut db, 4, 1).is_empty());
    db.lo(PUT, &[id(7), 5i64.into(), Datum::bytes(b"\xaa")]).unwrap();
    assert_eq!(db.bytes(GET, &[id(7)]), b"\xde\xad\xbe\xef\x00\xaa");
    assert_eq!(
        db.fails(GET_PART, &[id(7), 0i64.into(), (-1).into()]),
        "requested length cannot be negative"
    );
    assert_eq!(db.fails(GET, &[id(8)]), "large object 8 does not exist");
}

#[test]
fn a_descriptor_has_its_mode_and_its_transaction() {
    let mut db = db(&MemoryKv::new());
    db.begin();
    db.lo(CREATE, &[id(9)]).unwrap();
    db.commit();
    db.begin();
    let fd = db.lo(OPEN, &[id(9), INV_READ.into()]).unwrap();
    let refused = "large object descriptor 0 was not opened for writing";
    assert_eq!(db.fails(WRITE, &[fd.clone(), Datum::bytes(b"x")]), refused);
    assert_eq!(db.fails(RESIZE, &[fd.clone(), 0.into()]), refused);
    assert_eq!(db.fails(OPEN, &[id(9), 0.into()]), "invalid flags for opening a large object: 0");
    db.kit.session.slot::<Rules>().stranger = true;
    assert_eq!(db.fails(OPEN, &[id(9), BOTH.into()]), "permission denied for large object 9");
    assert_eq!(db.fails(UNLINK, &[id(9)]), "must be owner of large object 9");
    db.kit.session.guc.set("lo_compat_privileges", "on");
    assert_eq!(db.int(OPEN, &[id(9), BOTH.into()]), 1);
    db.commit();
    db.begin();
    assert_eq!(db.fails(TELL, &[fd]), "invalid large-object descriptor: 0");
    let fd = db.lo(OPEN, &[id(9), BOTH.into()]).unwrap();
    assert_eq!(db.int(UNLINK, &[id(9)]), 1);
    assert_eq!(db.fails(TELL, &[fd]), "invalid large-object descriptor: 0");
    assert_eq!(db.fails(UNLINK, &[id(9)]), "large object 9 does not exist");
}

#[test]
fn a_descriptor_of_a_transaction_inside_goes_with_it() {
    let mut db = db(&MemoryKv::new());
    db.begin();
    db.lo(FROM_BYTES, &[id(9), Datum::bytes(b"before")]).unwrap();
    let txn = db.kit.session.txn();
    let open = |db: &mut Db| db.int(OPEN, &[id(9), BOTH.into()]);
    assert_eq!(open(&mut db), 0);
    txn.sub_begin(&mut db.kit.session).unwrap();
    assert_eq!(open(&mut db), 1);
    db.lo(WRITE, &[1.into(), Datum::bytes(b"undone")]).unwrap();
    txn.sub_abort(&mut db.kit.session).unwrap();
    assert_eq!(db.fails(TELL, &[1.into()]), "invalid large-object descriptor: 1");
    assert_eq!(db.bytes(READ, &[0.into(), 9.into()]), b"before");
    // One that joins stays open, until the one it joined is undone.
    txn.sub_begin(&mut db.kit.session).unwrap();
    txn.sub_begin(&mut db.kit.session).unwrap();
    assert_eq!(open(&mut db), 1);
    txn.sub_commit(&mut db.kit.session).unwrap();
    assert_eq!(db.int(TELL, &[1.into()]), 0);
    txn.sub_abort(&mut db.kit.session).unwrap();
    assert_eq!(db.fails(TELL, &[1.into()]), "invalid large-object descriptor: 1");
    db.commit();
}
