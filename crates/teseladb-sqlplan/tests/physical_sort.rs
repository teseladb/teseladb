//! The orderings of the physical plan (025 T043): a sort expression, a requirement and the lists of them, over
//! the node's physical expressions. What is checked is what the original's types say of themselves.

use std::rc::Rc;

use teseladb_columns::array::{Int64Array, RecordBatch};
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_columns::schema::SortOptions;
use teseladb_sqlexec::physical_expr::expressions::{col, lit};
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::physical_common::physical_expr::{
    PhysicalExpr, format_physical_expr_list, is_volatile, snapshot_generation,
    snapshot_physical_expr, with_new_children_if_necessary,
};
use teseladb_sqlplan::physical_common::sort_expr::{
    LexOrdering, LexRequirement, OrderingRequirements, PhysicalSortExpr, PhysicalSortRequirement,
    format_physical_sort_requirement_list, is_reversed_sort_options, options_compatible,
};

fn schema() -> Schema {
    Schema::new(vec![
        Field::new("a", DataType::Int64, false),
        Field::new("b", DataType::Int64, true),
    ])
}

fn column(name: &str) -> Rc<dyn PhysicalExpr> {
    col(name, &schema()).expect("a column")
}

const ASC: SortOptions = SortOptions { descending: false, nulls_first: false };
const DESC: SortOptions = SortOptions { descending: true, nulls_first: true };

#[test]
fn sorts_of_one_expression_in_other_directions_differ_and_an_empty_list_prints_as_brackets() {
    assert_ne!(PhysicalSortExpr::new(column("a"), ASC), PhysicalSortExpr::new(column("a"), DESC));
    assert_ne!(
        PhysicalSortRequirement::new(column("a"), Some(ASC)),
        PhysicalSortRequirement::new(column("a"), Some(DESC))
    );
    assert_eq!(format_physical_sort_requirement_list(&[]).to_string(), "[]");
}

#[test]
fn a_sort_expression_turns_and_says_what_it_satisfies() {
    let a = PhysicalSortExpr::new(column("a"), ASC);
    assert_eq!(a.to_string(), "a@0 ASC NULLS LAST");
    let reversed = a.reverse();
    assert_eq!(reversed.options, SortOptions { descending: true, nulls_first: true });
    assert_eq!(reversed.clone().asc().nulls_last(), a);
    assert_eq!(a.clone().desc().nulls_first(), reversed);
    assert_eq!(PhysicalSortExpr::new_default(column("a")).options, SortOptions::default());

    let schema = schema();
    // `a` takes no nulls: any place of the nulls satisfies a requirement on it.
    let requirement =
        PhysicalSortRequirement::new(column("a"), Some(SortOptions { nulls_first: true, ..ASC }));
    assert!(a.satisfy(&requirement, &schema));
    assert!(a.satisfy(&PhysicalSortRequirement::new(column("a"), None), &schema));
    assert!(!a.satisfy(&PhysicalSortRequirement::new(column("b"), Some(ASC)), &schema));
    let b = PhysicalSortExpr::new(column("b"), ASC);
    assert!(!b.satisfy_expr(
        &PhysicalSortExpr::new(column("b"), SortOptions { nulls_first: true, ..ASC }),
        &schema
    ));
    assert!(b.satisfy_expr(&b, &schema));

    let batch = RecordBatch::try_new(
        Rc::new(schema),
        vec![Rc::new(Int64Array::from(vec![3, 1])), Rc::new(Int64Array::from(vec![Some(1), None]))],
    )
    .expect("a batch");
    let sorted = a.evaluate_to_sort_column(&batch).expect("a column to sort");
    assert_eq!(sorted.values.len(), 2);
    assert_eq!(sorted.options, Some(ASC));
}

#[test]
fn options_are_compatible_and_reversed_as_the_original_says() {
    assert!(options_compatible(&ASC, &ASC, true));
    assert!(options_compatible(&ASC, &SortOptions { nulls_first: true, ..ASC }, false));
    assert!(!options_compatible(&ASC, &SortOptions { nulls_first: true, ..ASC }, true));
    assert!(!options_compatible(&ASC, &DESC, false));
    assert!(is_reversed_sort_options(&ASC, &DESC));
    assert!(!is_reversed_sort_options(&ASC, &ASC));
}

