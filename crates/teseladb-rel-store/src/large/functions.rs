//! Translated from libpq/be-fsstubs.c of the reference (see NOTICE): the functions `lo_*` of SQL, over descriptors that
//! live as long as the transaction that opened them.

use teseladb_rel_core::large_object::LargeObjects;
use teseladb_rel_core::server_file::{FileError, FileUse, ServerFiles};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states};

use super::object::{INV_READ, INV_WRITE, LargeObject, exists, no_object, without_privileges};

/// The bytes read of a file at a time.
const FILE_BUFFER: usize = 64 << 10;
/// The most bytes a value can have.
const MAX_VALUE: i64 = 0x3fff_ffff - 4;

type Result = SqlResult<Option<Datum>>;

struct Descriptor {
    object: LargeObject,
    /// How many transactions were open, one inside another, where it belongs.
    level: usize,
}

/// The open objects of a session, by their number.
#[derive(Default)]
struct Descriptors(Vec<Option<Descriptor>>);

impl Descriptors {
    fn add(&mut self, descriptor: Descriptor) -> usize {
        if let Some(free) = self.0.iter().position(Option::is_none) {
            self.0[free] = Some(descriptor);
            return free;
        }
        self.0.push(Some(descriptor));
        self.0.len() - 1
    }
}

/// Closes the objects opened in the innermost transaction when it ends, or hands them to the one that holds it.
fn wait_end(s: &mut Session) -> SqlResult<()> {
    let txn = s.txn();
    let level = txn.depth(s).max(1);
    let hook = move |s: &mut Session, joined: bool| {
        let open = &mut s.slot::<Descriptors>().0;
        if level == 1 {
            open.clear();
            return Ok(());
        }
        let mine = |d: &&mut Option<Descriptor>| d.as_ref().is_some_and(|d| d.level >= level);
        let mut handed = false;
        for slot in open.iter_mut().filter(mine) {
            match slot {
                Some(descriptor) if joined => (descriptor.level, handed) = (level - 1, true),
                _ => *slot = None,
            }
        }
        if handed { wait_end(s) } else { Ok(()) }
    };
    txn.at_sub_end(s, Box::new(hook))
}

/// A copy of an open object to work with. What moves it is written back with `keep`.
fn open_object(s: &mut Session, fd: i32) -> SqlResult<LargeObject> {
    let open = &s.slot::<Descriptors>().0;
    let found = usize::try_from(fd).ok().and_then(|n| open.get(n)?.as_ref());
    found.map(|d| d.object.clone()).ok_or_else(|| {
        SqlError::new(states::UNDEFINED_OBJECT, format!("invalid large-object descriptor: {fd}"))
    })
}

fn keep(s: &mut Session, fd: i32, object: LargeObject) {
    let open = &mut s.slot::<Descriptors>().0;
    if let Some(Some(descriptor)) = usize::try_from(fd).ok().and_then(|n| open.get_mut(n)) {
        descriptor.object = object;
    }
}

fn writable(s: &mut Session, fd: i32) -> SqlResult<LargeObject> {
    let object = open_object(s, fd)?;
    if object.writable {
        return Ok(object);
    }
    Err(SqlError::new(
        states::OBJECT_NOT_IN_PREREQUISITE_STATE,
        format!("large object descriptor {fd} was not opened for writing"),
    ))
}

fn writes(s: &mut Session, what: &str) -> SqlResult<()> {
    if !s.txn().read_only(s) {
        return Ok(());
    }
    Err(SqlError::new(
        states::READ_ONLY_SQL_TRANSACTION,
        format!("cannot execute {what} in a read-only transaction"),
    ))
}

/// A result that has to fit in an `integer`.
fn narrow(value: i64, what: &str, fd: i32) -> Result {
    let value = i32::try_from(value).map_err(|_| {
        SqlError::new(
            states::NUMERIC_VALUE_OUT_OF_RANGE,
            format!("{what} result out of range for large-object descriptor {fd}"),
        )
    })?;
    Ok(Some(value.into()))
}

