//! Cases of the identifier over trees made by hand, and of the constants of a text.

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_nodes::{CmdType, Const, FromExpr, TargetEntry};
use teseladb_rel_testkit::Kit;

use super::*;

/// What the reference gives to `SELECT 1`.
const SELECT_1: i64 = -3_688_696_628_780_506_391;

/// `SELECT` of some expressions, without a table.
fn select(exprs: Vec<Node>) -> Query {
    let target = |(i, expr)| {
        let resno = i16::try_from(i).unwrap() + 1;
        TargetEntry { expr: Some(expr), resno, ..TargetEntry::default() }.into()
    };
    Query {
        command_type: CmdType::CmdSelect,
        jointree: Some(Box::default()),
        target_list: exprs.into_iter().enumerate().map(target).collect(),
        ..Query::default()
    }
}

fn constant(location: i32) -> Node {
    Const { consttype: pg_type::INT4OID, location, ..Const::default() }.into()
}

fn array(count: i32) -> Node {
    let elements = (0..count).map(|i| constant(8 + 2 * i)).collect();
    ArrayExpr { elements, list_start: 7, list_end: 7 + 2 * count, ..ArrayExpr::default() }.into()
}

fn jumble(query: &mut Query) -> JumbleState {
    jumble_query(&Kit::new(&[]).session, query).unwrap()
}

#[test]
fn a_query_has_the_identifier_of_the_reference_whatever_its_constants() {
    let mut query = select(vec![constant(7)]);
    let state = jumble(&mut query);
    assert_eq!(query.query_id, SELECT_1);
    assert_eq!(state.locations[0].location, 7);
    let mut other = select(vec![constant(9)]);
    other.jointree = Some(Box::new(FromExpr::default()));
    jumble(&mut other);
    assert_eq!(other.query_id, SELECT_1);
    let mut two = select(vec![constant(7), constant(10)]);
    jumble(&mut two);
    assert_ne!(two.query_id, SELECT_1);
}

#[test]
fn a_list_of_constants_counts_as_one() {
    let mut short = select(vec![array(2)]);
    let state = jumble(&mut short);
    let whole = ConstLocation { location: 8, length: Some(3), squashed: true, extern_param: false };
    assert_eq!((state.has_squashed_lists, &state.locations[..]), (true, &[whole][..]));
    let mut long = select(vec![array(9)]);
    jumble(&mut long);
    assert_eq!(short.query_id, long.query_id);
    let mut one = select(vec![array(1)]);
    assert!(!jumble(&mut one).has_squashed_lists);
    assert_ne!(short.query_id, one.query_id);
}

#[test]
fn a_long_query_is_hashed_by_parts() {
    let mut long = select((0..500).map(constant).collect());
    assert_eq!(jumble(&mut long).locations.len(), 500);
    let mut longer = select((0..501).map(constant).collect());
    jumble(&mut longer);
    assert_ne!(long.query_id, longer.query_id);
}

#[test]
fn the_highest_parameter_is_kept_unless_there_are_lists() {
    let param = |paramid, location| {
        let paramkind = ParamKind::ParamExtern;
        Node::from(Param { paramkind, paramid, location, ..Param::default() })
    };
    let state = jumble(&mut select(vec![param(3, 7), param(2, 11)]));
    assert_eq!(state.highest_extern_param, 3);
    assert!(state.locations.iter().all(|c| c.extern_param));
    let state = jumble(&mut select(vec![param(3, 40), array(2)]));
    assert_eq!(state.highest_extern_param, 0);
}

#[test]
fn a_statement_is_cut_from_its_text() {
    let text = " select 1 ; select 2\n";
    let cut = |location, length| {
        let (start, length) = clean_query_text(text, location, length);
        &text[start..start + length]
    };
    assert_eq!((cut(0, 9), cut(11, 0), cut(-1, 5)), ("select 1", "select 2", text.trim()));
    assert_eq!(cut(21, 0), "");
}

#[test]
fn the_constants_have_the_length_of_their_text() {
    let at =
        |location| ConstLocation { location, length: None, squashed: false, extern_param: false };
    let text = "select 'a''b', - 12.5, $$x$$, 7";
    let state = JumbleState {
        locations: [30, 7, 15, 15, 23].map(|n| at(n + 100)).to_vec(),
        ..JumbleState::default()
    };
    let kit = Kit::new(&[]);
    let all = constant_lengths(&kit.session, &state, text, 100).unwrap();
    let parts: Vec<Option<&str>> = all
        .iter()
        .map(|c| {
            let start = usize::try_from(c.location - 100).unwrap();
            c.length.map(|n| &text[start..start + usize::try_from(n).unwrap()])
        })
        .collect();
    assert_eq!(parts, [Some("'a''b'"), Some("- 12.5"), None, Some("$$x$$"), Some("7")]);
}
