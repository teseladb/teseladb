//! The rows the statistics of a table are worked out with. Translated from commands/analyze.c of the reference (see NOTICE);
//! the ranges choose the rows (FR-011).

use std::rc::Rc;

use teseladb_rel_catalog::foreign::handler_of_table;
use teseladb_rel_core::foreign_sample::{ForeignSample, ForeignSamples, Sampled};
use teseladb_rel_core::ids::{pg_class, pg_inherits};
use teseladb_rel_core::{
    Datum, HashSet, Oid, Relation, Row, Session, SqlError, SqlResult, TupleDesc,
};

use teseladb_rel_nodes::{Flow, Node, Visitor};

use super::Options;
use super::column::apart;
use super::import::import_fetched;
use crate::heap::{Reader, decode, forwarded};
use crate::kv::Span;
use crate::maintenance::{Work, report};
use crate::size::pages;
use crate::store::RelStore;
use teseladb_rel_ddl::restricted::as_owner;

/// Some rows of a table.
pub struct Sample {
    /// The rows.
    pub rows: Vec<Row>,
    /// What is in the place of a value kept apart, which is only read if it is of a column that has to be whole.
    pub apart: Datum,
    /// About how many rows the table has.
    pub total: f64,
    /// The type and the collation of each column.
    pub types: Vec<(Oid, Oid)>,
}

/// The type and the collation of each column of a table.
pub fn types(rel: &Relation) -> Vec<(Oid, Oid)> {
    rel.desc.attributes.iter().map(|a| (a.type_oid, a.collation)).collect()
}

/// Which columns are read, and which ones with their large values.
pub struct Wanted {
    /// Whether each column is read.
    pub read: Vec<bool>,
    /// Whether its large values are.
    pub whole: Vec<bool>,
}

impl Wanted {
    /// No column of a table of some.
    pub fn new(columns: usize) -> Wanted {
        Wanted { read: vec![false; columns], whole: vec![false; columns] }
    }

    /// The columns an expression uses are read whole.
    pub fn used_by(&mut self, expression: &Node) {
        // It never stops before the end.
        let _ = self.node(expression);
    }

    /// A column is read whole.
    pub fn whole_column(&mut self, number: i16) {
        let places = match usize::try_from(number) {
            // The row itself.
            Ok(0) => 0..self.read.len(),
            Ok(n) => n - 1..n.min(self.read.len()),
            Err(_) => return,
        };
        for place in places {
            (self.read[place], self.whole[place]) = (true, true);
        }
    }
}

impl Visitor for Wanted {
    fn node(&mut self, node: &Node) -> Flow {
        if let Node::Var(var) = node {
            self.whole_column(var.varattno);
        }
        node.visit_children(self)
    }
}

/// `acquire_sample_rows`: some rows of a table, `most` at most.
pub fn take(
    s: &mut Session,
    rel: &Rc<Relation>,
    most: usize,
    wanted: &Wanted,
    apart: &Datum,
) -> SqlResult<(Vec<Row>, f64)> {
    let reader = RelStore::of(s)?.reader(s, rel, None)?;
    let prefix = reader.table.row_key(&[]);
    let seed = s.env().random();
    let span = Span::prefix(prefix.clone());
    let sample = reader.kv.borrow_mut().sample(span, reader.at, (most, seed))?;
    let chosen = sample.keys.len() as f64;
    let mut rows = Vec::with_capacity(sample.keys.len());
    for (key, value) in sample.keys {
        s.check()?;
        if forwarded(&value).is_some() {
            continue;
        }
        let mut columns = wanted.read.clone();
        let mut left = reader.table.format.apart(&value.bytes)?;
        left.retain(|i| columns[*i] && !wanted.whole[*i]);
        left.iter().for_each(|i| columns[*i] = false);
        let one = Reader { columns: Some(columns.into()), ..reader.clone() };
        let Some(mut row) = decode(s, &one, &key[prefix.len()..], &value)? else { continue };
        left.iter().for_each(|i| row.row.0[*i] = Some(apart.clone()));
        rows.push(row.row);
    }
    // What a row that moved left behind is a key and not a row.
    let total = if chosen < sample.total {
        (sample.total * rows.len() as f64 / chosen + 0.5).floor()
    } else {
        rows.len() as f64
    };
    Ok((rows, total))
}

/// What the wrapper of a foreign table does for this; `None` when its rows cannot be looked at.
fn wrapper(s: &mut Session, rel: &Relation) -> SqlResult<Option<Rc<dyn ForeignSample>>> {
    let handler = handler_of_table(s, rel.oid)?;
    Ok(s.slot::<ForeignSamples>().of(&handler))
}

/// `ImportForeignStatistics`: puts here the statistics that the other place keeps of a foreign table, and says whether it
/// did. When it did not, the table is analyzed as any other.
pub fn import_foreign(s: &mut Session, rel: &Rc<Relation>, options: &Options) -> SqlResult<bool> {
    let Some(wrapper) = wrapper(s, rel)? else { return Ok(false) };
    let columns = options.columns.as_deref().unwrap_or_default();
    let owner = rel.row.oid(pg_class::RELOWNER)?;
    let done = as_owner(s, owner, |s| {
        let kept = wrapper.statistics(s, rel, columns, options.verbose)?;
        kept.map_or(Ok(false), |kept| import_fetched(s, rel, &kept, options.verbose))
    })?;
    if done {
        report(s, rel.oid, Work::Analyze { auto: options.auto });
    }
    Ok(done)
}

