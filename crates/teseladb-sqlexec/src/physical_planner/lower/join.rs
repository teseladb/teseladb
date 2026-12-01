//! Joins lowered: each side with its keys as columns, the kind and schema of the join, the build side and the
//! nested loop of a full join without an equality.

use super::*;
use teseladb_sqlfn::aggregate::min_max::max;
use teseladb_sqlplan::common::{Column as LogicalColumn, JoinConstraint};
use teseladb_sqlplan::expr::utils::{conjunction, disjunction};
use teseladb_sqlplan::expr::{LogicalPlanBuilder, col, lit, when};

/// One side of a join with its keys as columns: the keys that are expressions are computed by a projection that
/// adds them after the columns of the side.
struct Side {
    plan: PhysicalPlan,
    schema: DFSchema,
    keys: Vec<usize>,
    width: usize,
}

/// What a join of the original's kinds is in the node's: its kind and whether its sides swap.
fn join_kind(kind: LogicalJoinType) -> Result<(JoinType, bool)> {
    Ok(match kind {
        LogicalJoinType::Inner => (JoinType::Inner, false),
        LogicalJoinType::Left => (JoinType::Left, false),
        LogicalJoinType::Right => (JoinType::Right, false),
        LogicalJoinType::Full => (JoinType::Full, false),
        LogicalJoinType::LeftSemi => (JoinType::Semi, false),
        LogicalJoinType::LeftAnti => (JoinType::Anti, false),
        LogicalJoinType::RightSemi => (JoinType::Semi, true),
        LogicalJoinType::RightAnti => (JoinType::Anti, true),
        other => {
            return Err(SqlError::NotImplemented(format!(
                "a join of kind {other} has no operator"
            )));
        }
    })
}

/// The schema of the join `kind` of `left` and `right`, as its operator gives it.
fn join_schema(kind: JoinType, left: &Schema, right: &Schema) -> SchemaRef {
    if matches!(kind, JoinType::Semi | JoinType::Anti) {
        return Rc::new(left.clone());
    }
    let left_null = matches!(kind, JoinType::Right | JoinType::Full);
    let right_null = matches!(kind, JoinType::Left | JoinType::Full);
    let side = |schema: &Schema, null: bool| -> Vec<FieldRef> {
        schema
            .fields()
            .iter()
            .map(|field| {
                Rc::new(Field::new(
                    field.name(),
                    field.data_type().clone(),
                    null || field.is_nullable(),
                ))
            })
            .collect()
    };
    let mut fields = side(left, left_null);
    fields.extend(side(right, right_null));
    Rc::new(Schema::new(fields))
}

/// The schema of a nested loop join of `left` and `right`: its right columns admit nulls in every kind.
fn nested_schema(left: &Schema, right: &Schema) -> SchemaRef {
    join_schema(JoinType::Left, left, right)
}

/// The join of `left` with the right side of `join` on `on` and `filter`, of `kind`, comparing keys as `join` does
/// and not null-aware: a part of a mark or null-aware join lowered by parts.
fn part(
    join: &Join,
    left: Rc<LogicalPlan>,
    on: Vec<(Expr, Expr)>,
    filter: Option<Expr>,
    kind: LogicalJoinType,
) -> Result<LogicalPlan> {
    Ok(LogicalPlan::Join(Join::try_new(
        left,
        Rc::clone(&join.right),
        on,
        filter,
        kind,
        JoinConstraint::On,
        join.null_equality,
        false,
    )?))
}

/// The scope equalities of a null-aware `join` and the condition under which a right row of the same scope leaves a
/// left row without a match unknown: the join's condition holds, no pair of `NOT IN` values tells the two apart and
/// one of those values is null. The first `null_aware_value_keys` equalities (one when unset) are the values.
fn unknown_condition(join: &Join) -> (Vec<(Expr, Expr)>, Option<Expr>) {
    let values = join.null_aware_value_keys.max(1).min(join.on.len());
    let (value_keys, scope) = join.on.split_at(values);
    let undecided =
        value_keys.iter().map(|(left, right)| left.clone().eq(right.clone()).is_not_false());
    let has_null = disjunction(
        value_keys.iter().map(|(left, right)| left.clone().is_null().or(right.clone().is_null())),
    );
    let condition = conjunction(join.filter.clone().into_iter().chain(undecided).chain(has_null));
    (scope.to_vec(), condition)
}

