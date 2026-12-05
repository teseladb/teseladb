//! The rule `vector_top_k` (026 FR-053): an order by a distance between an indexed column and a constant with a limit
//! searches the index; another similarity, an offset without a limit, the column on both sides, a condition on a field
//! that is not `filter` and `vector_index_scan` off keep the exact order.

use std::rc::Rc;

use teseladb_columns::array::{FixedSizeListArray, Float32Array};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};

use super::*;
use crate::common::config::ConfigOptions;
use crate::expr::logical_plan::builder::LogicalPlanBuilder;
use crate::expr::{
    ColumnarValue, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature,
    TableProviderFilterPushDown, TableSource, Volatility, col, lit,
};
use crate::optimizer::optimizer::{Optimizer, OptimizerContext};

/// A distance function of the node, as the rule sees it: only its name counts.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Distance {
    name: &'static str,
    signature: Signature,
}

impl ScalarUDFImpl for Distance {
    fn name(&self) -> &str {
        self.name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(DataType::Float64)
    }

    fn invoke_with_args(&self, _args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        Err(crate::common::SqlError::NotImplemented("only planned here".into()))
    }
}

fn call(name: &'static str, args: Vec<Expr>) -> Expr {
    let udf = ScalarUDF::new_from_impl(Distance {
        name,
        signature: Signature::any(2, Volatility::Immutable),
    });
    Expr::ScalarFunction(ScalarFunction::new_udf(Rc::new(udf), args))
}

fn l2(args: Vec<Expr>) -> Expr {
    call(VEC_L2_DISTANCE, args)
}

/// The query vector `[1, 2]`.
fn query() -> Expr {
    let values = Rc::new(Float32Array::from(vec![1.0_f32, 2.0]));
    let element = Rc::new(Field::new_list_field(DataType::Float32, true));
    let array = FixedSizeListArray::new(element, 2, values, None);
    lit(ScalarValue::try_from_array(&array, 0).expect("a vector"))
}

/// A table whose source describes its vector indexes, and lets its filters through to its scan as a collection does.
struct Indexed {
    schema: SchemaRef,
    indexes: Vec<VectorIndex>,
}

impl TableSource for Indexed {
    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.schema)
    }

    fn supports_filters_pushdown(
        &self,
        filters: &[&Expr],
    ) -> Result<Vec<TableProviderFilterPushDown>> {
        Ok(vec![TableProviderFilterPushDown::Inexact; filters.len()])
    }

    fn vector_indexes(&self) -> &[VectorIndex] {
        &self.indexes
    }
}

fn vector() -> DataType {
    DataType::FixedSizeList(Rc::new(Field::new_list_field(DataType::Float32, true)), 2)
}

fn index(name: &str, path: &str, similarity: VectorSimilarity) -> VectorIndex {
    VectorIndex {
        name: name.into(),
        path: path.into(),
        similarity,
        filters: vec!["category".into(), "year".into()],
        exact: false,
    }
}

/// `docs(id, emb, cos, dot, plain, category, year, price)`: `emb` with a euclidean index, `cos` with a cosine one, `dot`
/// with a dot product one, and `plain` without any.
fn docs() -> LogicalPlanBuilder {
    let schema = Schema::new(vec![
        Field::new("id", DataType::Int64, true),
        Field::new("emb", vector(), true),
        Field::new("cos", vector(), true),
        Field::new("dot", vector(), true),
        Field::new("plain", vector(), true),
        Field::new("category", DataType::Utf8, true),
        Field::new("year", DataType::Int64, true),
        Field::new("price", DataType::Int64, true),
    ]);
    let source = Indexed {
        schema: Rc::new(schema),
        indexes: vec![
            index("by_emb", "emb", VectorSimilarity::Euclidean),
            index("by_cos", "cos", VectorSimilarity::Cosine),
            index("by_dot", "dot", VectorSimilarity::DotProduct),
        ],
    };
    LogicalPlanBuilder::scan("docs", Rc::new(source), None).expect("a scan")
}

/// The plan of `plan` after the optimizer's rules, with `options`.
fn optimized_with(plan: LogicalPlan, options: ConfigOptions) -> String {
    let context = OptimizerContext::new_with_config_options(Rc::new(options));
    Optimizer::new()
        .optimize(plan, &context, |_, _| {})
        .expect("optimized")
        .display_indent()
        .to_string()
}

fn optimized(plan: LogicalPlan) -> String {
    optimized_with(plan, ConfigOptions::default())
}

