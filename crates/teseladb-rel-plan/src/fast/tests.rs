use teseladb_rel_core::Oid;
use teseladb_rel_core::ids::pg_type::{BOOLOID, INT4OID};
use teseladb_rel_nodes::{Node, Query};

use super::*;
use crate::info::State;
use crate::plan::planner::{Level, subquery_planner, wanted_paths};
use crate::plan::testing::{EQ, One, all, col, one, op, ordered, param};

/// The index the short way reads for a query of one table, when it is taken.
fn taken(one: &mut One, query: Query) -> Option<Oid> {
    let s = &mut one.kit.session;
    let mut st = State::default();
    st.glob.default_pgs_mask = wanted_paths(s);
    let p = &mut Planner { s, st: &mut st };
    let root = subquery_planner(p, query, Level::default()).unwrap();
    let rel = p.st[root].base_rel(1).unwrap();
    key_index(p, root, rel).unwrap().map(|index| index.indexoid)
}

fn id_is(value: Node) -> Node {
    op(EQ, BOOLOID, col(1), value)
}

#[test]
fn a_whole_key_is_read_by_its_index_alone() {
    let mut one = one();
    let key = one.kit.session.relation(one.table).unwrap().indexes[0];
    let five = one.value(INT4OID, 5);
    for value in [five.clone(), param()] {
        let query = one.select(all(), vec![id_is(value.clone())]);
        assert_eq!(taken(&mut one, query), Some(key));
        let query = one.select(all(), vec![op(EQ, BOOLOID, value, col(1))]);
        assert_eq!(taken(&mut one, query), Some(key));
    }
    // A condition of a column that no index has changes nothing.
    let text = op(Oid(98), BOOLOID, col(3), col(3));
    let query = one.select(all(), vec![id_is(five), text]);
    assert_eq!(taken(&mut one, query), Some(key));
}

#[test]
fn the_others_are_looked_at_when_they_may_be_better() {
    let mut one = one();
    let five = one.value(INT4OID, 5);
    let a_is = one.a_is(5);
    // Without a condition, with one of a part, with one of another index and with an order.
    let queries = [
        one.select(all(), vec![]),
        one.select(all(), vec![a_is.clone()]),
        one.select(all(), vec![id_is(five.clone()), a_is]),
        one.select(all(), vec![id_is(col(2))]),
        ordered(one.select(all(), vec![id_is(five.clone())]), &[(col(2), false)]),
    ];
    for query in queries {
        assert_eq!(taken(&mut one, query), None);
    }
    one.off("enable_indexscan");
    let query = one.select(all(), vec![id_is(five)]);
    assert_eq!(taken(&mut one, query), None);
}

/// With an index that has the column of the key in its second place all of them are looked at, and the plan is the same.
#[test]
fn the_plan_is_that_of_the_whole_search() {
    let sizes = [(50, 4000.0), (1, 3.0), (1, 60.0), (3, 200.0)];
    let settings = [None, Some("enable_indexonlyscan"), Some("enable_bitmapscan")];
    for ((pages, rows), off) in sizes.iter().flat_map(|size| settings.map(|off| (*size, off))) {
        let plans = [false, true].map(|whole| {
            let mut one = one();
            if let Some(name) = off {
                one.off(name);
            }
            one.kit.sized(one.table, pages, rows);
            if whole {
                let other = one.kit.index(one.table, "one_a_id", &[2, 1], false);
                one.kit.sized(other, pages.min(18), rows);
            }
            let five = one.value(INT4OID, 5);
            // The whole row, and the key alone, which its index has.
            [all(), vec![col(1)]].map(|columns| {
                let query = one.select(columns, vec![id_is(five.clone())]);
                assert_eq!(taken(&mut one, query.clone()).is_none(), whole);
                one.explain(query)
            })
        });
        assert_eq!(plans[0], plans[1], "{pages} pages without {off:?}");
    }
}
