//! Translated from `setup_description` of the program that makes a cluster of the reference, bin/initdb/initdb.c (see
//! NOTICE): the comments of the functions that are there for an operator.

use teseladb_rel_core::{HashSet, Oid, SqlResult};

use super::Initial;
use crate::forms::*;

/// How starts the comment of an operator that should no longer be used.
const DEPRECATED: &str = "deprecated";

/// Describes the functions of the operators that have no comment of their own, but for those of deprecated operators.
pub(super) fn set(out: &mut Initial) -> SqlResult<()> {
    let functions: HashSet<Oid> = out.forms::<PgProc>()?.iter().map(|p| p.oid).collect();
    let mut described: HashSet<Oid> = HashSet::default();
    let mut deprecated: HashSet<Oid> = HashSet::default();
    for row in out.forms::<PgDescription>()? {
        if row.classoid == PgProc::CATALOG {
            described.insert(row.objoid);
        } else if row.classoid == PgOperator::CATALOG && row.description.starts_with(DEPRECATED) {
            deprecated.insert(row.objoid);
        }
    }
    for operator in out.forms::<PgOperator>()? {
        let function = operator.oprcode;
        if !functions.contains(&function)
            || described.contains(&function)
            || deprecated.contains(&operator.oid)
        {
            continue;
        }
        out.add(&PgDescription {
            objoid: function,
            classoid: PgProc::CATALOG,
            objsubid: 0,
            description: format!("implementation of {} operator", operator.oprname),
        })?;
    }
    Ok(())
}
