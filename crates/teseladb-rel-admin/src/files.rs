//! Translated from utils/adt/genfile.c of the reference (see NOTICE), with what it uses of port/path.c: the files of the
//! server. The paths are those of the reference, and the node says what there is in them.

use teseladb_names::rel::TABLESPACE_VERSION_DIRECTORY;
use teseladb_rel_catalog::acl::has_privs_of_role;
use teseladb_rel_core::ids::pg_authid::ROLE_PG_READ_SERVER_FILES;
use teseladb_rel_core::ids::pg_tablespace;
use teseladb_rel_core::server_file::FileError;
use teseladb_rel_core::{
    CacheId, Datum, FnCall, Oid, PgFn, Row, Session, SqlError, SqlResult, states,
};
use teseladb_rel_types::encoding::verify_utf8;

use crate::node::{ReadError, node};
use crate::{Value, record, rows};

/// The most bytes of a value.
const MAX_VALUE: i64 = 0x3fff_ffff - 4;
const LOG: &str = "pg_wal";

pub(crate) const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_read_file_off_len", |s, call| read(s, call, Part::Some, None, true)),
    ("pg_read_file_off_len_missing", |s, call| read(s, call, Part::Some, Some(3), true)),
    ("pg_read_file_all", |s, call| read(s, call, Part::All, None, true)),
    ("pg_read_file_all_missing", |s, call| read(s, call, Part::All, Some(1), true)),
    ("pg_read_binary_file_off_len", |s, call| read(s, call, Part::Some, None, false)),
    ("pg_read_binary_file_off_len_missing", |s, call| read(s, call, Part::Some, Some(3), false)),
    ("pg_read_binary_file_all", |s, call| read(s, call, Part::All, None, false)),
    ("pg_read_binary_file_all_missing", |s, call| read(s, call, Part::All, Some(1), false)),
    ("pg_stat_file", stat_file),
    ("pg_stat_file_1arg", stat_file),
    ("pg_ls_dir", list),
    ("pg_ls_dir_1arg", list),
    ("pg_ls_logdir", |s, call| {
        let folder = log_directory(s);
        files_of(s, call, &folder, false)
    }),
    ("pg_ls_waldir", |s, call| files_of(s, call, LOG, false)),
    ("pg_ls_tmpdir_noargs", |s, call| temporary(s, call, pg_tablespace::DEFAULTTABLESPACE_OID)),
    ("pg_ls_tmpdir_1arg", |s, call| {
        let tablespace = call.arg_oid(0)?;
        temporary(s, call, tablespace)
    }),
    ("pg_ls_archive_statusdir", |s, call| {
        files_of(s, call, &format!("{LOG}/archive_status"), true)
    }),
    ("pg_ls_summariesdir", |s, call| files_of(s, call, &format!("{LOG}/summaries"), true)),
    ("pg_ls_logicalsnapdir", |s, call| files_of(s, call, "pg_logical/snapshots", false)),
    ("pg_ls_logicalmapdir", |s, call| files_of(s, call, "pg_logical/mappings", false)),
    ("pg_ls_replslotdir", |s, call| {
        let name = call.arg_str(0)?.to_owned();
        if !node(s)?.has_slot(s, &name)? {
            let text = format!("replication slot \"{name}\" does not exist");
            return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
        }
        files_of(s, call, &format!("pg_replslot/{name}"), false)
    }),
];

fn failed(doing: &str, path: &str, why: &FileError) -> SqlError {
    SqlError::new(why.code, format!("could not {doing} \"{path}\": {}", why.reason))
}

/// A path without what is not needed to follow it: `canonicalize_path`.
fn canonical(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => match parts.last() {
                Some(&"..") => parts.push(part),
                Some(_) => {
                    parts.pop();
                }
                None if absolute => {}
                None => parts.push(part),
            },
            _ => parts.push(part),
        }
    }
    match (absolute, parts.is_empty()) {
        (true, _) => format!("/{}", parts.join("/")),
        (false, true) => String::from("."),
        (false, false) => parts.join("/"),
    }
}

/// Whether a path is a folder or something in it: `path_is_prefix_of_path`.
fn is_in(folder: &str, path: &str) -> bool {
    path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn log_directory(s: &Session) -> String {
    s.guc.get("log_directory").unwrap_or("log").to_owned()
}

/// The path of an argument. Who may not read any file of the server only reads those of the node.
fn path_of(s: &mut Session, call: &FnCall<'_>) -> SqlResult<String> {
    let path = canonical(call.arg_str(0)?);
    let user = s.user;
    if has_privs_of_role(s, user, Oid(ROLE_PG_READ_SERVER_FILES as u32))? {
        return Ok(path);
    }
    let error = if path.starts_with('/') {
        let log = log_directory(s);
        let known = is_in(&node(s)?.data_directory(), &path);
        if known || (log.starts_with('/') && is_in(&log, &path)) {
            return Ok(path);
        }
        "absolute path not allowed"
    } else {
        if !is_in("..", &path) {
            return Ok(path);
        }
        "path must be in or below the data directory"
    };
    Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, error))
}

/// What is read of a file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    All,
    /// What the second and the third arguments say.
    Some,
}

