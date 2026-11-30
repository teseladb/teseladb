// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! This module provides logic for displaying LogicalPlans in various styles

use std::collections::HashMap;
use std::fmt;

use crate::expr::{
    Aggregate, AsOfJoin, Distinct, DistinctOn, DmlStatement, Expr, Filter, Join, Limit,
    LogicalPlan, MaterializedCte, MaterializedCtePlan, MaterializedCteScan, Partitioning,
    Projection, RecursiveQuery, Repartition, Show, ShowKind, Sort, Subquery, SubqueryAlias,
    TableProviderFilterPushDown, TableScan, Unnest, Values, Window, WriteOp,
};
use crate::expr_vec_fmt;

use crate::common::Column;
use crate::common::display::GraphvizBuilder;
use crate::common::error::_internal_error as internal_error;
use crate::common::tree_node::{TreeNodeRecursion, TreeNodeVisitor};
use crate::expr::dml::CopyTo;
use crate::expr::logical_plan::information_schema::ColumnsDetail;
use teseladb_columns::datatypes::Schema;
use teseladb_json::{Object, Value};

/// Formats plans with a single line per node. For example:
///
/// Projection: id
///    Filter: state Eq Utf8(\"CO\")\
///       CsvScan: employee.csv projection=Some([0, 3])";
pub struct IndentVisitor<'a, 'b> {
    f: &'a mut fmt::Formatter<'b>,
    /// If true, includes summarized schema information
    with_schema: bool,
    /// The current indent
    indent: usize,
}

impl<'a, 'b> IndentVisitor<'a, 'b> {
    /// Create a visitor that will write a formatted LogicalPlan to f. If `with_schema` is
    /// true, includes schema information on each line.
    pub fn new(f: &'a mut fmt::Formatter<'b>, with_schema: bool) -> Self {
        Self { f, with_schema, indent: 0 }
    }
}

impl<'n> TreeNodeVisitor<'n> for IndentVisitor<'_, '_> {
    type Node = LogicalPlan;

    fn f_down(&mut self, plan: &'n LogicalPlan) -> crate::common::Result<TreeNodeRecursion> {
        if self.indent > 0 {
            writeln!(self.f)?;
        }
        write!(self.f, "{:indent$}", "", indent = self.indent * 2)?;
        write!(self.f, "{}", plan.display())?;
        if self.with_schema {
            write!(self.f, " {}", display_schema(plan.schema().as_arrow()))?;
        }

        self.indent += 1;
        Ok(TreeNodeRecursion::Continue)
    }

    fn f_up(&mut self, _plan: &'n LogicalPlan) -> crate::common::Result<TreeNodeRecursion> {
        self.indent -= 1;
        Ok(TreeNodeRecursion::Continue)
    }
}

/// Print the schema in a compact representation to `buf`
///
/// For example: `foo:Utf8` if `foo` can not be null, and
/// `foo:Utf8;N` if `foo` is nullable.
///
/// ```
/// use teseladb_columns::datatypes::{DataType, Field, Schema};
/// # use teseladb_sqlplan::expr::logical_plan::display_schema;
/// let schema = Schema::new(vec![
///     Field::new("id", DataType::Int32, false),
///     Field::new("first_name", DataType::Utf8, true),
/// ]);
///
/// assert_eq!(
///     "[id:Int32, first_name:Utf8;N]",
///     format!("{}", display_schema(&schema))
/// );
/// ```
pub fn display_schema(schema: &Schema) -> impl fmt::Display + '_ {
    struct Wrapper<'a>(&'a Schema);

    impl fmt::Display for Wrapper<'_> {
        fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
            write!(f, "[")?;
            for (idx, field) in self.0.fields().iter().enumerate() {
                if idx > 0 {
                    write!(f, ", ")?;
                }
                let nullable_str = if field.is_nullable() { ";N" } else { "" };
                write!(f, "{}:{}{}", field.name(), field.data_type(), nullable_str)?;
            }
            write!(f, "]")
        }
    }
    Wrapper(schema)
}

/// Formats plans for graphical display using the `DOT` language. This
/// format can be visualized using software from
/// [`graphviz`](https://graphviz.org/)
pub struct GraphvizVisitor<'a, 'b> {
    f: &'a mut fmt::Formatter<'b>,
    graphviz_builder: GraphvizBuilder,
    /// If true, includes summarized schema information
    with_schema: bool,

    /// Holds the ids (as generated from `graphviz_builder` of all
    /// parent nodes
    parent_ids: Vec<usize>,
}

