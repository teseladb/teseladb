//! What a walk over a tree goes through.

use teseladb_rel_core::Oid;
use teseladb_rel_nodes::{
    Flow, JsonConstructorExpr, Node, OpExpr, ParamRef, Query, ScalarArrayOpExpr, Visitor,
};

struct Seen(Vec<&'static str>);

impl Visitor for Seen {
    fn node(&mut self, node: &Node) -> Flow {
        self.0.push(node.tag());
        node.visit_children(self)
    }
}

/// The query of `JSON_ARRAY(query)` is kept to write it back: what runs is in the function.
#[test]
fn the_original_query_of_a_constructor_is_not_a_part_of_it() {
    let made = JsonConstructorExpr {
        func: Some(ParamRef::default().into()),
        orig_query: Some(Query::default().into()),
        ..JsonConstructorExpr::default()
    };
    let mut seen = Seen(Vec::new());
    let _ = seen.node(&made.into());
    assert_eq!(seen.0, ["JsonConstructorExpr", "ParamRef"]);
}

#[test]
fn a_function_that_is_not_known_yet_does_not_make_two_conditions_differ() {
    let of = |function: u32| OpExpr { opno: Oid(96), opfuncid: Oid(function), ..OpExpr::default() };
    assert_eq!(of(65), of(0));
    assert_eq!(of(0), of(65));
    assert_ne!(of(65), of(66));
    let list =
        |hash: u32| ScalarArrayOpExpr { hashfuncid: Oid(hash), ..ScalarArrayOpExpr::default() };
    assert_eq!(list(450), list(0));
    assert_ne!(list(450), list(451));
}