/// Reads a file. `missing` is the argument that says whether it is no error that it does not exist.
fn read(
    s: &mut Session,
    call: &mut FnCall<'_>,
    part: Part,
    missing: Option<usize>,
    text: bool,
) -> Value {
    let (from, most) = match part {
        Part::All => (0, None),
        Part::Some => (call.arg_i64(1)?, Some(call.arg_i64(2)?)),
    };
    let missing = missing.map_or(Ok(false), |n| call.arg_bool(n))?;
    let invalid = |text: &str| SqlError::new(states::INVALID_PARAMETER_VALUE, text);
    if most.is_some_and(|most| most < 0) {
        return Err(invalid("requested length cannot be negative"));
    }
    let path = path_of(s, call)?;
    if most.is_some_and(|most| most > MAX_VALUE) {
        return Err(invalid("requested length too large"));
    }
    // One more byte says that there are too many.
    let bytes = match node(s)?.read(s, &path, from, most.unwrap_or(MAX_VALUE + 1) as usize) {
        Ok(bytes) => bytes,
        Err(ReadError::Open(why)) if missing && why.code == states::UNDEFINED_FILE => {
            return Ok(None);
        }
        Err(ReadError::Open(why)) => {
            let text = format!("could not open file \"{path}\" for reading: {}", why.reason);
            return Err(SqlError::new(why.code, text));
        }
        Err(ReadError::Seek(why)) => return Err(failed("seek in file", &path, &why)),
        Err(ReadError::Read(why)) => return Err(failed("read file", &path, &why)),
    };
    if bytes.len() as i64 > MAX_VALUE {
        return Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "file length too large"));
    }
    if text {
        verify_utf8(&bytes)?;
    }
    Ok(Some(bytes.into()))
}

fn stat_file(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let missing = call.arg_opt(1).map_or(Ok(false), Datum::as_bool)?;
    let path = path_of(s, call)?;
    let found = match node(s)?.stat(s, &path) {
        Ok(found) => found,
        Err(why) if missing && why.code == states::UNDEFINED_FILE => return Ok(None),
        Err(why) => return Err(failed("stat file", &path, &why)),
    };
    let values = vec![
        Some(Datum::Int8(found.size)),
        Some(Datum::Int8(found.access)),
        Some(Datum::Int8(found.modification)),
        Some(Datum::Int8(found.change)),
        None,
        Some(found.is_directory.into()),
    ];
    record(s, call, values)
}

/// The names in a folder, or none if it does not exist and that is no error.
fn names(s: &mut Session, folder: &str, missing: bool) -> SqlResult<Option<Vec<String>>> {
    match node(s)?.list(s, folder) {
        Ok(names) => Ok(Some(names)),
        Err(why) if missing && why.code == states::UNDEFINED_FILE => Ok(None),
        Err(why) => Err(failed("open directory", folder, &why)),
    }
}

/// `pg_ls_dir` takes nulls for what is not said.
fn list(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let flag = |n: usize| call.arg_opt(n).map_or(Ok(false), Datum::as_bool);
    let (missing, dots) = (flag(1)?, flag(2)?);
    let path = path_of(s, call)?;
    let Some(found) = names(s, &path, missing)? else { return rows(call, Vec::new()) };
    let dots: &[&str] = if dots { &[".", ".."] } else { &[] };
    let all = dots.iter().copied().chain(found.iter().map(String::as_str));
    let all = all.map(|name| Row(vec![Some(name.into())])).collect();
    rows(call, all)
}

/// The files of a folder of the node with their sizes.
fn files_of(s: &mut Session, call: &mut FnCall<'_>, folder: &str, missing: bool) -> Value {
    let mut out = Vec::new();
    for name in names(s, folder, missing)?.unwrap_or_default() {
        if name.starts_with('.') {
            continue;
        }
        let path = format!("{folder}/{name}");
        let found = match node(s)?.stat(s, &path) {
            Ok(found) => found,
            // It went away meanwhile.
            Err(why) if why.code == states::UNDEFINED_FILE => continue,
            Err(why) => return Err(failed("stat file", &path, &why)),
        };
        if found.is_regular {
            let (size, time) = (Datum::Int8(found.size), Datum::Int8(found.modification));
            out.push(Row(vec![Some(name.into()), Some(size), Some(time)]));
        }
    }
    rows(call, out)
}

/// The temporary files of a tablespace.
fn temporary(s: &mut Session, call: &mut FnCall<'_>, tablespace: Oid) -> Value {
    const FOLDER: &str = "pgsql_tmp";
    if s.lookup(CacheId::Tablespaceoid, &[tablespace.into()])?.is_none() {
        let text = format!("tablespace with OID {tablespace} does not exist");
        return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
    }
    let own = [pg_tablespace::DEFAULTTABLESPACE_OID, pg_tablespace::GLOBALTABLESPACE_OID];
    let folder = if own.contains(&tablespace) {
        format!("base/{FOLDER}")
    } else {
        format!("pg_tblspc/{tablespace}/{TABLESPACE_VERSION_DIRECTORY}/{FOLDER}")
    };
    files_of(s, call, &folder, true)
}

#[cfg(test)]
mod tests;
