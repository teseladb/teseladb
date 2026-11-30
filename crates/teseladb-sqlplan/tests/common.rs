//! The common types of the plan (025 FR-009): values, names, schemas, errors, trees and statistics.

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, AsArray, Int32Array};
use teseladb_columns::datatypes::{DataType, Field, Int32Type, Schema};
use teseladb_sqlplan::common::stats::Precision;
use teseladb_sqlplan::common::tree_node::{
    Transformed, TreeNode, TreeNodeIterator, TreeNodeRecursion,
};
use teseladb_sqlplan::common::{
    Column, DFSchema, JoinType, Result, ScalarValue, SqlError, TableReference,
};
use teseladb_sqlplan::{exec_err, internal_err, not_impl_err, plan_err, plan_error};

#[test]
fn a_value_knows_its_type_and_becomes_an_array() {
    let seven = ScalarValue::Int32(Some(7));
    assert_eq!(seven.data_type(), DataType::Int32);
    assert_eq!(
        (seven.to_string(), ScalarValue::Utf8(None).to_string()),
        ("7".to_string(), "NULL".to_string())
    );
    assert!(ScalarValue::Utf8(None).is_null() && !seven.is_null());
    let column = seven.to_array_of_size(3).expect("a number");
    assert_eq!(column.as_primitive::<Int32Type>().values(), &[7, 7, 7]);
    let numbers: ArrayRef = Rc::new(Int32Array::from(vec![Some(1), None]));
    assert_eq!(
        ScalarValue::try_from_array(&numbers, 0).expect("a place inside"),
        ScalarValue::Int32(Some(1))
    );
    assert_eq!(
        ScalarValue::try_from_array(&numbers, 1).expect("a place inside"),
        ScalarValue::Int32(None)
    );
    assert_eq!(
        ScalarValue::try_new_null(&DataType::Utf8).expect("a type with values"),
        ScalarValue::Utf8(None)
    );
}

#[test]
fn values_of_one_type_have_an_order_and_those_of_two_have_none() {
    let (one, two) = (ScalarValue::Int32(Some(1)), ScalarValue::Int32(Some(2)));
    assert!(one < two);
    assert_eq!(one.partial_cmp(&ScalarValue::Utf8(Some("1".into()))), None);
    assert_eq!(
        ScalarValue::from("a").partial_cmp(&ScalarValue::from("b")),
        Some(std::cmp::Ordering::Less)
    );
}

#[test]
fn values_are_added_cast_and_negated_and_an_overflow_is_an_error_when_checked() {
    let (one, two) = (ScalarValue::Int32(Some(1)), ScalarValue::Int32(Some(2)));
    assert_eq!(one.add(&two).expect("one type"), ScalarValue::Int32(Some(3)));
    assert_eq!(one.sub(&two).expect("one type"), ScalarValue::Int32(Some(-1)));
    assert_eq!(two.arithmetic_negate().expect("a number"), ScalarValue::Int32(Some(-2)));
    assert_eq!(two.cast_to(&DataType::Int64).expect("a wider number"), ScalarValue::Int64(Some(2)));
    assert_eq!(
        two.cast_to(&DataType::Utf8).expect("a number has a text"),
        ScalarValue::Utf8(Some("2".into()))
    );
    assert!(ScalarValue::Int32(Some(i32::MAX)).add_checked(&one).is_err());
    assert_eq!(
        ScalarValue::new_zero(&DataType::Float64).expect("a number"),
        ScalarValue::Float64(Some(0.0))
    );
}

#[test]
fn a_column_is_read_from_its_name_with_its_table() {
    let column = Column::from_qualified_name("t.a");
    assert_eq!(column.relation, Some(TableReference::bare("t")));
    assert_eq!((column.name.as_str(), column.flat_name()), ("a", "t.a".to_string()));
    assert_eq!(Column::from_name("a.b").flat_name(), "a.b", "a name given whole is not split");
    assert_eq!(Column::new(Some("T"), "A").quoted_flat_name(), "\"T\".\"A\"");
}