impl<'a, 'b> GraphvizVisitor<'a, 'b> {
    /// A visitor that writes the graph to a formatter.
    pub fn new(f: &'a mut fmt::Formatter<'b>) -> Self {
        Self {
            f,
            graphviz_builder: GraphvizBuilder::default(),
            with_schema: false,
            parent_ids: Vec::new(),
        }
    }

    /// Sets a flag which controls if the output schema is displayed
    pub fn set_with_schema(&mut self, with_schema: bool) {
        self.with_schema = with_schema;
    }

    /// Opens the part of the graph of one plan, under a label.
    pub fn pre_visit_plan(&mut self, label: &str) -> fmt::Result {
        self.graphviz_builder.start_cluster(self.f, label)
    }

    /// Closes the part of the graph of one plan.
    pub fn post_visit_plan(&mut self) -> fmt::Result {
        self.graphviz_builder.end_cluster(self.f)
    }

    /// Opens the graph.
    pub fn start_graph(&mut self) -> fmt::Result {
        self.graphviz_builder.start_graph(self.f)
    }

    /// Closes the graph.
    pub fn end_graph(&mut self) -> fmt::Result {
        self.graphviz_builder.end_graph(self.f)
    }
}

impl<'n> TreeNodeVisitor<'n> for GraphvizVisitor<'_, '_> {
    type Node = LogicalPlan;

    fn f_down(&mut self, plan: &'n LogicalPlan) -> crate::common::Result<TreeNodeRecursion> {
        let id = self.graphviz_builder.next_id();

        // Create a new graph node for `plan` such as
        // id [label="foo"]
        let label = if self.with_schema {
            format!(r"{}\nSchema: {}", plan.display(), display_schema(plan.schema().as_arrow()))
        } else {
            format!("{}", plan.display())
        };

        self.graphviz_builder
            .add_node(self.f, id, &label, None)
            .map_err(|_e| internal_error!("Fail to format"))?;

        // Create an edge to our parent node, if any
        //  parent_id -> id
        if let Some(parent_id) = self.parent_ids.last() {
            self.graphviz_builder
                .add_edge(self.f, *parent_id, id)
                .map_err(|_e| internal_error!("Fail to format"))?;
        }

        self.parent_ids.push(id);
        Ok(TreeNodeRecursion::Continue)
    }

    fn f_up(&mut self, _plan: &LogicalPlan) -> crate::common::Result<TreeNodeRecursion> {
        // always be non-empty as pre_visit always pushes
        // So it should always be Ok(true)
        let res = self.parent_ids.pop();
        res.ok_or(internal_error!("Fail to format")).map(|_| TreeNodeRecursion::Continue)
    }
}

/// Builds a [`PgJsonFields`] from `"key": value` pairs, keeping their order.
macro_rules! pg_fields {
    ($($key:literal : $value:expr),* $(,)?) => {
        PgJsonFields(vec![$(($key, PgValue::pg_value($value))),*])
    };
}

/// What a field of a `pgjson` node is given as: a text, a flag, a count or a list of texts, owned or borrowed.
trait PgValue {
    fn pg_value(self) -> Value;
}

impl PgValue for Value {
    fn pg_value(self) -> Value {
        self
    }
}

impl PgValue for bool {
    fn pg_value(self) -> Value {
        Value::Bool(self)
    }
}

impl PgValue for usize {
    fn pg_value(self) -> Value {
        Value::from(self as u64)
    }
}

impl PgValue for &str {
    fn pg_value(self) -> Value {
        Value::from(self)
    }
}

impl PgValue for String {
    fn pg_value(self) -> Value {
        Value::String(self)
    }
}

impl PgValue for Vec<String> {
    fn pg_value(self) -> Value {
        Value::Array(self.into_iter().map(Value::String).collect())
    }
}

impl<T: PgValue + Clone> PgValue for &T {
    fn pg_value(self) -> Value {
        self.clone().pg_value()
    }
}