/// `AnalyzeForeignTable`: how many pages a foreign table has; `None` when its rows cannot be looked at.
pub fn foreign_pages(s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Option<u32>> {
    wrapper(s, rel)?.map_or(Ok(None), |wrapper| wrapper.pages(s, rel))
}

/// Some rows of a foreign table, `most` at most.
pub fn take_foreign(
    s: &mut Session,
    rel: &Rc<Relation>,
    most: usize,
    tells: bool,
) -> SqlResult<(Vec<Row>, f64)> {
    let Some(wrapper) = wrapper(s, rel)? else { return Ok((Vec::new(), 0.0)) };
    let Sampled { rows, total } = wrapper.sample(s, rel, most, tells)?;
    Ok((rows, total))
}

/// The tables that inherit from one, itself first, each one before those that inherit from it.
pub fn find_all_inheritors(s: &mut Session, relation: Oid) -> SqlResult<Vec<Oid>> {
    let mut out = vec![relation];
    let mut seen: HashSet<Oid> = HashSet::default();
    seen.insert(relation);
    let mut next = 0;
    while let Some(parent) = out.get(next).copied() {
        next += 1;
        let filter = [(pg_inherits::INHPARENT, parent.into())];
        let catalog = s.catalog();
        let mut children = Vec::new();
        for row in catalog.scan(s, pg_inherits::INHERITS_RELATION_ID, &filter)? {
            if !row.need(pg_inherits::INHDETACHPENDING)?.as_bool()? {
                children.push(row.oid(pg_inherits::INHRELID)?);
            }
        }
        children.sort_unstable();
        out.extend(children.into_iter().filter(|child| seen.insert(*child)));
    }
    Ok(out)
}

/// For each column of a parent, the one of a child with its name; `None` when they are in the same places.
fn by_name(child: &TupleDesc, parent: &TupleDesc) -> SqlResult<Option<Vec<Option<usize>>>> {
    let mut places = Vec::with_capacity(parent.attributes.len());
    for a in &parent.attributes {
        if a.dropped {
            places.push(None);
            continue;
        }
        let found = child.attributes.iter().position(|c| !c.dropped && c.name == a.name);
        let place = found.filter(|i| {
            let c = &child.attributes[*i];
            c.type_oid == a.type_oid && c.type_mod == a.type_mod
        });
        let place = place.ok_or_else(|| {
            SqlError::internal(format!(
                "attribute \"{}\" of a table does not match its parent",
                a.name
            ))
        })?;
        places.push(Some(place));
    }
    let same = child.attributes.len() == parent.attributes.len()
        && places.iter().enumerate().all(|(i, place)| place.is_none_or(|place| place == i));
    Ok((!same).then_some(places))
}

/// `acquire_inherited_sample_rows`: some rows of a table and of those that inherit from it, of each one in proportion to
/// its size. `None` when nobody inherits.
pub fn take_inherited(
    s: &mut Session,
    rel: &Rc<Relation>,
    most: usize,
    wanted: &Wanted,
    tells: bool,
) -> SqlResult<Option<Sample>> {
    let tables = find_all_inheritors(s, rel.oid)?;
    if tables.len() < 2 {
        // It had one that is no longer there. This command has already changed its row of the catalog.
        s.txn().command_counter_increment(s)?;
        let catalog = s.catalog();
        let row = s.relation(rel.oid)?.row.with(pg_class::RELHASSUBCLASS, Some(false.into()));
        catalog.update(s, pg_class::RELATION_RELATION_ID, row)?;
        return Ok(None);
    }
    let source = RelStore::of(s)?.source;
    let mut children = Vec::new();
    for table in tables {
        let child = s.relation(table)?;
        if matches!(child.kind, pg_class::RELKIND_RELATION | pg_class::RELKIND_MATVIEW) {
            let size = pages(&source, s, &child)? as f64;
            children.push((child, size));
        } else if child.kind == pg_class::RELKIND_FOREIGN_TABLE
            && let Some(size) = foreign_pages(s, &child)?
        {
            children.push((child, f64::from(size)));
        }
    }
    if children.is_empty() {
        return Ok(None);
    }
    let all: f64 = children.iter().map(|(_, size)| size).sum();
    let mut out = Sample { rows: Vec::new(), apart: apart(), total: 0.0, types: types(rel) };
    for (child, size) in children.into_iter().filter(|(_, size)| *size > 0.0) {
        let share = (most as f64 * size / all).round_ties_even() as usize;
        let share = share.min(most - out.rows.len());
        if share == 0 {
            continue;
        }
        let places = by_name(&child.desc, &rel.desc)?;
        let of_child = |flags: &[bool]| match &places {
            None => flags.to_vec(),
            Some(places) => {
                let mut of_child = vec![false; child.desc.attributes.len()];
                for (place, flag) in places.iter().zip(flags) {
                    if let Some(place) = place {
                        of_child[*place] = *flag;
                    }
                }
                of_child
            }
        };
        let wanted = Wanted { read: of_child(&wanted.read), whole: of_child(&wanted.whole) };
        let (rows, total) = if child.kind == pg_class::RELKIND_FOREIGN_TABLE {
            take_foreign(s, &child, share, tells)?
        } else {
            take(s, &child, share, &wanted, &out.apart)?
        };
        let in_place = |row: Row| match &places {
            None => row,
            Some(places) => Row(places.iter().map(|p| p.and_then(|p| row.0[p].clone())).collect()),
        };
        out.rows.extend(rows.into_iter().map(in_place));
        out.total += total;
    }
    Ok(Some(out))
}