#[test]
fn a_name_keeps_its_case_with_quotes_or_without_them() {
    let column = Column::from_qualified_name("Orders.Name");
    assert_eq!(column.relation, Some(TableReference::bare("Orders")));
    assert_eq!(column.name, "Name");
    assert_ne!(column, Column::from_qualified_name("orders.name"));
    assert_eq!(Column::from_qualified_name("\"Orders\".\"Name\""), column);
    let table = TableReference::parse_str("Shop.Orders");
    assert_eq!((table.schema(), table.table()), (Some("Shop"), "Orders"));
    assert_ne!(table, TableReference::parse_str("shop.orders"));
    assert_eq!(TableReference::from("Orders"), TableReference::bare("Orders"));
}

#[test]
fn a_table_name_has_up_to_three_parts() {
    let full = TableReference::parse_str("c.s.t");
    assert_eq!((full.catalog(), full.schema(), full.table()), (Some("c"), Some("s"), "t"));
    assert_eq!(full, TableReference::full("c", "s", "t"));
    let bare = TableReference::bare("t");
    assert_eq!((bare.catalog(), bare.schema(), bare.table()), (None, None, "t"));
    assert!(bare.resolved_eq(&full) && !TableReference::partial("x", "t").resolved_eq(&full));
    let resolved = bare.resolve("c", "s");
    assert_eq!(
        (resolved.catalog.as_ref(), resolved.schema.as_ref(), resolved.table.as_ref()),
        ("c", "s", "t")
    );
    assert_eq!(TableReference::partial("S", "t").to_quoted_string(), "\"S\".t");
}

fn schema_of(table: &str, names: &[&str]) -> DFSchema {
    let fields: Vec<Field> =
        names.iter().map(|name| Field::new(*name, DataType::Int32, true)).collect();
    DFSchema::try_from_qualified_schema(table, &Schema::new(fields)).expect("names that differ")
}

#[test]
fn a_schema_finds_a_field_by_its_table_and_a_name_two_tables_have_is_ambiguous() {
    let joined =
        schema_of("t", &["a", "b"]).join(&schema_of("u", &["a"])).expect("tables that differ");
    assert_eq!(joined.field_names(), ["t.a", "t.b", "u.a"]);
    assert_eq!(joined.index_of_column(&Column::from_qualified_name("u.a")).expect("a field"), 2);
    assert_eq!(joined.field_with_unqualified_name("b").expect("one field").name(), "b");
    let ambiguous = joined.field_with_unqualified_name("a").expect_err("two tables have it");
    assert_eq!(ambiguous.to_string(), "Schema error: Ambiguous reference to unqualified field a");
    assert!(!joined.has_column(&Column::from_qualified_name("u.b")));
    let missing =
        joined.index_of_column(&Column::from_qualified_name("u.b")).expect_err("no such field");
    assert!(missing.to_string().starts_with("Schema error: No field named u.b."), "{missing}");
    assert!(schema_of("t", &["a"]).join(&schema_of("t", &["a"])).is_err(), "one table twice");
}

fn planned() -> Result<u8> {
    plan_err!("no {} named {}", "table", "t")
}

#[test]
fn an_error_says_which_step_failed_and_an_internal_one_names_no_product() {
    let error = planned().expect_err("an error");
    assert!(matches!(error, SqlError::Plan(_)));
    assert_eq!(error.to_string(), "Error during planning: no table named t");
    assert_eq!(plan_error!("x").to_string(), "Error during planning: x");
    let unsupported: Result<u8> = not_impl_err!("x");
    assert_eq!(
        unsupported.expect_err("an error").to_string(),
        "This feature is not implemented: x"
    );
    let failed: Result<u8> = exec_err!("x");
    assert_eq!(failed.expect_err("an error").to_string(), "Execution error: x");
    let broken: Result<u8> = internal_err!("x");
    let text = broken.expect_err("an error").to_string();
    assert_eq!(text, "Internal error: x.\nThis is a defect of the server, not of the statement.");
    let wrapped = SqlError::Plan("x".into()).context("while planning");
    assert_eq!(wrapped.to_string(), "while planning\ncaused by\nError during planning: x");
}

