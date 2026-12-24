//! Translated from `recordDependencyOnExpr` and its walk of catalog/dependency.c of the reference (see NOTICE): the objects
//! an expression or a query needs.

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::ids::*;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{
    ACL_USAGE, CTECycleClause, CmdType, Const, Flow, Node, Query, RTEKind, RangeTblEntry,
    TableFunc, TableSampleClause, Visit, Visitor,
};

use super::{DependencyType, is_pinned, record, record_all, unique};
use crate::acl::{AclResult, denied_type, object_check};
use crate::lsyscache::{get_base_type, get_typ_typrelid};
use crate::object::ObjectAddress;
use crate::syscache::object_row;

const RELATIONS: Oid = pg_class::RELATION_RELATION_ID;
const TYPES: Oid = pg_type::TYPE_RELATION_ID;
const FUNCTIONS: Oid = pg_proc::PROCEDURE_RELATION_ID;
const OPERATORS: Oid = pg_operator::OPERATOR_RELATION_ID;
const COLLATIONS: Oid = pg_collation::COLLATION_RELATION_ID;

/// What the variables of an entry of a query depend on.
#[derive(Clone, Debug)]
enum Entry {
    /// The column of a relation.
    Relation(Oid),
    /// For each function, how many columns it gives and the relation whose rows they are, if any; whether a number of
    /// row goes after them, and its name for the errors.
    Functions(Vec<(i32, Oid)>, bool, String),
    /// Nothing: what they come from has been looked at already.
    Other,
}

struct Walk<'a> {
    s: &'a mut Session,
    /// The entries of the queries around, the innermost at the end.
    levels: Vec<Vec<Entry>>,
    found: Vec<ObjectAddress>,
    error: Option<SqlError>,
}

/// The objects an expression needs, some more than once. `tables` are the entries its variables are of.
pub fn references_of(
    s: &mut Session,
    expression: &Node,
    tables: &[Node],
) -> SqlResult<Vec<ObjectAddress>> {
    let mut walk = Walk { s, levels: Vec::new(), found: Vec::new(), error: None };
    let level = walk.entries(tables)?;
    walk.levels.push(level);
    walk.go(expression)?;
    Ok(walk.found)
}

/// Notes that an object depends on all that an expression needs.
pub fn record_on_expression(
    s: &mut Session,
    depender: ObjectAddress,
    expression: &Node,
    tables: &[Node],
    how: DependencyType,
) -> SqlResult<()> {
    let found = references_of(s, expression, tables)?;
    record_all(s, depender, &unique(found), how)
}

/// What an expression over the columns of one relation refers to, each object once, with the type of its result.
fn references_in_relation(
    s: &mut Session,
    expression: &Node,
    relation: Oid,
) -> SqlResult<Vec<ObjectAddress>> {
    let levels = vec![vec![Entry::Relation(relation)]];
    let mut walk = Walk { s: &mut *s, levels, found: Vec::new(), error: None };
    walk.go(expression)?;
    let mut found = walk.found;
    // The type of the result could come from a function and be named nowhere in the expression.
    let results = if let Node::List(list) = expression {
        &list[..]
    } else {
        std::slice::from_ref(expression)
    };
    for node in results {
        found.push(ObjectAddress::new(TYPES, expr_type(s, node)?));
    }
    Ok(unique(found))
}

/// Fails when a role cannot use one of the types an expression over the columns of a relation names.
pub fn check_types_of_expression(
    s: &mut Session,
    expression: &Node,
    relation: Oid,
    role: Oid,
) -> SqlResult<()> {
    for of in references_in_relation(s, expression, relation)? {
        if of.catalog != TYPES || is_pinned(of.catalog, of.object) {
            continue;
        }
        let result = object_check(s, TYPES, of.object, role, ACL_USAGE)?;
        if result != AclResult::Ok {
            return Err(denied_type(s, result, of.object)?);
        }
    }
    Ok(())
}