fn lo_open(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let (id, mode) = (c.arg_oid(0)?, c.arg_i32(1)?);
    if mode & INV_WRITE != 0 {
        writes(s, "lo_open(INV_WRITE)")?;
    }
    let object = LargeObject::open(s, id, mode)?;
    let level = s.txn().depth(s).max(1);
    if !s.slot::<Descriptors>().0.iter().flatten().any(|d| d.level == level) {
        wait_end(s)?;
    }
    let fd = s.slot::<Descriptors>().add(Descriptor { object, level });
    Ok(Some((fd as i32).into()))
}

fn lo_close(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let fd = c.arg_i32(0)?;
    open_object(s, fd)?;
    s.slot::<Descriptors>().0[fd as usize] = None;
    Ok(Some(0.into()))
}

fn loread(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let (fd, count) = (c.arg_i32(0)?, c.arg_i32(1)?);
    let mut object = open_object(s, fd)?;
    let bytes = object.read(s, usize::try_from(count).unwrap_or(0))?;
    keep(s, fd, object);
    Ok(Some(bytes.into()))
}

fn lowrite(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let (fd, bytes) = (c.arg_i32(0)?, c.arg_bytes(1)?);
    writes(s, "lowrite()")?;
    let mut object = writable(s, fd)?;
    object.write(s, bytes)?;
    keep(s, fd, object);
    Ok(Some((bytes.len() as i32).into()))
}

fn seek(s: &mut Session, fd: i32, offset: i64, whence: i32) -> SqlResult<i64> {
    let mut object = open_object(s, fd)?;
    let place = object.seek(s, offset, whence)?;
    keep(s, fd, object);
    Ok(place)
}

fn lo_lseek(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let fd = c.arg_i32(0)?;
    let place = seek(s, fd, c.arg_i32(1)?.into(), c.arg_i32(2)?)?;
    narrow(place, "lo_lseek", fd)
}

fn lo_lseek64(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    Ok(Some(seek(s, c.arg_i32(0)?, c.arg_i64(1)?, c.arg_i32(2)?)?.into()))
}

fn lo_tell(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let fd = c.arg_i32(0)?;
    narrow(open_object(s, fd)?.tell(), "lo_tell", fd)
}

fn lo_tell64(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    Ok(Some(open_object(s, c.arg_i32(0)?)?.tell().into()))
}

fn lo_creat(s: &mut Session, _: &mut FnCall<'_>) -> Result {
    writes(s, "lo_creat()")?;
    Ok(Some(LargeObject::create(s, Oid::INVALID)?.into()))
}

fn lo_create(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    writes(s, "lo_create()")?;
    Ok(Some(LargeObject::create(s, c.arg_oid(0)?)?.into()))
}

fn lo_unlink(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let id = c.arg_oid(0)?;
    writes(s, "lo_unlink()")?;
    if !exists(s, id, None)? {
        return Err(no_object(id));
    }
    let owns = s.slot::<LargeObjects>().owns;
    if !without_privileges(s) && !owns(s, id)? {
        return Err(SqlError::new(
            states::INSUFFICIENT_PRIVILEGE,
            format!("must be owner of large object {id}"),
        ));
    }
    for slot in &mut s.slot::<Descriptors>().0 {
        slot.take_if(|d| d.object.id == id);
    }
    LargeObject::remove(s, id)?;
    Ok(Some(1.into()))
}

fn resize(s: &mut Session, fd: i32, size: i64) -> Result {
    let mut object = writable(s, fd)?;
    object.resize(s, size)?;
    Ok(Some(0.into()))
}

fn lo_truncate(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    writes(s, "lo_truncate()")?;
    resize(s, c.arg_i32(0)?, c.arg_i32(1)?.into())
}

fn lo_truncate64(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    writes(s, "lo_truncate64()")?;
    resize(s, c.arg_i32(0)?, c.arg_i64(1)?)
}

fn fragment(s: &mut Session, id: Oid, offset: i64, count: Option<i32>) -> Result {
    let mut object = LargeObject::open(s, id, INV_READ)?;
    let left = object.seek(s, 0, 2)?.saturating_sub(offset).max(0);
    let count = count.map_or(left, |n| left.min(n.into()));
    if count > MAX_VALUE {
        return Err(SqlError::new(
            states::PROGRAM_LIMIT_EXCEEDED,
            "large object read request is too large",
        ));
    }
    object.seek(s, offset, 0)?;
    Ok(Some(object.read(s, count as usize)?.into()))
}