/// A tree of names, to walk and to rewrite.
#[derive(Debug, Clone, PartialEq)]
struct Node {
    name: String,
    children: Vec<Node>,
}

fn node(name: &str, children: Vec<Node>) -> Node {
    Node { name: name.to_string(), children }
}

impl TreeNode for Node {
    fn apply_children<'n, F: FnMut(&'n Self) -> Result<TreeNodeRecursion>>(
        &'n self,
        f: F,
    ) -> Result<TreeNodeRecursion> {
        self.children.iter().apply_until_stop(f)
    }

    fn map_children<F: FnMut(Self) -> Result<Transformed<Self>>>(
        self,
        f: F,
    ) -> Result<Transformed<Self>> {
        let name = self.name;
        self.children
            .into_iter()
            .map_until_stop_and_collect(f)?
            .map_data(|children| Ok(Node { name, children }))
    }
}

#[test]
fn a_tree_is_walked_from_the_top_and_can_be_left_early() {
    let tree = node("a", vec![node("b", vec![node("c", vec![])]), node("d", vec![])]);
    let mut seen = Vec::new();
    tree.apply(|n| {
        seen.push(n.name.as_str());
        Ok(TreeNodeRecursion::Continue)
    })
    .expect("no error");
    assert_eq!(seen, ["a", "b", "c", "d"]);
    let mut seen = Vec::new();
    tree.apply(|n| {
        seen.push(n.name.as_str());
        Ok(if n.name == "b" { TreeNodeRecursion::Jump } else { TreeNodeRecursion::Continue })
    })
    .expect("no error");
    assert_eq!(seen, ["a", "b", "d"], "a jump leaves the children of a node out");
    let mut seen = Vec::new();
    let end = tree.apply(|n| {
        seen.push(n.name.as_str());
        Ok(if n.name == "b" { TreeNodeRecursion::Stop } else { TreeNodeRecursion::Continue })
    });
    assert_eq!((seen, end.expect("no error")), (vec!["a", "b"], TreeNodeRecursion::Stop));
    assert!(tree.exists(|n| Ok(n.name == "c")).expect("no error"));
    assert!(!tree.exists(|n| Ok(n.name == "z")).expect("no error"));
}

#[test]
fn a_tree_is_rewritten_and_says_whether_anything_changed() {
    let tree = node("a", vec![node("b", vec![node("c", vec![])]), node("d", vec![])]);
    let upper = |n: Node| {
        Ok(if n.name == "c" { Transformed::yes(node("C", n.children)) } else { Transformed::no(n) })
    };
    let changed = tree.clone().transform_up(upper).expect("no error");
    assert!(changed.transformed);
    assert_eq!(
        changed.data,
        node("a", vec![node("b", vec![node("C", vec![])]), node("d", vec![])])
    );
    let same = tree.clone().transform_down(|n| Ok(Transformed::no(n))).expect("no error");
    assert!(!same.transformed);
    assert_eq!(same.data, tree);
    let failed = tree
        .transform_down(|n| if n.name == "d" { plan_err!("no d") } else { Ok(Transformed::no(n)) });
    assert_eq!(failed.expect_err("an error").to_string(), "Error during planning: no d");
}

