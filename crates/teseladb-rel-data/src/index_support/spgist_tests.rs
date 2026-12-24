//! A tree of ranges made and read with the functions of the class for SP-GiST.

use std::rc::Rc;

use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::index_support::{
    PLACEHOLDER, SpgAction, SpgChoose, SpgConfig, SpgInner, SpgInnerConsistent, SpgLeafConsistent,
    SpgPath, SpgPickSplit, call,
};
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{Datum, Oid};

use crate::testing::{Test, describe};

const P: Option<Datum> = Some(PLACEHOLDER);
/// How many leaves a page has here.
const PAGE: usize = 8;

enum Tree {
    Inner(SpgInner, Vec<Tree>),
    Leaves(Vec<Datum>),
}

fn ask<D: 'static>(test: &mut Test, function: Oid, data: D) -> (Option<Datum>, D) {
    let done = call(test.s(), function, Oid(100), &[P, P], &None, data);
    done.unwrap_or_else(|e| panic!("{function}: {}", describe(e)))
}

fn build(test: &mut Test, values: Vec<Datum>, level: i32) -> Tree {
    if values.len() <= PAGE {
        return Tree::Leaves(values);
    }
    let count = values.len();
    let data = SpgPickSplit { datums: values, level, ..SpgPickSplit::default() };
    let made = ask(test, f::F_SPG_RANGE_QUAD_PICKSPLIT, data).1;
    assert_eq!((made.map.len(), made.leaves.len()), (count, count));
    let mut nodes = vec![Vec::new(); made.nodes];
    made.map.iter().zip(made.leaves).for_each(|(node, leaf)| nodes[*node].push(leaf));
    // When one node has them all, the method makes nodes that are the same.
    let all_the_same = nodes.iter().any(|n| n.len() == count);
    if all_the_same {
        let all = nodes.concat();
        nodes.clear();
        nodes.extend(all.chunks(PAGE).map(<[Datum]>::to_vec));
    }
    let labels = vec![None; nodes.len()];
    let inner = SpgInner { all_the_same, prefix: made.prefix, labels };
    let nodes = nodes.into_iter().map(|leaves| build(test, leaves, level + 1)).collect();
    Tree::Inner(inner, nodes)
}

fn add(test: &mut Test, tree: &mut Tree, value: Datum, level: i32) {
    let (inner, nodes) = match tree {
        Tree::Leaves(leaves) => return leaves.push(value),
        Tree::Inner(inner, nodes) => (inner, nodes),
    };
    let leaf = value.clone();
    let data = SpgChoose { datum: value, leaf, level, inner: inner.clone(), action: None };
    let made = ask(test, f::F_SPG_RANGE_QUAD_CHOOSE, data).1.action;
    let Some(SpgAction::Match { node, rest, .. }) = made else { panic!("{made:?}") };
    add(test, &mut nodes[node], rest, level + 1);
}

/// Gives the leaves that meet some conditions, and counts in `seen` those looked at.
fn search(
    test: &mut Test,
    tree: &Tree,
    keys: &Rc<[ScanKey]>,
    path: SpgPath,
    seen: &mut usize,
) -> Vec<Datum> {
    let (inner, nodes) = match tree {
        Tree::Inner(inner, nodes) => (inner.clone(), nodes),
        Tree::Leaves(leaves) => {
            *seen += leaves.len();
            let meets = |leaf: &&Datum| {
                let data = SpgLeafConsistent {
                    keys: keys.clone(),
                    leaf: Some((*leaf).clone()),
                    recheck: true,
                    ..SpgLeafConsistent::default()
                };
                let (yes, data) = ask(test, f::F_SPG_RANGE_QUAD_LEAF_CONSISTENT, data);
                assert!(!data.recheck);
                yes.unwrap().as_bool().unwrap()
            };
            return leaves.iter().filter(meets).cloned().collect();
        }
    };
    let data = SpgInnerConsistent { keys: keys.clone(), inner, path, ..Default::default() };
    let visit = ask(test, f::F_SPG_RANGE_QUAD_INNER_CONSISTENT, data).1.visit;
    let mut found = Vec::new();
    for to in visit {
        let path = SpgPath { traversal: to.traversal, ..SpgPath::default() };
        found.extend(search(test, &nodes[to.node], keys, path, seen));
    }
    found
}

fn sorted(test: &mut Test, values: &[Datum]) -> Vec<String> {
    let mut out: Vec<String> =
        values.iter().map(|v| test.show(t::INT4RANGEOID, &Some(v.clone()))).collect();
    out.sort();
    out
}