#[test]
fn a_requirement_converts_and_compares() {
    let strict = PhysicalSortRequirement::new(column("a"), Some(ASC));
    let loose = PhysicalSortRequirement::new(column("a"), None);
    assert!(strict.compatible(&loose));
    assert!(!loose.compatible(&strict));
    assert_eq!(strict.to_string(), "a@0 ASC NULLS LAST");
    // A requirement without options says so ("not applicable").
    assert_eq!(loose.to_string(), "a@0 NA");
    let expr: PhysicalSortExpr = strict.clone().into();
    let back: PhysicalSortRequirement = expr.into();
    assert_eq!(back, strict);
    let defaulted: PhysicalSortExpr = loose.into();
    // Without options a requirement becomes ASC NULLS LAST.
    assert_eq!(defaulted.options, ASC);
    let list = format_physical_sort_requirement_list(&[strict.clone(), back]).to_string();
    assert!(list.starts_with('[') && list.contains("a@0"), "{list}");
}

#[test]
fn a_lexical_ordering_holds_distinct_expressions() {
    assert!(LexOrdering::new(Vec::new()).is_none());
    let a = PhysicalSortExpr::new(column("a"), ASC);
    let b = PhysicalSortExpr::new(column("b"), DESC);
    let mut ordering = LexOrdering::new([a.clone(), a.clone(), b.clone()]).expect("an ordering");
    // A second sort on the same expression adds nothing.
    assert_eq!(ordering.len(), 2);
    ordering.push(a.clone());
    ordering.extend([b.clone()]);
    assert_eq!(ordering.len(), 2);
    assert_eq!(ordering.first(), &a);
    assert!(ordering.capacity() >= 2);
    assert_eq!(ordering.get_sort_options(column("b").as_ref()), Some(DESC));
    assert_eq!(ordering.get_sort_options(lit(ScalarValue::Int64(Some(1))).as_ref()), None);
    let reversed = LexOrdering::new([a.reverse(), b.reverse()]).expect("reversed");
    assert!(ordering.is_reverse(&reversed));
    assert!(!ordering.is_reverse(&ordering.clone()));
    assert_eq!(ordering.to_string(), "a@0 ASC NULLS LAST, b@1 DESC");
    assert!(ordering.partial_cmp(&ordering.clone()).is_some());
    let mut shorter = ordering.clone();
    assert!(!shorter.truncate(5));
    assert!(shorter.truncate(1));
    assert_eq!(shorter.len(), 1);
    assert_ne!(shorter, ordering);
    assert!(shorter.partial_cmp(&ordering).is_some());
    let from_array = LexOrdering::from([a.clone()]);
    assert_eq!(from_array.len(), 1);
    let exprs: Vec<PhysicalSortExpr> = ordering.clone().into();
    assert_eq!(exprs.len(), 2);
    assert_eq!((&ordering).into_iter().count(), 2);
    assert_eq!(ordering.clone().into_iter().count(), 2);

    let requirement: LexRequirement = ordering.clone().into();
    assert_eq!(requirement.first().expr.to_string(), "a@0");
    let again: LexOrdering = requirement.clone().into();
    assert_eq!(again, ordering);
    assert!(LexRequirement::new(Vec::new()).is_none());
    let one = LexRequirement::from([PhysicalSortRequirement::new(column("a"), None)]);
    assert_eq!((&one).into_iter().count(), 1);
    let reqs: Vec<PhysicalSortRequirement> = one.clone().into();
    assert_eq!(reqs.len(), 1);
    assert_eq!(one.clone().into_iter().count(), 1);

    let mut alternatives = OrderingRequirements::new(requirement.clone());
    alternatives.add_alternative(one.clone());
    assert_eq!(alternatives.first(), &requirement);
    let (all, soft) = alternatives.clone().into_alternatives();
    assert_eq!((all.len(), soft), (2, false));
    assert_eq!(alternatives.into_single(), requirement);
    let soft = OrderingRequirements::new_soft(one.clone());
    assert!(soft.into_alternatives().1);
    // One alternative each: the ordering as a requirement.
    let from_ordering: OrderingRequirements = ordering.into();
    assert_eq!(from_ordering.first().len(), 2);
    let from_requirement: OrderingRequirements = one.into();
    assert_eq!(from_requirement.first().len(), 1);
    assert!(OrderingRequirements::new_alternatives(Vec::<LexRequirement>::new(), false).is_none());
}

