//! What is published of a table: `get_rel_sync_entry` and what it prepares.

use std::rc::Rc;

use teseladb_rel_catalog::forms::PgPublication;
use teseladb_rel_catalog::inherit::partition_ancestors;
use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_catalog::publication::{
    GENERATED_NONE, GENERATED_STORED, column_list, excluded_publications, included_publications,
    relation_row, schema_publications, topmost_ancestor,
};
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{Relation, Row, Session, SqlError, SqlResult};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{BoolExpr, BoolExprType, Node, from_text};
use teseladb_rel_parse::rewrite::expand_generated_columns;

use super::Action;
use crate::logical::proto::Columns;

/// The actions.
const ACTIONS: usize = 4;
/// Those that change rows, which can have a condition.
const CHANGES: usize = 3;

/// What is published of a table.
pub(super) struct Entry {
    /// The table that who reads knows the changes by: the table itself or a partitioned one above it.
    pub(super) target: Rc<Relation>,
    /// The actions published, in the order of [`Action`].
    actions: [bool; ACTIONS],
    /// The condition of the rows for each action.
    pub(super) filters: [Option<Node>; CHANGES],
    /// The columns.
    pub(super) columns: Columns,
    /// The place in a row of the table of each column of the other one, when they are not the same.
    map: Option<Vec<Option<usize>>>,
}

impl Entry {
    /// What some publications publish of a table.
    pub(super) fn new(
        s: &mut Session,
        publications: &[PgPublication],
        table: &Rc<Relation>,
    ) -> SqlResult<Entry> {
        let included = included_publications(s, table.oid)?;
        let of_schema = schema_publications(s, table.namespace)?;
        let ancestors = partition_ancestors(s, table.oid)?;
        let (mut target, mut level) = (table.oid, 0);
        let mut actions = [false; ACTIONS];
        let mut through: Vec<&PgPublication> = Vec::new();
        for publication in publications {
            let mut found = (table.oid, 0);
            if publication.puballtables {
                // Only the highest one can be left out.
                let root = ancestors.last().copied().unwrap_or(table.oid);
                if publication.pubviaroot {
                    found = (root, ancestors.len());
                }
                if excluded_publications(s, root)?.contains(&publication.oid) {
                    continue;
                }
            } else {
                let above = topmost_ancestor(s, publication.oid, &ancestors)?;
                let oid = &publication.oid;
                if above.is_none() && !included.contains(oid) && !of_schema.contains(oid) {
                    continue;
                }
                found = above.filter(|_| publication.pubviaroot).unwrap_or(found);
            }
            if table.kind == pg_class::RELKIND_PARTITIONED_TABLE && !publication.pubviaroot {
                continue;
            }
            for (has, more) in actions.iter_mut().zip(of(publication)) {
                *has |= more;
            }
            if level > found.1 {
                continue;
            }
            if level < found.1 {
                (target, level) = found;
                through.clear();
            }
            through.push(publication);
        }
        let target = if target == table.oid { table.clone() } else { s.relation(target)? };
        let mut entry = Entry {
            map: (target.oid != table.oid).then(|| places(table, &target)).flatten(),
            target,
            actions,
            filters: [None, None, None],
            columns: Columns::default(),
        };
        if actions[..CHANGES].contains(&true) {
            entry.filters = filters(s, &through, &entry.target)?;
            entry.columns = columns(s, &through, &entry.target)?;
        }
        Ok(entry)
    }

    /// Whether an action is published.
    pub(super) fn publishes(&self, action: Action) -> bool {
        self.actions[action as usize]
    }

    /// A row of the table as one of the other.
    pub(super) fn translate(&self, row: &Row) -> Row {
        let Some(map) = &self.map else { return row.clone() };
        Row(map.iter().map(|at| row.0.get((*at)?).cloned().flatten()).collect())
    }
}

fn of(publication: &PgPublication) -> [bool; ACTIONS] {
    [publication.pubinsert, publication.pubupdate, publication.pubdelete, publication.pubtruncate]
}