fn top(builder: LogicalPlanBuilder, key: Expr, skip: usize, fetch: Option<usize>) -> LogicalPlan {
    builder
        .sort(vec![key.sort(true, false)])
        .and_then(|b| b.limit(skip, fetch))
        .and_then(|b| b.project(vec![col("id")]))
        .and_then(LogicalPlanBuilder::build)
        .expect("a plan")
}

fn searches(plan: &str) -> bool {
    plan.contains(VectorSearch::NAME)
}

#[test]
fn an_order_by_the_index_s_distance_with_a_limit_searches_the_index() {
    let plan = optimized(top(docs(), l2(vec![col("emb"), query()]), 0, Some(3)));
    assert!(
        plan.contains("VectorSearch: index=by_emb path=emb similarity=euclidean k=3 candidates=30"),
        "{plan}"
    );
    // The order and its limit stay over the search.
    assert!(plan.contains("Sort: ") && plan.contains("fetch=3"), "{plan}");
}

/// The SQL planner names an order's key by the text the user wrote: the key is an alias of the distance.
#[test]
fn a_key_named_by_an_alias_is_searched() {
    let key = l2(vec![col("emb"), query()]).alias("vec_l2_distance(emb, '[1, 2]')");
    let plan = optimized(top(docs(), key, 0, Some(3)));
    assert!(plan.contains("index=by_emb"), "{plan}");
}

#[test]
fn the_constant_may_come_first() {
    let plan = optimized(top(docs(), l2(vec![query(), col("emb")]), 0, Some(3)));
    assert!(plan.contains("index=by_emb"), "{plan}");
}

#[test]
fn each_similarity_is_searched_with_its_own_function() {
    let cosine =
        optimized(top(docs(), call(VEC_COSINE_DISTANCE, vec![col("cos"), query()]), 0, Some(2)));
    assert!(cosine.contains("index=by_cos path=cos similarity=cosine k=2"), "{cosine}");
    let dot = Expr::Negative(Box::new(call(VEC_INNER_PRODUCT, vec![col("dot"), query()])));
    let dot = optimized(top(docs(), dot, 0, Some(2)));
    assert!(dot.contains("index=by_dot path=dot similarity=dotProduct k=2"), "{dot}");
}

#[test]
fn another_similarity_than_the_index_s_keeps_the_exact_order() {
    let plan =
        optimized(top(docs(), call(VEC_COSINE_DISTANCE, vec![col("emb"), query()]), 0, Some(3)));
    assert!(!searches(&plan), "{plan}");
    // The inner product without its sign orders the farthest first.
    let plan =
        optimized(top(docs(), call(VEC_INNER_PRODUCT, vec![col("dot"), query()]), 0, Some(3)));
    assert!(!searches(&plan), "{plan}");
}

#[test]
fn an_offset_without_a_limit_keeps_the_exact_order_and_with_one_the_search_keeps_both() {
    let plan = optimized(top(docs(), l2(vec![col("emb"), query()]), 2, None));
    assert!(!searches(&plan), "{plan}");
    let plan = optimized(top(docs(), l2(vec![col("emb"), query()]), 2, Some(3)));
    assert!(
        plan.contains("index=by_emb path=emb similarity=euclidean k=5 candidates=50"),
        "{plan}"
    );
}

#[test]
fn the_column_on_both_sides_keeps_the_exact_order() {
    let plan = optimized(top(docs(), l2(vec![col("emb"), col("emb")]), 0, Some(3)));
    assert!(!searches(&plan), "{plan}");
    let plan = optimized(top(docs(), l2(vec![col("emb"), col("cos")]), 0, Some(3)));
    assert!(!searches(&plan), "{plan}");
}

#[test]
fn a_column_without_an_index_keeps_the_exact_order() {
    let plan = optimized(top(docs(), l2(vec![col("plain"), query()]), 0, Some(3)));
    assert!(!searches(&plan), "{plan}");
}

#[test]
fn conditions_on_filter_fields_are_the_prefilter() {
    let filtered = docs()
        .filter(col("category").eq(lit("books")).and(col("year").gt(lit(2020_i64))))
        .expect("a filter");
    let plan = optimized(top(filtered, l2(vec![col("emb"), query()]), 0, Some(4)));
    assert!(plan.contains("index=by_emb"), "{plan}");
    assert!(
        plan.contains("prefilter=[") && plan.contains("category") && plan.contains("year"),
        "{plan}"
    );
}