#[test]
fn a_physical_expression_lists_snapshots_and_rebuilds() {
    let a = column("a");
    let one = lit(ScalarValue::Int64(Some(1)));
    assert_eq!(format_physical_expr_list([Rc::clone(&a), Rc::clone(&one)]).to_string(), "[a@0, 1]");
    assert!(!is_volatile(&a));
    assert_eq!(snapshot_generation(&a), 0);
    let snapshot = snapshot_physical_expr(Rc::clone(&a)).expect("a snapshot");
    assert_eq!(snapshot.to_string(), "a@0");
    let same = with_new_children_if_necessary(Rc::clone(&a), Vec::new()).expect("no children");
    assert!(Rc::ptr_eq(&same, &a) || same.to_string() == a.to_string());
    let sort = PhysicalSortExpr::new(a, ASC);
    let mut sql = String::new();
    std::fmt::Write::write_fmt(&mut sql, format_args!("{}", SqlText(&sort))).expect("text");
    assert_eq!(sql, "a ASC NULLS LAST");
}

#[test]
fn sort_expressions_of_other_columns_differ_and_hash_apart() {
    use std::collections::HashSet;
    let (a, b) = (PhysicalSortExpr::new(column("a"), ASC), PhysicalSortExpr::new(column("b"), ASC));
    assert_ne!(a, b);
    assert!(!a.satisfy_expr(&b, &schema()));
    let set: HashSet<_> = [a.clone(), a.clone(), b.clone()].into_iter().collect();
    assert_eq!(set.len(), 2);
    let ra = PhysicalSortRequirement::new(column("a"), Some(ASC));
    let rb = PhysicalSortRequirement::new(column("b"), Some(ASC));
    assert_ne!(ra, rb);
    assert!(!ra.compatible(&rb));

    // A literal sorts as a column of its value on every row.
    let batch = RecordBatch::try_new(
        Rc::new(schema()),
        vec![Rc::new(Int64Array::from(vec![1, 2])), Rc::new(Int64Array::from(vec![3, 4]))],
    )
    .expect("a batch");
    let constant = PhysicalSortExpr::new(lit(ScalarValue::Int64(Some(7))), ASC);
    assert_eq!(constant.evaluate_to_sort_column(&batch).expect("a column").values.len(), 2);

    let ordering = LexOrdering::new([a.clone(), b.clone()]).expect("two keys");
    let mut kept = ordering.clone();
    assert!(!kept.truncate(2) && !kept.truncate(0));
    let longer =
        LexOrdering::new([a.reverse(), b.reverse(), PhysicalSortExpr::new(lit(1i64), ASC)])
            .expect("three keys");
    assert!(!ordering.is_reverse(&longer));
    let other_keys = LexOrdering::new([b.reverse()]).expect("one key");
    assert!(!ordering.is_reverse(&other_keys));

    let requirement = LexRequirement::new([ra.clone()]).expect("a requirement");
    assert!(OrderingRequirements::new_alternatives(Vec::new(), true).is_none());
    let mut soft =
        OrderingRequirements::new_alternatives([requirement.clone()], true).expect("one");
    assert_eq!(soft.len(), 1);
    soft[0] = LexRequirement::new([rb]).expect("another");
    assert_ne!(soft.first(), &requirement);
}

/// The SQL text of a sort expression.
struct SqlText<'a>(&'a PhysicalSortExpr);

impl std::fmt::Display for SqlText<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt_sql(f)
    }
}