/// Where the columns of a partitioned table are in a partition; none when they are in the same places.
fn places(table: &Relation, target: &Relation) -> Option<Vec<Option<usize>>> {
    let place =
        |name: &str| table.desc.attributes.iter().position(|a| !a.dropped && *a.name == *name);
    let columns = &target.desc.attributes;
    let map: Vec<_> =
        columns.iter().map(|a| if a.dropped { None } else { place(&a.name) }).collect();
    let same = table.desc.attributes.len() == columns.len()
        && map.iter().enumerate().all(|(i, at)| *at == Some(i));
    (!same).then_some(map)
}

/// `pgoutput_row_filter_init`. A publication without a condition for an action makes those of the others useless.
fn filters(
    s: &mut Session,
    publications: &[&PgPublication],
    table: &Relation,
) -> SqlResult<[Option<Node>; CHANGES]> {
    let of_schema = schema_publications(s, table.namespace)?;
    let mut all: [Option<Vec<Node>>; CHANGES] = [Some(vec![]), Some(vec![]), Some(vec![])];
    for publication in publications {
        let mut condition = None;
        if !publication.puballtables && !of_schema.contains(&publication.oid) {
            condition = relation_row(s, table.oid, publication.oid)?.and_then(|row| row.prqual);
        }
        let condition = match condition {
            Some(text) => {
                let mut node: Node = from_text(&text)
                    .map_err(|e| SqlError::internal(format!("the filter of a publication: {e}")))?;
                expand_generated_columns(s, &mut node, table, 1)?;
                Some(node)
            }
            None => None,
        };
        for (filters, acts) in all.iter_mut().zip(of(publication)) {
            match (&condition, filters) {
                (Some(node), Some(filters)) if acts => filters.push(node.clone()),
                (None, filters) if acts => *filters = None,
                _ => {}
            }
        }
    }
    let prepare = s.slot::<Pipeline>().prepare;
    let mut out = [const { None }; CHANGES];
    for (out, filters) in out.iter_mut().zip(all) {
        *out = any(filters.unwrap_or_default()).map(|filter| prepare(s, filter)).transpose()?;
    }
    Ok(out)
}

/// `make_orclause`.
fn any(mut filters: Vec<Node>) -> Option<Node> {
    if filters.len() < 2 {
        return filters.pop();
    }
    let any = BoolExpr { boolop: BoolExprType::OrExpr, args: filters, location: -1 };
    Some(Node::BoolExpr(Box::new(any)))
}

fn differ(s: &mut Session, what: &str, table: &Relation) -> SqlResult<SqlError> {
    let schema = get_namespace_name(s, table.namespace)?.unwrap_or_default();
    Ok(SqlError::unsupported(format!(
        "cannot use different {what} for table \"{schema}.{}\" in different publications",
        table.name
    )))
}

/// `check_and_init_gencol` and `pgoutput_column_list_init`.
fn columns(
    s: &mut Session,
    publications: &[&PgPublication],
    table: &Relation,
) -> SqlResult<Columns> {
    let mut lists = Vec::new();
    for publication in publications {
        lists.push(column_list(s, publication, table.oid)?);
    }
    let mut generated = None;
    if table.desc.attributes.iter().any(|a| a.generated != 0) {
        for (publication, _) in publications.iter().zip(&lists).filter(|(_, l)| l.is_none()) {
            if *generated.get_or_insert(publication.pubgencols) != publication.pubgencols {
                return Err(differ(s, "values of publish_generated_columns", table)?);
            }
        }
    }
    let generated = generated.unwrap_or(GENERATED_NONE) == GENERATED_STORED;
    if lists.iter().all(Option::is_none) {
        return Ok(Columns { list: None, generated });
    }
    let without = Columns { list: None, generated };
    let every: Vec<i16> = (1i16..)
        .zip(&table.desc.attributes)
        .filter(|(n, a)| without.has(*n, a))
        .map(|(n, _)| n)
        .collect();
    let mut chosen: Option<Vec<i16>> = None;
    for list in lists {
        let mut list = list.unwrap_or_else(|| every.clone());
        list.sort_unstable();
        match &chosen {
            Some(first) if *first != list => return Err(differ(s, "column lists", table)?),
            _ => chosen = Some(list),
        }
    }
    Ok(Columns { list: chosen, generated })
}
