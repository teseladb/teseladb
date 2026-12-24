//! The text of a tree, as the files of the tests have it.

use std::ops::Range;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::record::{Record, row_type};
use teseladb_rel_core::{Datum, Oid, Session};
use teseladb_rel_nodes::{Flow, Node, Query, Visit, VisitorMut, to_text_with_locations};

/// Where a row that is a value has the version of its columns.
const VERSION: Range<usize> = 12..20;

/// Takes the versions out of the constants that are rows: the reference has none.
struct WithoutVersions<'a>(&'a mut Session);

impl WithoutVersions<'_> {
    fn is_row(&mut self, mut type_oid: Oid) -> bool {
        loop {
            let info = self.0.type_info(type_oid).expect("the type of a constant");
            if info.kind != t::TYPTYPE_DOMAIN {
                return info.kind == t::TYPTYPE_COMPOSITE;
            }
            type_oid = info.base;
        }
    }
}

impl VisitorMut for WithoutVersions<'_> {
    fn node(&mut self, node: &mut Node) -> Flow {
        if let Node::Const(constant) = node
            && let Some(value) = &constant.constvalue
            && self.is_row(constant.consttype)
        {
            let (columns, of, modifier) = Record::header(value).unwrap();
            let now = row_type(self.0, of, modifier).unwrap().version(columns);
            // The trees of the files, which the views and the rules bring in, never had it.
            if Record::version(value).is_ok_and(|version| version == now) {
                let bytes = value.as_bytes().unwrap();
                let bytes = [&bytes[..VERSION.start], &bytes[VERSION.end..]].concat();
                constant.constvalue = Some(Datum::bytes(bytes));
            }
        }
        node.visit_children_mut(self)
    }
}

/// The text of a tree with its locations.
pub fn text(s: &mut Session, query: &Query) -> String {
    let mut query = query.clone();
    assert!(query.visit_mut(&mut WithoutVersions(s)).is_continue());
    to_text_with_locations(&query)
}
