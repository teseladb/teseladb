//! Translated from the name spaces of utils/adt/ruleutils.c of the reference (see NOTICE): what a query calls its tables.

use std::rc::Rc;

use teseladb_rel_catalog::lsyscache::get_rel_name;
use teseladb_rel_core::ids::pg_class::RELKIND_RELATION;
use teseladb_rel_core::{HashMap, Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{Alias, AppendRelInfo, Bitmapset, Node, Query, RTEKind, RangeTblEntry};
use teseladb_rel_types::support::clip;

use super::columns::{Columns, columns_of_query, simple_columns};
use super::plan::Place;
use crate::analyze::relation::ACCESS_SHARE;

/// The longest name in bytes.
const NAME_LENGTH: usize = 63;

/// A name, or none.
pub(super) type Name = Option<Rc<str>>;

/// The name of a function and those of its arguments, for the parameters of its body.
#[derive(Clone, Debug)]
pub(super) struct Arguments {
    pub function: String,
    pub names: Vec<Option<String>>,
}

/// `deparse_namespace`: a query around what is written.
#[derive(Clone, Default)]
pub(super) struct Space<'q> {
    pub rtable: &'q [Node],
    pub names: Rc<Vec<Name>>,
    pub columns: Rc<Vec<Columns>>,
    pub subplans: &'q [Node],
    pub ctes: &'q [Node],
    /// The parent of each table, by its number; empty when there is none.
    pub append_rels: Rc<Vec<Option<&'q AppendRelInfo>>>,
    pub old_alias: Option<&'q str>,
    pub new_alias: Option<&'q str>,
    /// The plan where the expression is.
    pub place: Option<Place<'q>>,
    pub arguments: Option<Rc<Arguments>>,
}

/// The place in a list of a table numbered from one.
pub(super) fn place_of(rti: i32) -> Option<usize> {
    usize::try_from(rti).ok()?.checked_sub(1)
}

pub(super) fn entry_of(rtable: &[Node], rti: i32) -> SqlResult<&RangeTblEntry> {
    match place_of(rti).and_then(|n| rtable.get(n)) {
        Some(Node::RangeTblEntry(entry)) => Ok(entry),
        _ => Err(SqlError::internal(format!("invalid range table reference {rti}"))),
    }
}

/// A name with a number after it.
pub(super) fn numbered(name: &str, number: u32) -> String {
    let end = format!("_{number}");
    format!("{}{end}", clip(name, NAME_LENGTH - end.len()))
}

impl<'q> Space<'q> {
    pub fn entry(&self, rti: i32) -> SqlResult<&'q RangeTblEntry> {
        entry_of(self.rtable, rti)
    }

    pub fn name(&self, rti: i32) -> Name {
        self.names.get(place_of(rti)?).cloned().flatten()
    }

    pub fn columns(&self, rti: i32) -> SqlResult<&Columns> {
        let columns = place_of(rti).and_then(|n| self.columns.get(n));
        columns.ok_or_else(|| SqlError::internal(format!("invalid range table reference {rti}")))
    }

    /// `set_deparse_for_query`: a query inside those of `around`.
    pub fn of_query(
        s: &mut Session,
        query: &'q Query,
        around: &[Rc<Space<'q>>],
    ) -> SqlResult<Space<'q>> {
        Ok(Space {
            rtable: &query.rtable,
            names: Rc::new(table_names(s, &query.rtable, around, None)?),
            columns: Rc::new(columns_of_query(s, query)?),
            ctes: &query.cte_list,
            old_alias: query.returning_old_alias.as_deref(),
            new_alias: query.returning_new_alias.as_deref(),
            ..Space::default()
        })
    }

    /// Some tables with the names they have.
    pub fn of_tables(s: &mut Session, rtable: &'q [Node]) -> SqlResult<Space<'q>> {
        let names = Rc::new(table_names(s, rtable, &[], None)?);
        let columns = Rc::new(simple_columns(s, rtable)?);
        Ok(Space { rtable, names, columns, ..Space::default() })
    }
}

/// The entry of a table with a name, for the expressions over its columns.
pub(super) fn table_entry(name: &str, table: Oid) -> Node {
    let alias = Box::new(Alias { aliasname: Some(name.to_owned()), colnames: Vec::new() });
    Node::from(RangeTblEntry {
        rtekind: RTEKind::RteRelation,
        relid: table,
        relkind: RELKIND_RELATION,
        rellockmode: ACCESS_SHARE,
        alias: Some(alias.clone()),
        eref: Some(alias),
        in_from_cl: true,
        ..RangeTblEntry::default()
    })
}

/// `set_rtable_names`: a name for each table, that neither the queries around nor the tables before have.
pub(super) fn table_names(
    s: &mut Session,
    rtable: &[Node],
    around: &[Rc<Space<'_>>],
    used: Option<&Bitmapset>,
) -> SqlResult<Vec<Name>> {
    // How many times each name has been numbered.
    let mut taken: HashMap<Rc<str>, u32> = HashMap::default();
    if !rtable.is_empty() {
        let outer = around.iter().flat_map(|space| space.names.iter()).flatten();
        taken.extend(outer.map(|name| (name.clone(), 0)));
    }
    let mut names = Vec::with_capacity(rtable.len());
    for rti in 1..=rtable.len() as i32 {
        s.check()?;
        let entry = entry_of(rtable, rti)?;
        let own = if used.is_some_and(|used| !used.contains(rti as usize)) {
            None
        } else if let Some(alias) = &entry.alias {
            alias.aliasname.clone()
        } else {
            match entry.rtekind {
                RTEKind::RteRelation => get_rel_name(s, entry.relid)?,
                RTEKind::RteJoin => None,
                _ => entry.eref.as_ref().and_then(|e| e.aliasname.clone()),
            }
        };
        names.push(own.map(|own| free_name(&mut taken, &own)));
    }
    Ok(names)
}

fn free_name(taken: &mut HashMap<Rc<str>, u32>, own: &str) -> Rc<str> {
    let own: Rc<str> = own.into();
    let Some(&before) = taken.get(&own) else {
        taken.insert(own.clone(), 0);
        return own;
    };
    let mut count = before;
    let name: Rc<str> = loop {
        count += 1;
        let name = numbered(&own, count);
        if !taken.contains_key(name.as_str()) {
            break name.into();
        }
    };
    taken.insert(own, count);
    taken.insert(name.clone(), 0);
    name
}
