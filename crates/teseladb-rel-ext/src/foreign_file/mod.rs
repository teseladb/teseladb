//! `file_fdw`: tables that are files of the node, or what a program writes, read as `COPY` reads them. Translated from
//! contrib/file_fdw/file_fdw.c of the reference (see NOTICE).

mod options;
mod plan;
mod scan;

use std::rc::Rc;

use teseladb_rel_catalog::bootstrap::BOOTSTRAP_SUPERUSER;
use teseladb_rel_core::foreign_sample::ForeignSamples;
use teseladb_rel_core::security::{SecurityContext, as_user};
use teseladb_rel_core::server_file::{FileError, FileUse, ServerFiles};
use teseladb_rel_core::{Extension, PgFn, Session, SqlError, SqlResult};
use teseladb_rel_exec::foreign::ForeignAccesses;
use teseladb_rel_plan::foreign::ForeignPlanners;

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "file_fdw",
    control: include_str!("../../sql/file_fdw/file_fdw.control"),
    scripts: &[("1.0", include_str!("../../sql/file_fdw/file_fdw--1.0.sql"))],
    library: "file_fdw",
    functions: FUNCTIONS,
    settings: &[],
};

const HANDLER: &str = "file_fdw_handler";

const FUNCTIONS: &[(&str, PgFn)] = &[
    // The routines are found by the name of this one.
    (HANDLER, |_, _| Err(SqlError::internal("the handler of a wrapper is not called"))),
    ("file_fdw_validator", options::validate),
];

/// The bytes of a page.
const PAGE: u64 = 8192;

struct Files;

/// Leaves the wrapper in a session.
pub(crate) fn prepare(s: &mut Session) {
    let files = Rc::new(Files);
    s.slot::<ForeignPlanners>().add(HANDLER, files.clone());
    s.slot::<ForeignAccesses>().add(HANDLER, files.clone());
    s.slot::<ForeignSamples>().add(HANDLER, files);
}

/// How many bytes a file has. A role with the right to choose it chose it, so it is not asked of the one that reads.
fn size(s: &mut Session, path: &str) -> SqlResult<Result<u64, FileError>> {
    let ServerFiles(open) = *s.slot::<ServerFiles>();
    let context = SecurityContext::default();
    let file = match as_user(s, BOOTSTRAP_SUPERUSER, context, |s| Ok(open(s, path, FileUse::Read)))?
    {
        Ok(file) => file,
        Err(e) => return Ok(Err(e)),
    };
    let size = file.size().unwrap_or(0);
    file.close(s).map_err(|e| SqlError::new(e.code, e.reason))?;
    Ok(Ok(size))
}

fn pages(size: u64) -> u32 {
    u32::try_from(size.div_ceil(PAGE)).unwrap_or(u32::MAX).max(1)
}