fn lo_get(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    fragment(s, c.arg_oid(0)?, 0, None)
}

fn lo_get_fragment(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let count = c.arg_i32(2)?;
    if count < 0 {
        return Err(SqlError::new(
            states::INVALID_PARAMETER_VALUE,
            "requested length cannot be negative",
        ));
    }
    fragment(s, c.arg_oid(0)?, c.arg_i64(1)?, Some(count))
}

fn lo_from_bytea(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    writes(s, "lo_from_bytea()")?;
    let id = LargeObject::create(s, c.arg_oid(0)?)?;
    LargeObject::open(s, id, INV_WRITE)?.write(s, c.arg_bytes(1)?)?;
    Ok(Some(id.into()))
}

fn lo_put(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    writes(s, "lo_put()")?;
    let mut object = LargeObject::open(s, c.arg_oid(0)?, INV_WRITE)?;
    object.seek(s, c.arg_i64(1)?, 0)?;
    object.write(s, c.arg_bytes(2)?)?;
    // A `void`.
    Ok(Some(Datum::bytes([])))
}

/// The error of a file: what was being done and the reason.
fn file_error<'a>(what: &'a str, path: &'a str) -> impl Fn(FileError) -> SqlError + 'a {
    move |e| SqlError::new(e.code, format!("could not {what} \"{path}\": {}", e.reason))
}

fn import(s: &mut Session, path: &str, id: Oid) -> Result {
    writes(s, "lo_import()")?;
    let ServerFiles(open) = *s.slot::<ServerFiles>();
    let mut file = open(s, path, FileUse::Read).map_err(file_error("open server file", path))?;
    let id = LargeObject::create(s, id)?;
    let mut object = LargeObject::open(s, id, INV_WRITE)?;
    let mut buffer = vec![0; FILE_BUFFER];
    loop {
        let count = file.read(s, &mut buffer).map_err(file_error("read server file", path))?;
        if count == 0 {
            break;
        }
        object.write(s, &buffer[..count])?;
    }
    file.close(s).map_err(file_error("close file", path))?;
    Ok(Some(id.into()))
}

fn lo_import(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    import(s, c.arg_str(0)?, Oid::INVALID)
}

fn lo_import_with_oid(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    import(s, c.arg_str(0)?, c.arg_oid(1)?)
}

fn lo_export(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let (id, path) = (c.arg_oid(0)?, c.arg_str(1)?);
    let mut object = LargeObject::open(s, id, INV_READ)?;
    let ServerFiles(open) = *s.slot::<ServerFiles>();
    let mut file = open(s, path, FileUse::Write).map_err(file_error("create server file", path))?;
    loop {
        let bytes = object.read(s, FILE_BUFFER)?;
        if bytes.is_empty() {
            break;
        }
        file.write(s, &bytes).map_err(file_error("write server file", path))?;
    }
    file.close(s).map_err(file_error("close file", path))?;
    Ok(Some(1.into()))
}

/// Registers the functions.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("be_lo_open", lo_open),
        ("be_lo_close", lo_close),
        ("be_loread", loread),
        ("be_lowrite", lowrite),
        ("be_lo_lseek", lo_lseek),
        ("be_lo_lseek64", lo_lseek64),
        ("be_lo_tell", lo_tell),
        ("be_lo_tell64", lo_tell64),
        ("be_lo_creat", lo_creat),
        ("be_lo_create", lo_create),
        ("be_lo_unlink", lo_unlink),
        ("be_lo_truncate", lo_truncate),
        ("be_lo_truncate64", lo_truncate64),
        ("be_lo_get", lo_get),
        ("be_lo_get_fragment", lo_get_fragment),
        ("be_lo_from_bytea", lo_from_bytea),
        ("be_lo_put", lo_put),
        ("be_lo_import", lo_import),
        ("be_lo_import_with_oid", lo_import_with_oid),
        ("be_lo_export", lo_export),
    ]);
}