#[test]
fn a_statistic_keeps_how_sure_it_is() {
    let (exact, about, unknown) =
        (Precision::Exact(3_usize), Precision::Inexact(2_usize), Precision::<usize>::Absent);
    assert_eq!(exact.add(&exact), Precision::Exact(6));
    assert_eq!(exact.add(&about), Precision::Inexact(5));
    assert_eq!(exact.add(&unknown), Precision::Absent);
    assert_eq!(exact.multiply(&about), Precision::Inexact(6));
    assert_eq!(
        (exact.max(&about), exact.min(&about)),
        (Precision::Inexact(3), Precision::Inexact(2))
    );
    assert_eq!(exact.to_inexact(), Precision::Inexact(3));
    assert_eq!((exact.get_value(), unknown.get_value()), (Some(&3), None));
    assert_eq!(
        (exact.is_exact(), about.is_exact(), unknown.is_exact()),
        (Some(true), Some(false), None)
    );
}

#[test]
fn a_join_is_named_and_turned_around() {
    assert_eq!(JoinType::Left.swap(), JoinType::Right);
    assert_eq!(JoinType::LeftSemi.swap(), JoinType::RightSemi);
    assert_eq!(JoinType::Inner.swap(), JoinType::Inner);
    assert_eq!(
        (JoinType::Full.to_string(), JoinType::LeftAnti.to_string()),
        ("Full".to_string(), "LeftAnti".to_string())
    );
}

#[test]
fn the_maps_of_the_plan_hash_with_the_seed_of_their_thread() {
    use std::hash::BuildHasher;
    use teseladb_columns::hash_table::set_thread_seed;
    use teseladb_sqlplan::common::{DefaultHashBuilder, HashMap, HashSet};

    // On a thread of its own: the seed belongs to the thread, and the other tests keep theirs.
    std::thread::spawn(|| {
        let before = DefaultHashBuilder::default();
        let mut names: HashMap<String, usize> = HashMap::default();
        names.insert("a".to_string(), 1);
        set_thread_seed(77);
        let after = DefaultHashBuilder::default();
        assert_ne!(before.hash_one("a"), after.hash_one("a"), "a new map takes the new seed");
        assert_eq!(after.hash_one("a"), DefaultHashBuilder::default().hash_one("a"));
        names.insert("b".to_string(), 2);
        assert_eq!((names.get("a"), names.get("b"), names.get("c")), (Some(&1), Some(&2), None));
        let seen: HashSet<u64> = (0..100).chain(0..100).collect();
        assert_eq!(seen.len(), 100);
    })
    .join()
    .expect("the thread of the test ends");
}

#[test]
fn a_text_hashes_in_a_column_by_its_bytes_whatever_kind_of_column_holds_it() {
    use teseladb_columns::array::{BinaryArray, LargeStringArray, StringArray};
    use teseladb_sqlplan::common::HashSet;
    use teseladb_sqlplan::common::hash_utils::{RandomState, create_hashes};

    let state = RandomState::with_seed(7);
    let words = [
        "",
        "a",
        "ab",
        "b",
        "tesela",
        "columna",
        "partición-49999",
        "a text of more than sixteen bytes, and of more than thirty-two",
    ];
    let hashes_of = |column: ArrayRef, state: &RandomState| {
        let mut hashes = vec![0; words.len()];
        create_hashes([&column], state, &mut hashes).expect("a column with a hash");
        hashes
    };
    let texts = hashes_of(Rc::new(StringArray::from(words.to_vec())), &state);
    assert_eq!(
        texts.iter().collect::<HashSet<_>>().len(),
        words.len(),
        "texts that differ have their own hash"
    );
    assert_eq!(texts, hashes_of(Rc::new(LargeStringArray::from(words.to_vec())), &state));
    let runs: Vec<&[u8]> = words.iter().map(|word| word.as_bytes()).collect();
    assert_eq!(
        texts,
        hashes_of(Rc::new(BinaryArray::from(runs)), &state),
        "a text and its bytes hash alike"
    );
    assert_ne!(
        texts,
        hashes_of(Rc::new(StringArray::from(words.to_vec())), &RandomState::with_seed(8))
    );
}