/// Node-specific fields of a `pgjson` node, serialized as a JSON object whose
/// keys keep their insertion order.
struct PgJsonFields(Vec<(&'static str, Value)>);

impl PgJsonFields {
    fn push(&mut self, key: &'static str, value: impl Into<Value>) {
        self.0.push((key, value.into()));
    }
}

/// One node of the `pgjson` output: the node-specific fields, then
/// `"Plans"`, then `"Output"` (if the schema is shown).
struct PgJsonNode {
    fields: PgJsonFields,
    plans: Vec<PgJsonNode>,
    output: Option<Vec<String>>,
}

impl PgJsonNode {
    /// The node as a JSON object: its own fields, then `"Plans"`, then `"Output"` when the schema is shown.
    fn into_value(self) -> Value {
        let mut object = Object::new();
        for (key, value) in self.fields.0 {
            object.insert(key, value);
        }
        object.insert(
            "Plans",
            Value::Array(self.plans.into_iter().map(PgJsonNode::into_value).collect()),
        );
        if let Some(output) = self.output {
            object.insert("Output", Value::Array(output.into_iter().map(Value::from).collect()));
        }
        Value::Object(object)
    }
}

/// There are already many existing visualizer for this format, for example
/// [dalibo](https://explain.dalibo.com/). Unfortunately, there is no formal spec for this format,
/// but it is widely community.
///
/// Here is an example of the format:
///
/// ```json
/// [
///     {
///         "Plan": {
///             "Node Type": "Sort",
///             "Output": [
///                 "question_1.id",
///                 "question_1.title",
///                 "question_1.text",
///                 "question_1.file",
///                 "question_1.type",
///                 "question_1.source",
///                 "question_1.exam_id"
///             ],
///             "Sort Key": [
///                 "question_1.id"
///             ],
///             "Plans": [
///                 {
///                     "Node Type": "Seq Scan",
///                     "Parent Relationship": "Left",
///                     "Relation Name": "question",
///                     "Schema": "public",
///                     "Alias": "question_1",
///                     "Output": [
///                        "question_1.id",
///                         "question_1.title",
///                        "question_1.text",
///                         "question_1.file",
///                         "question_1.type",
///                         "question_1.source",
///                         "question_1.exam_id"
///                     ],
///                     "Filter": "(question_1.exam_id = 1)"
///                 }
///             ]
///         }
///     }
/// ]
/// ```
pub struct PgJsonVisitor<'a, 'b> {
    f: &'a mut fmt::Formatter<'b>,

    /// A mapping from plan node id to the plan node json representation.
    objects: HashMap<u32, PgJsonNode>,

    next_id: u32,

    /// If true, includes summarized schema information
    with_schema: bool,

    /// Holds the ids (as generated from `graphviz_builder` of all
    /// parent nodes
    parent_ids: Vec<u32>,
}

impl<'a, 'b> PgJsonVisitor<'a, 'b> {
    /// A visitor that writes the plan as JSON to a formatter.
    pub fn new(f: &'a mut fmt::Formatter<'b>) -> Self {
        Self { f, objects: HashMap::new(), next_id: 0, with_schema: false, parent_ids: Vec::new() }
    }

    /// Sets a flag which controls if the output schema is displayed
    pub fn with_schema(&mut self, with_schema: bool) {
        self.with_schema = with_schema;
    }

    /// Converts a logical plan node to a json object.
    fn to_json_value(node: &LogicalPlan) -> PgJsonFields {
        match node {
            LogicalPlan::EmptyRelation(_) => {
                pg_fields!(
                    "Node Type": "EmptyRelation",
                )
            }
            LogicalPlan::RecursiveQuery(RecursiveQuery { is_distinct, .. }) => {
                pg_fields!(
                    "Node Type": "RecursiveQuery",
                    "Is Distinct": is_distinct,
                )
            }
            LogicalPlan::Values(Values { values, .. }) => {
                let str_values = values
                    .iter()
                    // limit to only 5 values to avoid horrible display
                    .take(5)
                    .map(|row| {
                        let item =
                            row.iter().map(|expr| expr.to_string()).collect::<Vec<_>>().join(", ");
                        format!("({item})")
                    })
                    .collect::<Vec<_>>()
                    .join(", ");

                let eclipse = if values.len() > 5 { "..." } else { "" };

                let values_str = format!("{str_values}{eclipse}");
                pg_fields!(
                    "Node Type": "Values",
                    "Values": values_str
                )
            }
            LogicalPlan::TableScan(TableScan {
                source, table_name, filters, fetch, skip, ..
            }) => {
                let mut object = pg_fields!(
                    "Node Type": "TableScan",
                    "Relation Name": table_name.table(),
                );

                if let Some(s) = table_name.schema() {
                    object.push("Schema", Value::String(s.to_string()));
                }

                if let Some(c) = table_name.catalog() {
                    object.push("Catalog", Value::String(c.to_string()));
                }

                if !filters.is_empty() {
                    let mut full_filter = vec![];
                    let mut partial_filter = vec![];
                    let mut unsupported_filters = vec![];
                    let filters: Vec<&Expr> = filters.iter().collect();

                    if let Ok(results) = source.supports_filters_pushdown(&filters) {
                        filters.iter().zip(results.iter()).for_each(|(x, res)| match res {
                            TableProviderFilterPushDown::Exact => full_filter.push(x),
                            TableProviderFilterPushDown::Inexact => partial_filter.push(x),
                            TableProviderFilterPushDown::Unsupported => unsupported_filters.push(x),
                        });
                    }

                    if !full_filter.is_empty() {
                        object.push("Full Filters", Value::String(expr_vec_fmt!(full_filter)));
                    }
                    if !partial_filter.is_empty() {
                        object
                            .push("Partial Filters", Value::String(expr_vec_fmt!(partial_filter)));
                    }
                    if !unsupported_filters.is_empty() {
                        object.push(
                            "Unsupported Filters",
                            Value::String(expr_vec_fmt!(unsupported_filters)),
                        );
                    }
                }

                if let Some(f) = fetch {
                    object.push("Fetch", Value::from(*f as u64));
                }

                if let Some(s) = skip {
                    object.push("Skip", Value::from(*s as u64));
                }

                object
            }
            LogicalPlan::Projection(Projection { expr, .. }) => {
                pg_fields!(
                    "Node Type": "Projection",
                    "Expressions": expr.iter().map(|e| e.to_string()).collect::<Vec<_>>()
                )
            }
            LogicalPlan::Dml(DmlStatement { table_name, op, .. }) => {
                let mut object = pg_fields!(
                    "Node Type": "Dml",
                    "Operation": op.name(),
                    "Table Name": table_name.table()
                );
                if let WriteOp::MergeInto(merge_op) = op {
                    object.push("On", Value::String(merge_op.on.to_string()));
                    object.push(
                        "Clauses",
                        Value::Array(
                            merge_op
                                .clauses
                                .iter()
                                .map(|clause| Value::String(clause.to_string()))
                                .collect(),
                        ),
                    );
                }
                object
            }
            LogicalPlan::Copy(CopyTo {
                input: _,
                output_url,
                file_type,
                partition_by: _,
                options,
                output_schema: _,
            }) => {
                let op_str =
                    options.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ");
                pg_fields!(
                    "Node Type": "CopyTo",
                    "Output URL": output_url,
                    "File Type": file_type.get_ext(),
                    "Options": op_str
                )
            }
            LogicalPlan::Ddl(ddl) => {
                pg_fields!(
                    "Node Type": "Ddl",
                    "Operation": format!("{}", ddl.display())
                )
            }
            LogicalPlan::Filter(Filter { predicate: expr, .. }) => {
                pg_fields!(
                    "Node Type": "Filter",
                    "Condition": format!("{}", expr)
                )
            }
            LogicalPlan::Window(Window { window_expr, .. }) => {
                pg_fields!(
                    "Node Type": "WindowAggr",
                    "Expressions": expr_vec_fmt!(window_expr)
                )
            }
            LogicalPlan::Aggregate(Aggregate { group_expr, aggr_expr, .. }) => {
                pg_fields!(
                    "Node Type": "Aggregate",
                    "Group By": expr_vec_fmt!(group_expr),
                    "Aggregates": expr_vec_fmt!(aggr_expr)
                )
            }
            LogicalPlan::Sort(Sort { expr, fetch, .. }) => {
                let mut object = pg_fields!(
                    "Node Type": "Sort",
                    "Sort Key": expr_vec_fmt!(expr),
                );

                if let Some(fetch) = fetch {
                    object.push("Fetch", Value::from(*fetch as u64));
                }

                object
            }
            LogicalPlan::Join(Join { on: keys, filter, join_constraint, join_type, .. }) => {
                let join_expr: Vec<String> =
                    keys.iter().map(|(l, r)| format!("{l} = {r}")).collect();
                let filter_expr = filter
                    .as_ref()
                    .map(|expr| format!(" Filter: {expr}"))
                    .unwrap_or_else(|| "".to_string());
                pg_fields!(
                    "Node Type": format!("{} Join", join_type),
                    "Join Constraint": format!("{:?}", join_constraint),
                    "Join Keys": join_expr.join(", "),
                    "Filter": filter_expr.to_string()
                )
            }
            LogicalPlan::AsOfJoin(AsOfJoin { on, match_condition, join_constraint, .. }) => {
                let join_expr: Vec<String> = on.iter().map(|(l, r)| format!("{l} = {r}")).collect();
                pg_fields!(
                    "Node Type": "AsOf Join",
                    "Join Constraint": format!("{join_constraint:?}"),
                    "Join Keys": join_expr.join(", "),
                    "Match Condition": match_condition.to_string()
                )
            }
            LogicalPlan::Repartition(Repartition { partitioning_scheme, .. }) => {
                match partitioning_scheme {
                    Partitioning::RoundRobinBatch(n) => {
                        pg_fields!(
                            "Node Type": "Repartition",
                            "Partitioning Scheme": "RoundRobinBatch",
                            "Partition Count": n
                        )
                    }
                    Partitioning::Hash(expr, n) => {
                        let hash_expr: Vec<String> = expr.iter().map(|e| format!("{e}")).collect();

                        pg_fields!(
                            "Node Type": "Repartition",
                            "Partitioning Scheme": "Hash",
                            "Partition Count": n,
                            "Partitioning Key": hash_expr
                        )
                    }
                    Partitioning::Range(range) => {
                        let range_expr: Vec<String> =
                            range.ordering().iter().map(|e| format!("{e}")).collect();
                        let split_points: Vec<String> =
                            range.split_points().iter().map(|e| format!("{e}")).collect();

                        pg_fields!(
                            "Node Type": "Repartition",
                            "Partitioning Scheme": "Range",
                            "Partition Count": range.partition_count(),
                            "Partitioning Key": range_expr,
                            "Split Points": split_points
                        )
                    }
                    Partitioning::DistributeBy(expr) => {
                        let dist_by_expr: Vec<String> =
                            expr.iter().map(|e| format!("{e}")).collect();
                        pg_fields!(
                            "Node Type": "Repartition",
                            "Partitioning Scheme": "DistributeBy",
                            "Partitioning Key": dist_by_expr
                        )
                    }
                }
            }
            LogicalPlan::Limit(Limit { skip, fetch, .. }) => {
                let mut object = pg_fields!("Node Type": "Limit");
                if let Some(s) = skip {
                    object.push("Skip", s.to_string());
                }
                if let Some(f) = fetch {
                    object.push("Fetch", f.to_string());
                }
                object
            }
            LogicalPlan::Subquery(Subquery { .. }) => {
                pg_fields!(
                    "Node Type": "Subquery"
                )
            }
            LogicalPlan::SubqueryAlias(SubqueryAlias { alias, .. }) => {
                pg_fields!(
                    "Node Type": "Subquery",
                    "Alias": alias.table(),
                )
            }
            LogicalPlan::Statement(statement) => {
                pg_fields!(
                    "Node Type": "Statement",
                    "Statement": format!("{}", statement.display())
                )
            }
            LogicalPlan::Distinct(distinct) => match distinct {
                Distinct::All(_) => {
                    pg_fields!(
                        "Node Type": "DistinctAll"
                    )
                }
                Distinct::On(DistinctOn { on_expr, select_expr, sort_expr, .. }) => {
                    let mut object = pg_fields!(
                        "Node Type": "DistinctOn",
                        "On": expr_vec_fmt!(on_expr),
                        "Select": expr_vec_fmt!(select_expr),
                    );
                    if let Some(sort_expr) = sort_expr {
                        object.push("Sort", Value::String(expr_vec_fmt!(sort_expr)));
                    }

                    object
                }
            },
            LogicalPlan::Explain { .. } => {
                pg_fields!(
                    "Node Type": "Explain"
                )
            }
            LogicalPlan::Analyze { .. } => {
                pg_fields!(
                    "Node Type": "Analyze"
                )
            }
            LogicalPlan::Union(_) => {
                pg_fields!(
                    "Node Type": "Union"
                )
            }
            LogicalPlan::Extension(e) => {
                pg_fields!(
                    "Node Type": e.node.name(),
                    "Detail": format!("{:?}", e.node)
                )
            }
            LogicalPlan::MaterializedCte(MaterializedCtePlan::Cte(MaterializedCte {
                name,
                ..
            })) => {
                pg_fields!(
                    "Node Type": "MaterializedCte",
                    "Name": name,
                )
            }
            LogicalPlan::MaterializedCte(MaterializedCtePlan::Scan(MaterializedCteScan {
                name,
                ..
            })) => {
                pg_fields!(
                    "Node Type": "MaterializedCteScan",
                    "Name": name,
                )
            }
            LogicalPlan::Show(Show { kind, .. }) => match kind {
                ShowKind::Describe { .. } => {
                    pg_fields!(
                        "Node Type": "Describe"
                    )
                }
                ShowKind::Tables => {
                    pg_fields!(
                        "Node Type": "ShowTables"
                    )
                }
                ShowKind::Columns { table_ref, detail: ColumnsDetail::Describe } => {
                    pg_fields!(
                        "Node Type": "DescribeTable",
                        "Relation Name": table_ref.table()
                    )
                }
                ShowKind::Columns { table_ref, detail } => {
                    pg_fields!(
                        "Node Type": "ShowColumns",
                        "Relation Name": table_ref.table(),
                        "Detail": format!("{detail:?}")
                    )
                }
                ShowKind::CreateTable { table_ref } => {
                    pg_fields!(
                        "Node Type": "ShowCreateTable",
                        "Relation Name": table_ref.table()
                    )
                }
                ShowKind::Variables { name, verbose } => {
                    let mut object = pg_fields!(
                        "Node Type": "ShowVariables",
                        "Verbose": verbose
                    );
                    if let Some(name) = name {
                        object.push("Variable", Value::String(name.clone()));
                    }
                    object
                }
                ShowKind::Functions { filter } => {
                    let mut object = pg_fields!(
                        "Node Type": "ShowFunctions"
                    );
                    if let Some(filter) = filter {
                        object.push("Filter", Value::String(filter.clone()));
                    }
                    object
                }
            },
            LogicalPlan::Unnest(Unnest {
                input: plan,
                list_type_columns: list_col_indices,
                struct_type_columns: struct_col_indices,
                ..
            }) => {
                let input_columns = plan.schema().columns();
                let list_type_columns = list_col_indices
                    .iter()
                    .map(|(i, unnest_info)| {
                        format!("{}|depth={:?}", input_columns[*i], unnest_info.depth)
                    })
                    .collect::<Vec<String>>();
                let struct_type_columns =
                    struct_col_indices.iter().map(|i| &input_columns[*i]).collect::<Vec<&Column>>();
                pg_fields!(
                    "Node Type": "Unnest",
                    "ListColumn": expr_vec_fmt!(list_type_columns),
                    "StructColumn": expr_vec_fmt!(struct_type_columns),
                )
            }
        }
    }
}

impl<'n> TreeNodeVisitor<'n> for PgJsonVisitor<'_, '_> {
    type Node = LogicalPlan;

    fn f_down(&mut self, node: &'n LogicalPlan) -> crate::common::Result<TreeNodeRecursion> {
        let id = self.next_id;
        self.next_id += 1;
        let object = PgJsonNode {
            fields: Self::to_json_value(node),
            plans: vec![],
            output: self
                .with_schema
                .then(|| node.schema().fields().iter().map(|f| f.name().to_string()).collect()),
        };

        self.objects.insert(id, object);
        self.parent_ids.push(id);
        Ok(TreeNodeRecursion::Continue)
    }

    fn f_up(&mut self, _node: &Self::Node) -> crate::common::Result<TreeNodeRecursion> {
        let id = self.parent_ids.pop().unwrap();

        let current_node =
            self.objects.remove(&id).ok_or_else(|| internal_error!("Missing current node!"))?;

        if let Some(parent_id) = self.parent_ids.last() {
            let parent_node = self.objects.get_mut(parent_id).expect("Missing parent node!");
            parent_node.plans.push(current_node);
        } else {
            // This is the root node
            let mut root = Object::new();
            root.insert("Plan", current_node.into_value());
            let plan = Value::Array(vec![Value::Object(root)]);
            let text = teseladb_json::to_string_pretty(&plan)
                .map_err(|e| internal_error!("a plan that cannot be written as JSON: {e}"))?;
            write!(self.f, "{text}")?;
        }

        Ok(TreeNodeRecursion::Continue)
    }
}

#[cfg(test)]
mod tests {
    use teseladb_columns::datatypes::{DataType, Field};
    use teseladb_sqltest::assert_snapshot;

    use super::*;

    #[test]
    fn test_display_empty_schema() {
        let schema = Schema::empty();
        assert_snapshot!(display_schema(&schema), @"[]");
    }

    #[test]
    fn test_display_schema() {
        let schema = Schema::new(vec![
            Field::new("id", DataType::Int32, false),
            Field::new("first_name", DataType::Utf8, true),
        ]);

        assert_snapshot!(display_schema(&schema), @"[id:Int32, first_name:Utf8;N]");
    }
}
