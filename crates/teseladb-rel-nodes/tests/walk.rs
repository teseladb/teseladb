//! What a walk over a tree goes through.

use teseladb_rel_nodes::{Flow, JsonConstructorExpr, Node, ParamRef, Query, Visitor};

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