/// The same for an expression over the columns of one relation, whose dependency on these columns is of the kind `own`.
/// With `reverse`, it is the columns that depend on the object.
pub fn record_on_single_relation(
    s: &mut Session,
    depender: ObjectAddress,
    expression: &Node,
    relation: Oid,
    how: DependencyType,
    own: DependencyType,
    reverse: bool,
) -> SqlResult<()> {
    let mut found = references_in_relation(s, expression, relation)?;
    if how != own || reverse {
        let of_relation = |o: &ObjectAddress| (o.catalog, o.object) == (RELATIONS, relation);
        let (columns, others) = found.into_iter().partition(of_relation);
        found = others;
        let columns: Vec<ObjectAddress> = columns;
        if reverse {
            for column in columns {
                record(s, column, depender, own)?;
            }
        } else {
            record_all(s, depender, &columns, own)?;
        }
    }
    record_all(s, depender, &found, how)
}

impl Visitor for Walk<'_> {
    fn node(&mut self, node: &Node) -> Flow {
        let outcome = self.look(node);
        self.settle(outcome)
    }

    fn enter_query(&mut self, query: &Query) -> std::ops::ControlFlow<(), bool> {
        let outcome = self.query(query);
        self.settle(outcome)?;
        std::ops::ControlFlow::Continue(false)
    }
}

fn unusable(kind: &str) -> SqlError {
    SqlError::unsupported(format!("constant of the type {kind} cannot be used here"))
}

fn oids(list: &[Node]) -> impl Iterator<Item = Oid> + '_ {
    list.iter().filter_map(|n| if let Node::OidItem(oid) = n { Some(*oid) } else { None })
}

