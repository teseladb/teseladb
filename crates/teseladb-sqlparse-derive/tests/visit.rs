//! Tests of the derives: what a derived traversal visits, in which order, and which hooks it calls.

use core::ops::ControlFlow;

use teseladb_sqlparse::ast::{Ident, ObjectName, Visit, VisitMut, Visitor, VisitorMut};
use teseladb_sqlparse_derive::{Visit, VisitMut};

fn name(text: &str) -> ObjectName {
    ObjectName::from(vec![Ident::new(text)])
}

/// Writes down every relation it is shown, before and after its children.
#[derive(Default)]
struct Log(Vec<String>);

impl Visitor for Log {
    type Break = ();

    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<()> {
        self.0.push(format!("pre {relation}"));
        ControlFlow::Continue(())
    }

    fn post_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<()> {
        self.0.push(format!("post {relation}"));
        ControlFlow::Continue(())
    }
}

/// Stops at the relation called `stop`.
struct StopAt(Vec<String>);

impl Visitor for StopAt {
    type Break = String;

    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<String> {
        if relation.to_string() == "stop" {
            return ControlFlow::Break(format!("after {}", self.0.len()));
        }
        self.0.push(relation.to_string());
        ControlFlow::Continue(())
    }
}

/// Gives every relation it is shown a prefix.
struct Prefix;

impl VisitorMut for Prefix {
    type Break = ();

    fn post_visit_relation(&mut self, relation: &mut ObjectName) -> ControlFlow<()> {
        *relation = name(&format!("p_{relation}"));
        ControlFlow::Continue(())
    }
}

fn seen<T: Visit>(node: &T) -> Vec<String> {
    let mut log = Log::default();
    assert!(node.visit(&mut log).is_continue());
    log.0
}

#[derive(Visit, VisitMut)]
struct Named {
    #[visit(with = "visit_relation")]
    table: ObjectName,
    plain: ObjectName,
    #[visit(with = "visit_relation")]
    maybe: Option<ObjectName>,
    count: u64,
}

#[derive(Visit, VisitMut)]
struct Tuple(#[visit(with = "visit_relation")] ObjectName, bool);

#[derive(Visit, VisitMut)]
struct Unit;

#[derive(Visit, VisitMut)]
enum Choice {
    Nothing,
    One(#[visit(with = "visit_relation")] ObjectName),
    Pair(Named, Vec<Tuple>),
    Fields {
        #[visit(with = "visit_relation")]
        left: ObjectName,
        right: Option<Box<Choice>>,
    },
}

#[derive(Visit, VisitMut)]
struct Wrapper<T> {
    inner: Vec<T>,
    last: Option<T>,
}

fn named(table: &str, maybe: Option<&str>) -> Named {
    Named { table: name(table), plain: name("plain"), maybe: maybe.map(name), count: 3 }
}

#[test]
fn a_struct_visits_its_fields_in_order_and_calls_the_hook_of_the_ones_that_have_it() {
    assert_eq!(seen(&named("t", Some("m"))), ["pre t", "post t", "pre m", "post m"]);
}

#[test]
fn an_optional_field_with_a_hook_calls_it_only_when_it_has_a_value() {
    assert_eq!(seen(&named("t", None)), ["pre t", "post t"]);
}

#[test]
fn a_tuple_struct_and_a_unit_struct_are_visited() {
    assert_eq!(seen(&Tuple(name("a"), true)), ["pre a", "post a"]);
    assert_eq!(seen(&Unit), Vec::<String>::new());
}

#[test]
fn each_kind_of_variant_visits_its_own_fields() {
    assert_eq!(seen(&Choice::Nothing), Vec::<String>::new());
    assert_eq!(seen(&Choice::One(name("one"))), ["pre one", "post one"]);
    let pair =
        Choice::Pair(named("t", None), vec![Tuple(name("a"), false), Tuple(name("b"), true)]);
    assert_eq!(seen(&pair), ["pre t", "post t", "pre a", "post a", "pre b", "post b"]);
    let nested = Choice::Fields { left: name("l"), right: Some(Box::new(Choice::One(name("r")))) };
    assert_eq!(seen(&nested), ["pre l", "post l", "pre r", "post r"]);
}

#[test]
fn a_generic_type_visits_what_it_holds() {
    let wrapper =
        Wrapper { inner: vec![Tuple(name("a"), true)], last: Some(Tuple(name("z"), true)) };
    assert_eq!(seen(&wrapper), ["pre a", "post a", "pre z", "post z"]);
}

#[test]
fn a_break_stops_the_traversal_and_comes_back_to_the_caller() {
    let pair = Choice::Pair(named("t", Some("stop")), vec![Tuple(name("never"), false)]);
    let mut visitor = StopAt(Vec::new());
    assert_eq!(pair.visit(&mut visitor), ControlFlow::Break("after 1".to_string()));
    assert_eq!(visitor.0, ["t"]);
}

#[test]
fn the_mutable_traversal_changes_what_the_hooks_are_shown() {
    let mut pair = Choice::Pair(named("t", Some("m")), vec![Tuple(name("a"), false)]);
    assert!(VisitMut::visit(&mut pair, &mut Prefix).is_continue());
    assert_eq!(seen(&pair), ["pre p_t", "post p_t", "pre p_m", "post p_m", "pre p_a", "post p_a"]);
    let Choice::Pair(first, _) = &pair else { unreachable!("the variant does not change") };
    assert_eq!(first.plain.to_string(), "plain", "a field without a hook is left as it was");
    assert_eq!(first.count, 3);
}