/// A join lowered by parts reads its left side once per part, so a left side whose expressions give other values
/// each time it is read keeps no operator.
fn refuse_volatile_left(join: &Join) -> Result<()> {
    if has_volatile(&join.left)? {
        return Err(SqlError::NotImplemented(
            "a mark join, or a null-aware anti join, with a condition beside its equalities or over several keys, \
             over a side whose expressions give other values each time it is read has no operator"
                .to_owned(),
        ));
    }
    Ok(())
}

/// `mark` named as the mark column of `join`, with its qualifier: a mark join over another keeps the other's mark
/// under its own qualifier, so an unqualified name would make the two ambiguous.
fn mark_column(join: &Join, mark: Expr) -> Expr {
    let (qualifier, field) = join.schema.qualified_field(join.schema.fields().len() - 1);
    mark.alias_qualified(qualifier.cloned(), field.name())
}

/// Whether an expression of `plan` or of its inputs gives other values each time it is read.
fn has_volatile(plan: &LogicalPlan) -> Result<bool> {
    plan.exists(|node| Ok(node.expressions().iter().any(Expr::is_volatile)))
}

/// The full join without equality of `left` and `right` on `filter` (over left ++ right; `swapped` is the same
/// condition over right ++ left): the left join of the two, and the right rows no left row matches with nulls for the
/// left columns, one after the other.
fn full_without_equality(
    left: PhysicalPlan,
    right: PhysicalPlan,
    filter: Option<Rc<dyn PhysicalExpr>>,
    swapped: Option<Rc<dyn PhysicalExpr>>,
    rows: u64,
) -> Result<PhysicalPlan> {
    let schema = join_schema(JoinType::Full, &left.schema, &right.schema);
    let (left_schema, right_rows) = (Rc::clone(&left.schema), right.rows);
    let matched = node(
        OperatorSpec::NestedLoopJoin { kind: JoinType::Left, filter },
        vec![left.clone(), right.clone()],
        Rc::clone(&schema),
        rows,
    );
    let right_schema = Rc::clone(&right.schema);
    let unmatched = node(
        OperatorSpec::NestedLoopJoin { kind: JoinType::Anti, filter: swapped },
        vec![right, left],
        Rc::clone(&right_schema),
        right_rows,
    );
    let mut exprs: Vec<(Rc<dyn PhysicalExpr>, String)> = Vec::with_capacity(schema.fields().len());
    for field in left_schema.fields() {
        let null = ScalarValue::try_from(field.data_type())?;
        exprs.push((Rc::new(Literal::new(null)), field.name().clone()));
    }
    for (index, field) in right_schema.fields().iter().enumerate() {
        exprs.push((Rc::new(Column::new(field.name(), index)), field.name().clone()));
    }
    let padded =
        node(OperatorSpec::Projection { exprs }, vec![unmatched], Rc::clone(&schema), right_rows);
    Ok(node(OperatorSpec::Union, vec![matched, padded], schema, rows.saturating_add(right_rows)))
}
impl Lowering<'_> {
    /// A side of a join whose keys `keys` become columns.
    fn side(
        &self,
        plan: PhysicalPlan,
        schema: &DFSchema,
        keys: &[Expr],
        prefix: &str,
        ctx: &PhysicalPlanningContext,
    ) -> Result<Side> {
        let width = schema.fields().len();
        let exprs =
            keys.iter().map(|key| self.expr(key, schema, ctx)).collect::<Result<Vec<_>>>()?;
        let columns: Vec<Option<usize>> =
            exprs.iter().map(|expr| expr.downcast_ref::<Column>().map(Column::index)).collect();
        if columns.iter().all(Option::is_some) {
            let keys = columns.into_iter().flatten().collect();
            return Ok(Side { plan, schema: schema.clone(), keys, width });
        }
        // The keys that are expressions go after the columns of the side, as the original's projection under the
        // join puts them.
        let mut projected: Vec<(Rc<dyn PhysicalExpr>, String)> = (0..width)
            .map(|index| {
                let name = plan.schema.field(index).name().clone();
                let expr: Rc<dyn PhysicalExpr> = Rc::new(Column::new(&name, index));
                (expr, name)
            })
            .collect();
        let mut key_columns = Vec::with_capacity(exprs.len());
        for (position, (expr, column)) in exprs.into_iter().zip(columns).enumerate() {
            match column {
                Some(column) => key_columns.push(column),
                None => {
                    key_columns.push(projected.len());
                    projected.push((expr, format!("{prefix}{position}")));
                }
            }
        }
        let fields = expr_fields(&projected, &plan.schema)?;
        let mut qualified: Vec<(Option<TableReference>, FieldRef)> = schema
            .iter()
            .map(|(qualifier, field)| (qualifier.cloned(), Rc::clone(field)))
            .collect();
        qualified.extend(fields[width..].iter().map(|field| (None, Rc::clone(field))));
        let side_schema = DFSchema::new_with_metadata(qualified, schema.metadata().clone())?;
        let rows = plan.rows;
        let plan = node(
            OperatorSpec::Projection { exprs: projected },
            vec![plan],
            Rc::new(Schema::new(fields)),
            rows,
        );
        Ok(Side { plan, schema: side_schema, keys: key_columns, width })
    }

    /// A mark join: each left row once, with a column that says whether a right row has its keys. It is the left join
    /// of the left side with the distinct keys of the right side, each with a true mark; a left row no right row
    /// matches gets false. Null-aware, for a `NOT IN` of one value, the mark is unknown (null) where SQL says so: no
    /// match while the left key is null or the right keys hold a null, over a right side that has rows.
    fn mark(&self, join: &Join, ctx: &PhysicalPlanningContext) -> Result<PhysicalPlan> {
        if join.on.is_empty() || join.filter.is_some() || (join.null_aware && join.on.len() != 1) {
            return self.mark_by_parts(join, ctx);
        }
        const SIDE: &str = "__mark_side";
        const STATS: &str = "__mark_stats";
        let key = |index: usize| format!("__mark_key_{index}");
        let keys: Vec<Expr> = join
            .on
            .iter()
            .enumerate()
            .map(|(index, (_, right))| right.clone().alias(key(index)))
            .collect();
        let mut projected: Vec<Expr> = (0..keys.len()).map(|index| col(key(index))).collect();
        projected.push(lit(true).alias("__mark"));
        let right = LogicalPlanBuilder::from(join.right.as_ref().clone())
            .aggregate(keys, Vec::<Expr>::new())?
            .project(projected)?
            .alias(SIDE)?
            .build()?;
        let left_keys: Vec<Expr> = join.on.iter().map(|(left, _)| left.clone()).collect();
        let right_keys: Vec<Expr> = (0..join.on.len())
            .map(|index| col(LogicalColumn::new(Some(SIDE), key(index))))
            .collect();
        let mut builder = LogicalPlanBuilder::from(join.left.as_ref().clone())
            .join_with_expr_keys(right, LogicalJoinType::Left, (left_keys, right_keys), None)?;
        let marked = col(LogicalColumn::new(Some(SIDE), "__mark")).is_true();
        let mark = if join.null_aware {
            let (left_key, right_key) = join.on[0].clone();
            let stats = LogicalPlanBuilder::from(join.right.as_ref().clone())
                .aggregate(
                    Vec::<Expr>::new(),
                    vec![
                        max(right_key.is_null()).alias("__has_null"),
                        max(lit(true)).alias("__any"),
                    ],
                )?
                .alias(STATS)?
                .build()?;
            builder = builder.cross_join(stats)?;
            let has_null = col(LogicalColumn::new(Some(STATS), "__has_null")).is_true();
            let any = col(LogicalColumn::new(Some(STATS), "__any")).is_true();
            when(marked, lit(true))
                .when(any.and(left_key.is_null().or(has_null)), lit(ScalarValue::Boolean(None)))
                .otherwise(lit(false))?
        } else {
            marked
        };
        let mut output: Vec<Expr> = join.left.schema().columns().into_iter().map(col).collect();
        output.push(mark_column(join, mark));
        let plan = builder.project(output)?.build()?;
        self.lower(&plan, ctx)
    }

    /// A mark join the left join with the right side's distinct keys cannot give: one with a condition beside its
    /// equalities, or null-aware over several keys. It is the union of the left rows split by joins with the right
    /// side: a semi join keeps the rows a right row matches, marked true, and an anti join the others, marked false.
    /// Null-aware, the first `null_aware_value_keys` equalities compare the values of a `NOT IN` and the others are
    /// the scope of the left row: among the rows without a match, those with a right row of their scope that the
    /// condition admits, whose values no pair tells apart and where one of them is null, are marked unknown (null).
    /// The left side is read once per part, so a side whose expressions give other values each time keeps no
    /// operator.
    fn mark_by_parts(&self, join: &Join, ctx: &PhysicalPlanningContext) -> Result<PhysicalPlan> {
        refuse_volatile_left(join)?;
        let columns: Vec<Expr> = join.left.schema().columns().into_iter().map(col).collect();
        let marked = |plan: LogicalPlan, mark: Expr| -> Result<LogicalPlan> {
            let mut output = columns.clone();
            output.push(mark_column(join, mark));
            LogicalPlanBuilder::from(plan).project(output)?.build()
        };
        let (on, filter) = (join.on.clone(), join.filter.clone());
        let matched = marked(
            part(
                join,
                Rc::clone(&join.left),
                on.clone(),
                filter.clone(),
                LogicalJoinType::LeftSemi,
            )?,
            lit(true),
        )?;
        let unmatched = part(join, Rc::clone(&join.left), on, filter, LogicalJoinType::LeftAnti)?;
        let rest = if join.null_aware {
            let (scope, condition) = unknown_condition(join);
            let unmatched = Rc::new(unmatched);
            let unknown = marked(
                part(
                    join,
                    Rc::clone(&unmatched),
                    scope.clone(),
                    condition.clone(),
                    LogicalJoinType::LeftSemi,
                )?,
                lit(ScalarValue::Boolean(None)),
            )?;
            let decided = marked(
                part(join, unmatched, scope, condition, LogicalJoinType::LeftAnti)?,
                lit(false),
            )?;
            LogicalPlanBuilder::from(unknown).union(decided)?.build()?
        } else {
            marked(unmatched, lit(false))?
        };
        let plan = LogicalPlanBuilder::from(matched).union(rest)?.build()?;
        self.lower(&plan, ctx)
    }

    /// A null-aware anti join the hash join's null-aware mode does not give: over several keys or with a condition
    /// beside its equalities. It keeps the left rows whose `NOT IN` is true: those no right row matches, less those
    /// a right row of their scope leaves unknown (see [`Self::mark_by_parts`]).
    fn null_aware_anti_by_parts(
        &self,
        join: &Join,
        ctx: &PhysicalPlanningContext,
    ) -> Result<PhysicalPlan> {
        refuse_volatile_left(join)?;
        let unmatched = part(
            join,
            Rc::clone(&join.left),
            join.on.clone(),
            join.filter.clone(),
            LogicalJoinType::LeftAnti,
        )?;
        let (scope, condition) = unknown_condition(join);
        let plan = part(join, Rc::new(unmatched), scope, condition, LogicalJoinType::LeftAnti)?;
        self.lower(&plan, ctx)
    }

    pub(super) fn join(&self, join: &Join, ctx: &PhysicalPlanningContext) -> Result<PhysicalPlan> {
        if join.join_type == LogicalJoinType::LeftMark {
            return self.mark(join, ctx);
        }
        if join.null_aware
            && join.join_type == LogicalJoinType::LeftAnti
            && (join.on.len() != 1 || join.filter.is_some())
        {
            return self.null_aware_anti_by_parts(join, ctx);
        }
        let (kind, swap) = join_kind(join.join_type)?;
        let left = self.lower(&join.left, ctx)?;
        let right = self.lower(&join.right, ctx)?;
        let (left_keys, right_keys): (Vec<Expr>, Vec<Expr>) = join.on.iter().cloned().unzip();
        let left = self.side(left, join.left.schema(), &left_keys, "__left_key_", ctx)?;
        let right = self.side(right, join.right.schema(), &right_keys, "__right_key_", ctx)?;
        let (left, right) = if swap { (right, left) } else { (left, right) };
        let joined = left.schema.join(&right.schema)?;
        let filter =
            join.filter.as_ref().map(|filter| self.expr(filter, &joined, ctx)).transpose()?;
        let names: Vec<String> =
            join.schema.fields().iter().map(|field| field.name().clone()).collect();
        let (left_width, right_width) = (left.width, right.width);
        let left_all = left.plan.schema.fields().len();
        // A semi or anti join gives at most its left rows, which the original estimates it gives when it knows no
        // more of its keys.
        let rows = if matches!(kind, JoinType::Semi | JoinType::Anti) {
            left.plan.rows
        } else if left.keys.is_empty() {
            left.plan.rows.saturating_mul(right.plan.rows.max(1))
        } else {
            left.plan.rows.max(right.plan.rows)
        };
        // A full join without equality is the left join of its sides and the right rows that match no left row,
        // each a nested loop spread over the partitions of its first side with the other broadcast, so it is not
        // held on one partition. Each side is read twice, so a side with a volatile expression keeps the hash join
        // with no key on one partition, where it is read once.
        if kind == JoinType::Full
            && left.keys.is_empty()
            && !has_volatile(&join.left)?
            && !has_volatile(&join.right)?
        {
            let swapped = join
                .filter
                .as_ref()
                .map(|filter| self.expr(filter, &right.schema.join(&left.schema)?, ctx))
                .transpose()?;
            return full_without_equality(left.plan, right.plan, filter, swapped, rows);
        }
        // A semi or anti join without equality decides each left row with the whole right side: the nested loop,
        // spread over the left side's partitions with the right side broadcast.
        let nested = left.keys.is_empty()
            && matches!(
                kind,
                JoinType::Inner
                    | JoinType::Left
                    | JoinType::Right
                    | JoinType::Semi
                    | JoinType::Anti
            );
        // The columns the logical join gives, by their place in the output of the operator.
        let mut columns: Vec<usize> = (0..left_width).collect();
        if !matches!(kind, JoinType::Semi | JoinType::Anti) {
            columns.extend(left_all..left_all + right_width);
        }
        let plan = if nested {
            let (kind, flipped) = match (kind, filter.is_none()) {
                (JoinType::Inner, true) => (JoinType::Cross, false),
                (JoinType::Right, _) => (JoinType::Left, true),
                (kind, _) => (kind, false),
            };
            if flipped {
                // A right join without an equality is the left join of its sides swapped.
                let filter = join
                    .filter
                    .as_ref()
                    .map(|filter| self.expr(filter, &right.schema.join(&left.schema)?, ctx))
                    .transpose()?;
                let schema = nested_schema(&right.plan.schema, &left.plan.schema);
                let right_all = right.plan.schema.fields().len();
                columns = (right_all..right_all + left_width).chain(0..right_width).collect();
                node(
                    OperatorSpec::NestedLoopJoin { kind, filter },
                    vec![right.plan, left.plan],
                    schema,
                    rows,
                )
            } else {
                let schema = if matches!(kind, JoinType::Semi | JoinType::Anti) {
                    Rc::clone(&left.plan.schema)
                } else {
                    nested_schema(&left.plan.schema, &right.plan.schema)
                };
                node(
                    OperatorSpec::NestedLoopJoin { kind, filter },
                    vec![left.plan, right.plan],
                    schema,
                    rows,
                )
            }
        } else {
            let schema = join_schema(kind, &left.plan.schema, &right.plan.schema);
            let build = choose_build_side(kind, left.plan.rows, right.plan.rows, join.null_aware);
            let build_plan = match build {
                BuildSide::Left => &left.plan,
                BuildSide::Right => &right.plan,
            };
            let broadcast = broadcasts_build(
                kind,
                build,
                (build_plan.rows, build_plan.rows.saturating_mul(row_bytes(&build_plan.schema))),
                join.null_aware,
            );
            let spec = HashJoinSpec {
                kind,
                left_keys: left.keys,
                right_keys: right.keys,
                filter,
                null_equal: join.null_equality == NullEquality::NullEqualsNull,
                null_aware: join.null_aware,
                build,
                broadcast,
                bounds: None,
            };
            node(OperatorSpec::HashJoin(spec), vec![left.plan, right.plan], schema, rows)
        };
        if columns.len() == plan.schema.fields().len()
            && columns.iter().enumerate().all(|(i, &c)| i == c)
        {
            return Ok(plan);
        }
        Ok(pick(plan, &columns, &names))
    }
}