#[test]
fn a_condition_on_a_field_that_is_not_filter_keeps_the_exact_order() {
    let filtered = docs()
        .filter(col("category").eq(lit("books")).and(col("price").lt(lit(10_i64))))
        .expect("a filter");
    let plan = optimized(top(filtered, l2(vec![col("emb"), query()]), 0, Some(4)));
    assert!(!searches(&plan), "{plan}");
}

#[test]
fn vector_index_scan_off_keeps_the_exact_order() {
    let mut options = ConfigOptions::default();
    options.set("teseladb.optimizer.vector_index_scan", "false").expect("an option");
    let plan = optimized_with(top(docs(), l2(vec![col("emb"), query()]), 0, Some(3)), options);
    assert!(!searches(&plan), "{plan}");
}

#[test]
fn vector_candidates_sets_the_candidates_within_the_bounds_of_num_candidates() {
    for (wanted, k, candidates) in [("7", 3, 7), ("1", 3, 3), ("20000", 3, 10_000)] {
        let mut options = ConfigOptions::default();
        options.set("teseladb.optimizer.vector_candidates", wanted).expect("an option");
        let plan = optimized_with(top(docs(), l2(vec![col("emb"), query()]), 0, Some(k)), options);
        assert!(plan.contains(&format!("k={k} candidates={candidates} ")), "{wanted}: {plan}");
    }
}

#[test]
fn more_rows_than_the_most_candidates_keep_the_exact_order() {
    let plan = optimized(top(docs(), l2(vec![col("emb"), query()]), 0, Some(MAX_CANDIDATES + 1)));
    assert!(!searches(&plan), "{plan}");
}

#[test]
fn a_descending_order_or_nulls_first_keep_the_exact_order() {
    for (asc, nulls_first) in [(false, false), (true, true)] {
        let plan = docs()
            .sort(vec![l2(vec![col("emb"), query()]).sort(asc, nulls_first)])
            .and_then(|b| b.limit(0, Some(3)))
            .and_then(LogicalPlanBuilder::build)
            .expect("a plan");
        let plan = optimized(plan);
        assert!(!searches(&plan), "{asc} {nulls_first}: {plan}");
    }
}

#[test]
fn a_distance_named_by_an_alias_of_a_projection_below_is_searched() {
    let plan = docs()
        .project(vec![col("id"), l2(vec![col("emb"), query()]).alias("d")])
        .and_then(|b| b.sort(vec![col("d").sort(true, false)]))
        .and_then(|b| b.limit(0, Some(3)))
        .and_then(LogicalPlanBuilder::build)
        .expect("a plan");
    let plan = optimized(plan);
    assert!(plan.contains("index=by_emb"), "{plan}");
}

#[test]
fn an_aggregation_below_the_order_keeps_the_exact_order() {
    let plan = docs()
        .aggregate(vec![col("emb")], Vec::<Expr>::new())
        .and_then(|b| b.sort(vec![l2(vec![col("emb"), query()]).sort(true, false)]))
        .and_then(|b| b.limit(0, Some(3)))
        .and_then(LogicalPlanBuilder::build)
        .expect("a plan");
    let plan = optimized(plan);
    assert!(!searches(&plan), "{plan}");
}

#[test]
fn a_plan_without_an_order_with_a_limit_is_given_back_unchanged() {
    let plan = docs()
        .filter(col("price").gt(lit(3_i64)))
        .and_then(|b| b.sort(vec![l2(vec![col("emb"), query()]).sort(true, false)]))
        .and_then(LogicalPlanBuilder::build)
        .expect("a plan");
    let context = OptimizerContext::new();
    let result = VectorTopK::new().rewrite(plan.clone(), &context).expect("rewritten");
    assert!(!result.transformed);
    assert_eq!(result.data, plan);
}

#[test]
fn the_search_is_found_once_however_many_passes_the_optimizer_makes() {
    let plan = optimized(top(docs(), l2(vec![col("emb"), query()]), 0, Some(3)));
    assert_eq!(plan.matches(VectorSearch::NAME).count(), 1, "{plan}");
}

#[test]
fn the_candidates_of_an_order_are_ten_per_row_within_its_rows_and_the_most() {
    assert_eq!(candidates_for(3, 0), 30);
    assert_eq!(candidates_for(3, 5), 5);
    assert_eq!(candidates_for(3, 2), 3);
    assert_eq!(candidates_for(2_000, 0), MAX_CANDIDATES);
}
