//! Translated from access/gist/gistget.c of the reference (see NOTICE): which entries of a node can meet the conditions,
//! and how far they are.

use std::rc::Rc;

use teseladb_rel_core::index_support::{GistConsistent, PLACEHOLDER};
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{Datum, Session, SqlError, SqlResult};

use super::function::{COMPRESS, CONSISTENT, DECOMPRESS, DISTANCE};
use super::{Target, change, read_node};
use crate::index::class::format;
use crate::index::tree::search::{Candidate, Descend, Distance, Reached};
use crate::row::RowFormat;
use crate::scan::found::Found;
use crate::table::Index;

/// The search of a GiST index.
pub struct GistSearch {
    index: Rc<Index>,
    format: RowFormat,
    keys: Rc<[ScanKey]>,
    order_by: Rc<[ScanKey]>,
}

impl GistSearch {
    /// A search with some conditions.
    pub fn new(
        _: &mut Session,
        index: &Rc<Index>,
        keys: &[ScanKey],
        order_by: &[ScanKey],
    ) -> SqlResult<GistSearch> {
        let known = |k: &ScanKey| k.column >= 1 && k.column as usize <= index.classes.len();
        if !keys.iter().chain(order_by).all(known) {
            return Err(SqlError::internal("a condition on no column of an index"));
        }
        if keys.iter().any(|k| k.any_of) {
            return Err(SqlError::internal("GiST does not support a list of values"));
        }
        Ok(GistSearch {
            index: index.clone(),
            format: format(&index.classes),
            keys: keys.into(),
            order_by: order_by.into(),
        })
    }

    fn args(key: &ScanKey) -> [Option<Datum>; 5] {
        let strategy = (key.strategy as i16).into();
        let subtype = key.subtype.into();
        let internal = Some(PLACEHOLDER);
        [internal.clone(), key.argument.clone(), Some(strategy), Some(subtype), internal]
    }

    /// `gistindex_keytest`: whether what is below an entry can meet the conditions, and whether the row has to be looked
    /// at to know.
    fn test(
        &self,
        s: &mut Session,
        entry: &[Option<Datum>],
        leaf: bool,
    ) -> SqlResult<Option<bool>> {
        let mut again = false;
        for key in self.keys.iter() {
            let at = key.column as usize - 1;
            if key.argument.is_none() {
                // The key of a node says nothing of the nulls below it, unless there is nothing else.
                let met = if key.strategy == 0 {
                    !leaf || entry[at].is_none()
                } else {
                    entry[at].is_some()
                };
                if !met {
                    return Ok(None);
                }
                continue;
            }
            let Some(value) = entry[at].clone() else { return Ok(None) };
            let class = &self.index.classes[at];
            let data = GistConsistent { key: value, leaf, recheck: true };
            let call = class.call_in(s, CONSISTENT, key.collation, &Self::args(key), data)?;
            if !call.0.map_or(Ok(false), |r| r.as_bool())? {
                return Ok(None);
            }
            again |= call.1.recheck;
        }
        Ok(Some(again))
    }

    fn distances(
        &self,
        s: &mut Session,
        entry: &[Option<Datum>],
        leaf: bool,
    ) -> SqlResult<(Vec<Distance>, bool)> {
        let (mut out, mut again) = (Vec::with_capacity(self.order_by.len()), false);
        for key in self.order_by.iter() {
            let at = key.column as usize - 1;
            let Some(value) = entry[at].clone().filter(|_| key.argument.is_some()) else {
                out.push(None);
                continue;
            };
            let class = &self.index.classes[at];
            let data = GistConsistent { key: value, leaf, recheck: false };
            let call = class.call_in(s, DISTANCE, key.collation, &Self::args(key), data)?;
            again |= call.1.recheck;
            out.push(Some(call.0.map_or(Ok(0.0), |d| d.as_f64())?));
        }
        Ok((out, again))
    }
}

impl Descend for GistSearch {
    type State = ();

    fn expand(
        &self,
        s: &mut Session,
        bytes: &[u8],
        (): &(),
        out: &mut Vec<(Vec<Distance>, Reached<()>)>,
    ) -> SqlResult<()> {
        let (leaf, entries) = read_node(s, &self.format, bytes)?;
        for entry in entries {
            let mut keys = Vec::with_capacity(entry.keys.len());
            for (class, key) in self.index.classes.iter().zip(entry.keys) {
                let key = key.map(|k| change(s, class, DECOMPRESS, k, false));
                keys.push(key.transpose()?);
            }
            let Some(recheck) = self.test(s, &keys, leaf)? else { continue };
            let (distances, recheck_order) = self.distances(s, &keys, leaf)?;
            let reached = match entry.target {
                Target::Node(node) => Reached::Node(node, ()),
                Target::Row(suffix, number) => {
                    let found = Found { suffix, recheck, number: Some(number) };
                    Reached::Row(Candidate { found, recheck_order })
                }
            };
            out.push((distances, reached));
        }
        Ok(())
    }

    fn is_lossy(&self, s: &mut Session, values: Vec<Option<Datum>>) -> SqlResult<bool> {
        let mut keys = Vec::with_capacity(values.len());
        for (class, value) in self.index.classes.iter().zip(values) {
            let key = value.map(|v| change(s, class, COMPRESS, v, true)).transpose()?;
            keys.push(key.map(|k| change(s, class, DECOMPRESS, k, false)).transpose()?);
        }
        Ok(self.distances(s, &keys, true)?.1)
    }
}
