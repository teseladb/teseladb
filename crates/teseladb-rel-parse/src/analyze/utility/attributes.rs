//! Translated from `transformConstraintAttrs` and `transformColumnType` of parser/parse_utilcmd.c of the reference (see
//! NOTICE): the attributes the grammar leaves after the constraints of a column, and the type of a column.

use teseladb_rel_catalog::lsyscache::format_type_be;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ColumnDef, ConstrType, Constraint, Node};

use crate::analyze::state::ParseState;
use crate::analyze::type_name::{lookup_collation, typename_type};

const DEFERRED_ONLY: &str = "constraint declared INITIALLY DEFERRED must be DEFERRABLE";

/// What has been written of the constraint in course.
#[derive(Default)]
struct Seen {
    deferrability: bool,
    initially: bool,
    enforced: bool,
}

/// The constraints of a column with their attributes put in them.
pub(super) fn gather(p: &ParseState<'_>, written: Vec<Node>) -> SqlResult<Vec<Constraint>> {
    let mut made: Vec<Constraint> = Vec::with_capacity(written.len());
    let mut seen = Seen::default();
    for node in written {
        let Node::Constraint(constraint) = node else {
            let message = format!("unrecognized node type: {}", node.tag());
            return Err(SqlError::internal(message));
        };
        if is_attribute(constraint.contype) {
            apply(p, made.last_mut(), &mut seen, &constraint)?;
        } else {
            seen = Seen::default();
            made.push(*constraint);
        }
    }
    Ok(made)
}

fn is_attribute(kind: ConstrType) -> bool {
    use ConstrType::*;
    matches!(
        kind,
        ConstrAttrDeferrable
            | ConstrAttrNotDeferrable
            | ConstrAttrDeferred
            | ConstrAttrImmediate
            | ConstrAttrEnforced
            | ConstrAttrNotEnforced
    )
}

/// Puts an attribute in the constraint before it.
fn apply(
    p: &ParseState<'_>,
    last: Option<&mut Constraint>,
    seen: &mut Seen,
    attribute: &Constraint,
) -> SqlResult<()> {
    use ConstrType::*;
    let wrong = |message: String| Err(p.error(states::SYNTAX_ERROR, message, attribute.location));
    let (clause, takes): (_, &[ConstrType]) = match attribute.contype {
        ConstrAttrDeferrable => ("DEFERRABLE", &DEFERRABLE),
        ConstrAttrNotDeferrable => ("NOT DEFERRABLE", &DEFERRABLE),
        ConstrAttrDeferred => ("INITIALLY DEFERRED", &DEFERRABLE),
        ConstrAttrImmediate => ("INITIALLY IMMEDIATE", &DEFERRABLE),
        ConstrAttrEnforced => ("ENFORCED", &ENFORCEABLE),
        _ => ("NOT ENFORCED", &ENFORCEABLE),
    };
    let Some(last) = last.filter(|l| takes.contains(&l.contype)) else {
        return wrong(format!("misplaced {clause} clause"));
    };
    let (twice, clauses) = match attribute.contype {
        ConstrAttrDeferrable | ConstrAttrNotDeferrable => {
            (&mut seen.deferrability, "DEFERRABLE/NOT DEFERRABLE")
        }
        ConstrAttrDeferred | ConstrAttrImmediate => {
            (&mut seen.initially, "INITIALLY IMMEDIATE/DEFERRED")
        }
        _ => (&mut seen.enforced, "ENFORCED/NOT ENFORCED"),
    };
    if std::mem::replace(twice, true) {
        return wrong(format!("multiple {clauses} clauses not allowed"));
    }
    match attribute.contype {
        ConstrAttrDeferrable => last.deferrable = true,
        ConstrAttrNotDeferrable => {
            last.deferrable = false;
            if seen.initially && last.initdeferred {
                return wrong(DEFERRED_ONLY.to_owned());
            }
        }
        ConstrAttrDeferred => {
            last.initdeferred = true;
            if !seen.deferrability {
                last.deferrable = true;
            } else if !last.deferrable {
                return wrong(DEFERRED_ONLY.to_owned());
            }
        }
        ConstrAttrImmediate => last.initdeferred = false,
        ConstrAttrEnforced => last.is_enforced = true,
        _ => {
            last.is_enforced = false;
            // It is not enforced, so nothing is known of the rows.
            last.skip_validation = true;
            last.initially_valid = false;
        }
    }
    Ok(())
}

const DEFERRABLE: [ConstrType; 4] = [
    ConstrType::ConstrPrimary,
    ConstrType::ConstrUnique,
    ConstrType::ConstrExclusion,
    ConstrType::ConstrForeign,
];

const ENFORCEABLE: [ConstrType; 2] = [ConstrType::ConstrCheck, ConstrType::ConstrForeign];

/// Fails if the type of a column does not exist or does not take the collation it is given.
pub(super) fn check_type(s: &mut Session, p: &ParseState<'_>, column: &ColumnDef) -> SqlResult<()> {
    let Some(name) = &column.type_name else { return Ok(()) };
    let (form, _) = typename_type(s, name, p.text)?;
    let Some(clause) = &column.coll_clause else { return Ok(()) };
    lookup_collation(s, &clause.collname, p.text, clause.location)?;
    if form.typcollation.is_valid() {
        return Ok(());
    }
    let message = format!("collations are not supported by type {}", format_type_be(s, form.oid)?);
    Err(p.error(states::DATATYPE_MISMATCH, message, clause.location))
}
