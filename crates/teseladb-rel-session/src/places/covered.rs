//! The keys that a rule of a table, of an index or of a partition is about.

use teseladb_keys::rel::whole;
use teseladb_rel_catalog::inherit::{NO_LOCK, children};
use teseladb_rel_catalog::lsyscache::get_class;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{HashSet, Oid, Session, SqlResult};
use teseladb_rel_store::online::alone;
use teseladb_rel_store::table::space_of;
use teseladb_rel_store::{RelStore, size};

use super::{is_index, is_partitioned};

/// Keys that a rule is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Covered {
    /// The relation with the rule.
    pub rule: Oid,
    /// Whether they are the entries of an index, which are among the keys of its table.
    pub is_index: bool,
    /// The first key.
    pub start: Vec<u8>,
    /// The first key out.
    pub end: Vec<u8>,
}

/// The keys that the rules of these relations of the database of the session are about, and those of them that are not
/// there any more. The rule of a table goes on in its partitions at any depth, but in those that have their own.
///
/// # Errors
///
/// The catalogs cannot be read.
pub fn covered(s: &mut Session, rules: &[Oid]) -> SqlResult<(Vec<Covered>, Vec<Oid>)> {
    let ruled: HashSet<Oid> = rules.iter().copied().collect();
    alone(s, |s| {
        let (mut found, mut gone) = (Vec::new(), Vec::new());
        for rule in rules {
            if get_class(s, *rule)?.is_none() {
                gone.push(*rule);
                continue;
            }
            for leaf in leaves(s, *rule, &ruled)? {
                found.extend(keys_of(s, *rule, leaf)?);
            }
        }
        Ok((found, gone))
    })
}

/// A relation, or its partitions at any depth when it has them, without those under one of `without`.
pub(super) fn leaves(
    s: &mut Session,
    relation: Oid,
    without: &HashSet<Oid>,
) -> SqlResult<Vec<Oid>> {
    let (mut found, mut next) = (Vec::new(), vec![relation]);
    while let Some(oid) = next.pop() {
        s.check()?;
        let Some(class) = get_class(s, oid)? else { continue };
        if !is_partitioned(class.relkind) {
            found.push(oid);
            continue;
        }
        let parts = children(s, oid, true, NO_LOCK)?;
        next.extend(parts.into_iter().rev().filter(|part| !without.contains(part)));
    }
    Ok(found)
}

/// All the keys of a table, with its indexes and what it keeps besides, or those of the entries of an index.
fn keys_of(s: &mut Session, rule: Oid, leaf: Oid) -> SqlResult<Option<Covered>> {
    let rel = s.relation(leaf)?;
    let is_index = is_index(rel.kind);
    let (start, end) = match rel.kind {
        pg_class::RELKIND_RELATION | pg_class::RELKIND_MATVIEW => {
            let space = space_of(s, &rel)?;
            whole(space.prefix())
        }
        pg_class::RELKIND_INDEX => {
            let source = RelStore::of(s)?.source();
            let Some((space, part)) = size::part_of(&source, s, &rel)? else { return Ok(None) };
            space.part_span(part)
        }
        // The rows of a foreign table are in another place.
        _ => return Ok(None),
    };
    Ok(Some(Covered { rule, is_index, start, end }))
}

/// Whether the entries of an index, or of some of its partitions, are the rows of the table.
pub(super) fn has_the_rows(s: &mut Session, index: Oid) -> SqlResult<bool> {
    for leaf in leaves(s, index, &HashSet::default())? {
        if size::orders_table(s, leaf)? {
            return Ok(true);
        }
    }
    let info = s.relation(index)?.index.clone();
    // A partitioned table without partitions says it only by its key.
    Ok(info.is_some_and(|i| i.primary))
}