impl Walk<'_> {
    fn settle(&mut self, outcome: SqlResult<()>) -> Flow {
        match outcome {
            Ok(()) => Flow::Continue(()),
            Err(error) => {
                self.error = Some(error);
                Flow::Break(())
            }
        }
    }

    fn go(&mut self, tree: &impl Visit) -> SqlResult<()> {
        let _ = tree.visit(self);
        self.error.take().map_or(Ok(()), Err)
    }

    fn below(&mut self, node: &Node) -> SqlResult<()> {
        self.s.check_stack()?;
        let _ = node.visit_children(self);
        self.error.take().map_or(Ok(()), Err)
    }

    fn add(&mut self, catalog: Oid, object: Oid) {
        self.found.push(ObjectAddress::new(catalog, object));
    }

    fn add_column(&mut self, relation: Oid, column: i32) {
        self.found.push(ObjectAddress { catalog: RELATIONS, object: relation, sub: column });
    }

    fn add_valid(&mut self, catalog: Oid, object: Oid) {
        if object.is_valid() {
            self.add(catalog, object);
        }
    }

    /// The default collation needs no row: it is of the system.
    fn add_collation(&mut self, collation: Oid) {
        if collation != pg_collation::DEFAULT_COLLATION_OID {
            self.add_valid(COLLATIONS, collation);
        }
    }

    /// A type and the collation of its values.
    fn add_type(&mut self, type_oid: Oid, collation: Oid) {
        self.add(TYPES, type_oid);
        self.add_collation(collation);
    }

    fn entries(&mut self, tables: &[Node]) -> SqlResult<Vec<Entry>> {
        let mut out = Vec::with_capacity(tables.len());
        for table in tables {
            let Node::RangeTblEntry(rte) = table else {
                return Err(SqlError::internal("a range table with something else"));
            };
            out.push(match rte.rtekind {
                RTEKind::RteRelation => Entry::Relation(rte.relid),
                RTEKind::RteFunction => self.functions(rte)?,
                _ => Entry::Other,
            });
        }
        Ok(out)
    }

    fn functions(&mut self, rte: &RangeTblEntry) -> SqlResult<Entry> {
        let mut columns = Vec::with_capacity(rte.functions.len());
        for node in &rte.functions {
            let Node::RangeTblFunction(f) = node else { continue };
            // With a list of columns the result is a record without a type of its own.
            let relation = match &f.funcexpr {
                Some(call) if f.funccolnames.is_empty() => {
                    let of = expr_type(self.s, call)?;
                    let of = get_base_type(self.s, of)?;
                    get_typ_typrelid(self.s, of)?
                }
                _ => Oid::INVALID,
            };
            columns.push((f.funccolcount, relation));
        }
        Ok(Entry::Functions(columns, rte.funcordinality, name_of(rte)))
    }

    fn variable(&mut self, number: i32, column: i32, up: u32) -> SqlResult<()> {
        let level = self.levels.len().checked_sub(up as usize + 1);
        let Some(level) = level.and_then(|l| self.levels.get(l)) else {
            return Err(SqlError::internal(format!("invalid varlevelsup {up}")));
        };
        let entry = usize::try_from(number - 1).ok().and_then(|n| level.get(n));
        let Some(entry) = entry else {
            return Err(SqlError::internal(format!("invalid varno {number}")));
        };
        // A whole row needs no column: the relation itself is in the list already.
        if column == 0 {
            return Ok(());
        }
        match entry {
            Entry::Relation(relation) => {
                let relation = *relation;
                self.add_column(relation, column);
            }
            Entry::Other => {}
            Entry::Functions(functions, ordinality, name) => {
                let mut done = 0;
                for (count, relation) in functions {
                    if column > done && column <= done + count {
                        let relation = *relation;
                        if relation.is_valid() {
                            self.add_column(relation, column - done);
                        }
                        return Ok(());
                    }
                    done += count;
                }
                if !(*ordinality && column == done + 1) {
                    let text = format!("column {column} of relation \"{name}\" does not exist");
                    return Err(SqlError::new(states::UNDEFINED_COLUMN, text));
                }
            }
        }
        Ok(())
    }

    /// A constant of a type that holds the identifier of an object needs the object too.
    fn constant(&mut self, node: &Const) -> SqlResult<()> {
        self.add_type(node.consttype, node.constcollid);
        let Some(value) = &node.constvalue else { return Ok(()) };
        let catalog = match node.consttype {
            t::REGPROCOID | t::REGPROCEDUREOID => FUNCTIONS,
            t::REGOPEROID | t::REGOPERATOROID => OPERATORS,
            t::REGCLASSOID => RELATIONS,
            t::REGTYPEOID => TYPES,
            t::REGCOLLATIONOID => COLLATIONS,
            t::REGCONFIGOID => pg_ts_config::TSCONFIG_RELATION_ID,
            t::REGDICTIONARYOID => pg_ts_dict::TSDICTIONARY_RELATION_ID,
            t::REGNAMESPACEOID => pg_namespace::NAMESPACE_RELATION_ID,
            // They are of the whole cluster, and what is of the cluster cannot need what is of a database.
            t::REGROLEOID => return Err(unusable("regrole")),
            t::REGDATABASEOID => return Err(unusable("regdatabase")),
            _ => return Ok(()),
        };
        let object = Datum::as_oid(value)?;
        if object_row(self.s, catalog, object)?.is_some() {
            self.add(catalog, object);
        }
        Ok(())
    }

    fn look(&mut self, node: &Node) -> SqlResult<()> {
        match node {
            Node::Var(n) => return self.variable(n.varno, n.varattno.into(), n.varlevelsup),
            Node::Const(n) => return self.constant(n),
            Node::Param(n) => self.add_type(n.paramtype, n.paramcollid),
            Node::FuncExpr(n) => self.add(FUNCTIONS, n.funcid),
            Node::OpExpr(n) => self.add(OPERATORS, n.opno),
            Node::DistinctExpr(n) => self.add(OPERATORS, n.opno),
            Node::NullIfExpr(n) => self.add(OPERATORS, n.opno),
            Node::ScalarArrayOpExpr(n) => self.add(OPERATORS, n.opno),
            Node::Aggref(n) => self.add(FUNCTIONS, n.aggfnoid),
            Node::WindowFunc(n) => self.add(FUNCTIONS, n.winfnoid),
            Node::SubscriptingRef(n) => {
                // The type of the container is in the tree below, and that of the element goes with it.
                if n.refrestype != n.refcontainertype && n.refrestype != n.refelemtype {
                    self.add(TYPES, n.refrestype);
                }
            }
            Node::SubPlan(_) => {
                return Err(SqlError::internal("already-planned subqueries not supported"));
            }
            Node::FieldSelect(n) => {
                let of = match &n.arg {
                    Some(arg) => expr_type(self.s, arg)?,
                    None => return Err(SqlError::internal("a field of nothing")),
                };
                let of = get_base_type(self.s, of)?;
                match get_typ_typrelid(self.s, of)? {
                    relation if relation.is_valid() => {
                        self.add_column(relation, n.fieldnum.into());
                    }
                    _ => self.add(TYPES, n.resulttype),
                }
                self.add_collation(n.resultcollid);
            }
            Node::FieldStore(n) => match get_typ_typrelid(self.s, n.resulttype)? {
                relation if relation.is_valid() => {
                    for field in &n.fieldnums {
                        if let Node::IntItem(field) = field {
                            self.add_column(relation, *field);
                        }
                    }
                }
                _ => self.add(TYPES, n.resulttype),
            },
            Node::RelabelType(n) => self.add_type(n.resulttype, n.resultcollid),
            Node::CoerceViaIO(n) => self.add_type(n.resulttype, n.resultcollid),
            Node::ArrayCoerceExpr(n) => self.add_type(n.resulttype, n.resultcollid),
            Node::ConvertRowtypeExpr(n) => self.add(TYPES, n.resulttype),
            Node::CollateExpr(n) => self.add(COLLATIONS, n.coll_oid),
            Node::RowExpr(n) => self.add(TYPES, n.row_typeid),
            Node::RowCompareExpr(n) => {
                for operator in oids(&n.opnos) {
                    self.add(OPERATORS, operator);
                }
                for family in oids(&n.opfamilies) {
                    self.add(pg_opfamily::OPERATOR_FAMILY_RELATION_ID, family);
                }
            }
            Node::CoerceToDomain(n) => self.add(TYPES, n.resulttype),
            Node::NextValueExpr(n) => self.add(RELATIONS, n.seqid),
            Node::OnConflictExpr(n) => {
                self.add_valid(pg_constraint::CONSTRAINT_RELATION_ID, n.constraint);
            }
            Node::SortGroupClause(n) => {
                self.add(OPERATORS, n.eqop);
                self.add_valid(OPERATORS, n.sortop);
                return Ok(());
            }
            Node::WindowClause(n) => {
                self.add_valid(FUNCTIONS, n.start_in_range_func);
                self.add_valid(FUNCTIONS, n.end_in_range_func);
                self.add_collation(n.in_range_coll);
            }
            Node::CommonTableExpr(n) => {
                if let Some(cycle) = &n.cycle_clause {
                    self.cycle(cycle);
                }
            }
            Node::CTECycleClause(n) => self.cycle(n),
            Node::RangeTblFunction(n) => self.columns(&n.funccoltypes, &n.funccolcollations),
            Node::TableFunc(n) => self.table_function(n),
            Node::TableSampleClause(n) => self.sample(n),
            _ => {}
        }
        self.below(node)
    }

    fn cycle(&mut self, clause: &CTECycleClause) {
        self.add_valid(TYPES, clause.cycle_mark_type);
        self.add_valid(COLLATIONS, clause.cycle_mark_collation);
        self.add_valid(OPERATORS, clause.cycle_mark_neop);
    }

    fn columns(&mut self, types: &[Node], collations: &[Node]) {
        for type_oid in oids(types) {
            self.add(TYPES, type_oid);
        }
        for collation in oids(collations) {
            self.add_collation(collation);
        }
    }

    fn table_function(&mut self, function: &TableFunc) {
        self.columns(&function.coltypes, &function.colcollations);
    }

    fn sample(&mut self, clause: &TableSampleClause) {
        self.add(FUNCTIONS, clause.tsmhandler);
    }

    /// A query needs its relations, though no column of them is named, and the columns it writes.
    fn query(&mut self, query: &Query) -> SqlResult<()> {
        self.s.check_stack()?;
        let level = self.entries(&query.rtable)?;
        for entry in &level {
            if let Entry::Relation(relation) = entry {
                self.found.push(ObjectAddress::new(RELATIONS, *relation));
            }
        }
        self.targets(query, &level)?;
        for constraint in oids(&query.constraint_deps) {
            self.add(pg_constraint::CONSTRAINT_RELATION_ID, constraint);
        }
        if let Some(conflict) = &query.on_conflict {
            self.add_valid(pg_constraint::CONSTRAINT_RELATION_ID, conflict.constraint);
        }
        self.levels.push(level);
        let outcome = self.contents(query);
        self.levels.pop();
        outcome
    }

    fn targets(&mut self, query: &Query, level: &[Entry]) -> SqlResult<()> {
        if !matches!(query.command_type, CmdType::CmdInsert | CmdType::CmdUpdate) {
            return Ok(());
        }
        let target = usize::try_from(query.result_relation - 1).ok().and_then(|n| level.get(n));
        match target {
            None => {
                Err(SqlError::internal(format!("invalid resultRelation {}", query.result_relation)))
            }
            Some(Entry::Relation(relation)) => {
                for entry in &query.target_list {
                    if let Node::TargetEntry(entry) = entry
                        && !entry.resjunk
                    {
                        self.add_column(*relation, entry.resno.into());
                    }
                }
                Ok(())
            }
            Some(_) => Ok(()),
        }
    }

    /// The trees of a query. The columns of a join are looked at only where they are not a column of one of its sides.
    fn contents(&mut self, query: &Query) -> SqlResult<()> {
        for node in &query.rtable {
            if let Node::RangeTblEntry(rte) = node {
                self.table(rte)?;
            }
        }
        self.go(&query.cte_list)?;
        self.go(&query.jointree)?;
        self.go(&query.merge_action_list)?;
        self.go(&query.merge_join_condition)?;
        self.go(&query.target_list)?;
        self.go(&query.on_conflict)?;
        self.go(&query.returning_list)?;
        self.go(&query.group_clause)?;
        self.go(&query.having_qual)?;
        self.go(&query.window_clause)?;
        self.go(&query.distinct_clause)?;
        self.go(&query.sort_clause)?;
        self.go(&query.limit_offset)?;
        self.go(&query.limit_count)?;
        self.go(&query.set_operations)?;
        self.go(&query.with_check_options)
    }

    fn table(&mut self, rte: &RangeTblEntry) -> SqlResult<()> {
        match rte.rtekind {
            RTEKind::RteNamedtuplestore => {
                return Err(SqlError::unsupported(format!(
                    "transition table \"{}\" cannot be referenced in a persistent object",
                    name_of(rte)
                )));
            }
            RTEKind::RteJoin => {
                let merged = usize::try_from(rte.joinmergedcols).unwrap_or(0);
                for column in rte.joinaliasvars.iter().take(merged) {
                    if !matches!(column, Node::Var(_)) {
                        self.go(column)?;
                    }
                }
            }
            RTEKind::RteRelation => {
                if let Some(sample) = &rte.tablesample {
                    self.sample(sample);
                    self.go(sample)?;
                }
            }
            RTEKind::RteSubquery => self.go(&rte.subquery)?,
            RTEKind::RteFunction => self.go(&rte.functions)?,
            RTEKind::RteTablefunc => {
                if let Some(function) = &rte.tablefunc {
                    self.table_function(function);
                    self.go(function)?;
                }
            }
            RTEKind::RteValues => self.go(&rte.values_lists)?,
            RTEKind::RteGroup => self.go(&rte.groupexprs)?,
            _ => {}
        }
        self.go(&rte.security_quals)
    }
}

fn name_of(rte: &RangeTblEntry) -> String {
    rte.eref.as_ref().and_then(|a| a.aliasname.clone()).unwrap_or_default()
}