#[test]
fn a_tree_gives_what_the_operators_give() {
    let mut test = Test::new();
    let docs = include_str!("cases/docs.tsv").lines().filter_map(|l| l.strip_prefix("int4range\t"));
    let mut values: Vec<Datum> =
        docs.map(|text| test.val(t::INT4RANGEOID, text).unwrap()).collect();
    let mut tree = build(&mut test, values[..150].to_vec(), 0);
    for value in &values[150..] {
        add(&mut test, &mut tree, value.clone(), 0);
    }
    let operators = [
        (1, f::F_RANGE_BEFORE),
        (2, f::F_RANGE_OVERLEFT),
        (3, f::F_RANGE_OVERLAPS),
        (4, f::F_RANGE_OVERRIGHT),
        (5, f::F_RANGE_AFTER),
        (6, f::F_RANGE_ADJACENT),
        (7, f::F_RANGE_CONTAINS),
        (8, f::F_RANGE_CONTAINED_BY),
        (16, f::F_RANGE_CONTAINS_ELEM),
        (18, f::F_RANGE_EQ),
    ];
    let key = |strategy: u16, function: Oid, argument: Datum| ScanKey {
        column: 1,
        strategy,
        subtype: Oid::INVALID,
        collation: Oid::INVALID,
        function,
        argument: Some(argument),
        any_of: false,
    };
    let queries: Vec<Datum> = values.iter().step_by(4).cloned().collect();
    for (strategy, function) in operators {
        let (mut seen, mut asked) = (0, 0);
        for (n, query) in queries.iter().enumerate() {
            let is_value = strategy == 16;
            let query = if is_value { Datum::Int4(n as i32 * 2 - 50) } else { query.clone() };
            let kind = if is_value { t::INT4OID } else { t::INT4RANGEOID };
            // A second condition goes with one of every two.
            let mut keys = vec![key(strategy, function, query.clone())];
            let also = queries[queries.len() - 1 - n].clone();
            if n % 2 == 1 {
                keys.push(key(3, f::F_RANGE_OVERLAPS, also.clone()));
            }
            let mut wanted = Vec::new();
            for value in &values {
                let mut meets = |function, kind, query: &Datum| {
                    let args = [Some(value.clone()), Some(query.clone())];
                    let yes = test.call(function, &[t::INT4RANGEOID, kind], &args).unwrap();
                    yes.unwrap().as_bool().unwrap()
                };
                if meets(function, kind, &query)
                    && (n % 2 == 0 || meets(f::F_RANGE_OVERLAPS, t::INT4RANGEOID, &also))
                {
                    wanted.push(value.clone());
                }
            }
            let path = SpgPath::default();
            let found = search(&mut test, &tree, &keys.into(), path, &mut seen);
            assert_eq!(sorted(&mut test, &found), sorted(&mut test, &wanted), "{strategy} {n}");
            asked += values.len();
        }
        assert!(seen * 10 < asked * 9, "{strategy}: it looks at {seen} of {asked}");
    }
    // A tree whose first leaves are all empty.
    values.retain(|v| v.as_bytes().unwrap()[4] != 1);
    let empty = test.val(t::INT4RANGEOID, "empty").unwrap();
    let inner = SpgInner { all_the_same: false, prefix: None, labels: vec![None; 2] };
    let mut tree =
        Tree::Inner(inner, vec![Tree::Leaves(vec![empty.clone(); 3]), Tree::Leaves(Vec::new())]);
    for value in &values {
        add(&mut test, &mut tree, value.clone(), 0);
    }
    let all = values.len();
    for (strategy, function, query, count) in [
        (18, f::F_RANGE_EQ, "empty", 3),
        (7, f::F_RANGE_CONTAINS, "empty", all + 3),
        (8, f::F_RANGE_CONTAINED_BY, "empty", 3),
        (8, f::F_RANGE_CONTAINED_BY, "(,)", all + 3),
        (3, f::F_RANGE_OVERLAPS, "(,)", all),
        (3, f::F_RANGE_OVERLAPS, "empty", 0),
    ] {
        let query = test.val(t::INT4RANGEOID, query).unwrap();
        let keys = [key(strategy, function, query)].into();
        let found = search(&mut test, &tree, &keys, SpgPath::default(), &mut 0);
        assert_eq!(found.len(), count, "{strategy}");
    }
}

#[test]
fn a_page_of_empty_ranges_has_a_node_for_the_rest() {
    let mut test = Test::new();
    let empty = test.val(t::INT4RANGEOID, "empty").unwrap();
    let data = SpgPickSplit { datums: vec![empty; 3], ..SpgPickSplit::default() };
    let made = ask(&mut test, f::F_SPG_RANGE_QUAD_PICKSPLIT, data).1;
    assert_eq!((made.nodes, made.prefix, made.map), (2, None, vec![0; 3]));
    let config = ask(&mut test, f::F_SPG_RANGE_QUAD_CONFIG, SpgConfig::default()).1;
    assert_eq!((config.prefix, config.label), (t::ANYRANGEOID, t::VOIDOID));
    assert!(config.can_return_data && !config.long_values_ok);
}
