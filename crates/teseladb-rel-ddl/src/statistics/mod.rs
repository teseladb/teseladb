//! Translated from commands/statscmds.c of the reference (see NOTICE): the statistics over several columns of a table.

#[cfg(test)]
mod tests;

use teseladb_rel_catalog::acl::{AclResult, denied, owner_check, relation_kind};
use teseladb_rel_catalog::dependency::{
    DependencyType, check_types_of_expression, record, record_on_single_relation, record_owner,
};
use teseladb_rel_catalog::forms::{
    Form, PgAttribute, PgClass, PgNamespace, PgStatisticExt, PgStatisticExtData, Vector,
};
use teseladb_rel_catalog::lsyscache::{format_type_be, get_attgenerated, get_attname, get_oid};
use teseladb_rel_catalog::namespace::{
    Lookup, QualifiedName, creation_namespace, name_list_to_string, qualified_name, range_var_relid,
};
use teseladb_rel_catalog::object::address::relkind_not_supported;
use teseladb_rel_catalog::object::{ObjectAddress, Search, object_address};
use teseladb_rel_catalog::{is_system_class, lock, typcache};
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL;
use teseladb_rel_core::ids::pg_class::{
    RELKIND_FOREIGN_TABLE, RELKIND_MATVIEW, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION,
};
use teseladb_rel_core::ids::pg_statistic_ext::{
    self, STATS_EXT_DEPENDENCIES, STATS_EXT_EXPRESSIONS, STATS_EXT_MCV, STATS_EXT_NDISTINCT,
};
use teseladb_rel_core::ids::pg_statistic_ext_data;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::definitions::Definitions;
use teseladb_rel_nodes::{
    AlterStatsStmt, Bitmapset, CreateStatsStmt, Node, ObjectType, StatsElem, Var,
};
use teseladb_rel_parse::analyze::attribute_type::check_attribute_type;
use teseladb_rel_plan::util::expr::{expr_collation, expr_type};
use teseladb_rel_plan::util::make::column_var;
use teseladb_rel_plan::util::var::{FIRST_LOW_INVALID_ATTRIBUTE, pull_varattnos};

use crate::alter_table::statistics_target;
use crate::comment::set_comment;
use crate::names::{NAME_MAX, clip, make_object_name};
use crate::rows::{add, cached, class, erase, new_oid, save};
use crate::schema::can_create_in;

/// The most columns and expressions of some statistics: `STATS_MAX_DIMENSIONS`.
const MOST: usize = 8;

fn system_column() -> SqlError {
    SqlError::unsupported("statistics creation on system columns is not supported")
}

fn repeated(what: &str) -> SqlError {
    let text = format!("duplicate {what} in statistics definition");
    SqlError::new(states::DUPLICATE_COLUMN, text)
}

/// `CREATE STATISTICS`. `None` when they were there.
pub(crate) fn create_statistics(
    s: &mut Session,
    stmt: &CreateStatsStmt,
    text: &str,
) -> SqlResult<Option<ObjectAddress>> {
    let [relation] = &stmt.relations[..] else {
        let text = "only a single relation is allowed in CREATE STATISTICS";
        return Err(SqlError::unsupported(text));
    };
    let Node::RangeVar(relation) = relation else {
        let text = "CREATE STATISTICS only supports relation names in the FROM clause";
        return Err(SqlError::unsupported(text));
    };
    let how = Lookup { lock: lock::SHARE_UPDATE_EXCLUSIVE, ..Lookup::default() };
    let table = range_var_relid(s, relation, how, None)?;
    let analyse = s.slot::<Definitions>().statistics;
    let ready = analyse(s, table, stmt, text)?;
    define_statistics(s, table, &ready, true)
}

/// Makes statistics that are analysed already: `CreateStatistics`.
pub(crate) fn define_statistics(
    s: &mut Session,
    table: Oid,
    stmt: &CreateStatsStmt,
    check_rights: bool,
) -> SqlResult<Option<ObjectAddress>> {
    let owner = if stmt.owner.is_valid() { stmt.owner } else { s.user };
    s.txn().lock_table(s, table, lock::SHARE_UPDATE_EXCLUSIVE, WaitPolicy::Block)?;
    let of = class(s, table)?;
    check_table(s, &of, check_rights.then_some(owner))?;
    let (name, schema) = if stmt.defnames.is_empty() {
        (free_name(s, &of, &stmt.exprs)?, of.relnamespace)
    } else {
        let QualifiedName { schema, name } = qualified_name(s, &stmt.defnames)?;
        (name, creation_namespace(s, schema.as_deref())?)
    };
    if check_rights {
        can_create_in(s, schema)?;
    }
    if named(s, &name, schema)?.is_valid() {
        let text = format!("statistics object \"{name}\" already exists");
        if stmt.if_not_exists {
            let text = format!("{text}, skipping");
            s.notice(SqlError::message(Severity::Notice, states::DUPLICATE_OBJECT, text));
            return Ok(None);
        }
        return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
    }
    let over = Over::of(s, table, &stmt.exprs)?;
    let kinds = over.kinds(stmt)?;
    let Over { columns, expressions } = over.without_repeated()?;
    let oid = new_oid::<PgStatisticExt>(s)?;
    let expressions = (!expressions.is_empty()).then_some(Node::List(expressions));
    let form = PgStatisticExt {
        oid,
        stxrelid: table,
        stxname: clip(&name, NAME_MAX).to_owned(),
        stxnamespace: schema,
        stxowner: owner,
        stxkeys: Vector(columns.clone()),
        stxstattarget: None,
        stxkind: kinds,
        stxexprs: expressions.as_ref().map(teseladb_rel_nodes::to_text),
    };
    add(s, &form)?;
    let itself = ObjectAddress::new(PgStatisticExt::CATALOG, oid);
    if check_rights && let Some(expressions) = &expressions {
        let user = s.user;
        check_types_of_expression(s, expressions, table, user)?;
    }
    depend(s, itself, &form, expressions.as_ref())?;
    if stmt.stxcomment.is_some() {
        set_comment(s, itself, stmt.stxcomment.as_deref())?;
    }
    Ok(Some(itself))
}

/// Records what some statistics need.
fn depend(
    s: &mut Session,
    itself: ObjectAddress,
    form: &PgStatisticExt,
    expressions: Option<&Node>,
) -> SqlResult<()> {
    let table = form.stxrelid;
    let of_table = ObjectAddress::new(PgClass::CATALOG, table);
    // They go with any of their columns, and with the table when they have none.
    let mut on = Vec::new();
    for number in &form.stxkeys.0 {
        on.push(ObjectAddress { sub: i32::from(*number), ..of_table });
    }
    if on.is_empty() {
        on.push(of_table);
    }
    for one in on {
        record(s, itself, one, DependencyType::Auto)?;
    }
    if let Some(expressions) = expressions {
        let (how, own) = (DependencyType::Normal, DependencyType::Auto);
        record_on_single_relation(s, itself, expressions, table, how, own, false)?;
    }
    let schema = ObjectAddress::new(PgNamespace::CATALOG, form.stxnamespace);
    record(s, itself, schema, DependencyType::Normal)?;
    record_owner(s, itself.catalog, itself.object, form.stxowner)
}

/// That a relation can have statistics, made by this role when its rights are looked at.
fn check_table(s: &mut Session, of: &PgClass, owner: Option<Oid>) -> SqlResult<()> {
    let name = &of.relname;
    if !matches!(
        of.relkind,
        RELKIND_RELATION | RELKIND_MATVIEW | RELKIND_FOREIGN_TABLE | RELKIND_PARTITIONED_TABLE
    ) {
        let text = format!("cannot define statistics for relation \"{name}\"");
        let error = SqlError::new(states::WRONG_OBJECT_TYPE, text);
        return Err(error.detail(relkind_not_supported(of.relkind)));
    }
    if let Some(owner) = owner
        && !owner_check(s, PgClass::CATALOG, of.oid, owner)?
    {
        return Err(denied(AclResult::NotOwner, relation_kind(of.relkind), name));
    }
    if is_system_class(of) && !s.guc.on("allow_system_table_mods", false) {
        let text = format!("permission denied: \"{name}\" is a system catalog");
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text));
    }
    Ok(())
}

/// What some statistics are over.
#[derive(Default)]
struct Over {
    columns: Vec<i16>,
    expressions: Vec<Node>,
}

impl Over {
    fn of(s: &mut Session, table: Oid, elements: &[Node]) -> SqlResult<Over> {
        if elements.len() > MOST {
            let text = format!("cannot have more than {MOST} columns in statistics");
            return Err(SqlError::new(states::TOO_MANY_COLUMNS, text));
        }
        let mut over = Over::default();
        for element in elements {
            let Node::StatsElem(element) = element else {
                let text = format!("unrecognized node type: {}", element.tag());
                return Err(SqlError::internal(text));
            };
            over.add(s, table, element, elements.len() > 1)?;
        }
        if elements.len() < 2 && over.expressions.len() != 1 {
            let text = "cannot create extended statistics on a single non-virtual column";
            return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, text).detail(
                "Univariate statistics are already built for each individual non-virtual table column.",
            ));
        }
        Ok(over)
    }

    /// Adds an element. With `several` its values have to have an order.
    fn add(
        &mut self,
        s: &mut Session,
        table: Oid,
        element: &StatsElem,
        several: bool,
    ) -> SqlResult<()> {
        if let Some(name) = &element.name {
            let Some(row) = s.lookup(CacheId::Attname, &[table.into(), name.as_str().into()])?
            else {
                let text = format!("column \"{name}\" does not exist");
                return Err(SqlError::new(states::UNDEFINED_COLUMN, text));
            };
            let c = PgAttribute::of(&row)?;
            let var = column_var(1, c.attnum, (c.atttypid, c.atttypmod, c.attcollation));
            let is_virtual = c.attgenerated == ATTRIBUTE_GENERATED_VIRTUAL;
            return self.column(
                s,
                name,
                (c.attnum, c.atttypid),
                several,
                is_virtual.then_some(var),
            );
        }
        let expression = teseladb_rel_nodes::typing::need(element.expr.as_ref())?;
        if let Node::Var(var) = expression {
            return self.parenthesized(s, table, var, several);
        }
        let mut used = Bitmapset::default();
        pull_varattnos(expression, 1, &mut used)?;
        if used.iter().any(|n| n as i32 + FIRST_LOW_INVALID_ATTRIBUTE <= 0) {
            return Err(system_column());
        }
        let of = expr_type(s, expression)?;
        check_attribute_type(s, None, of, expr_collation(expression)?, &mut Vec::new(), 0)?;
        if several {
            has_order(s, of, || "this expression".to_owned())?;
        }
        self.expressions.push(expression.clone());
        Ok(())
    }

    fn parenthesized(
        &mut self,
        s: &mut Session,
        table: Oid,
        var: &Var,
        several: bool,
    ) -> SqlResult<()> {
        if var.varattno <= 0 {
            return Err(system_column());
        }
        let name = get_attname(s, table, var.varattno, false)?.unwrap_or_default();
        let is_virtual = get_attgenerated(s, table, var.varattno)? == ATTRIBUTE_GENERATED_VIRTUAL;
        let instead = is_virtual.then(|| var.clone().into());
        self.column(s, &name, (var.varattno, var.vartype), several, instead)
    }

    /// Adds a column, or the expression that stands for one whose values are not kept.
    fn column(
        &mut self,
        s: &mut Session,
        name: &str,
        (number, of): (i16, Oid),
        several: bool,
        instead: Option<Node>,
    ) -> SqlResult<()> {
        if number <= 0 {
            return Err(system_column());
        }
        if several {
            has_order(s, of, || format!("column \"{name}\""))?;
        }
        match instead {
            Some(expression) => self.expressions.push(expression),
            None => self.columns.push(number),
        }
        Ok(())
    }

    /// The kinds of statistics that are made.
    fn kinds(&self, stmt: &CreateStatsStmt) -> SqlResult<Vec<u8>> {
        if stmt.exprs.len() == 1 && !stmt.stat_types.is_empty() {
            let text = "cannot specify statistics kinds when building univariate statistics";
            return Err(SqlError::unsupported(text));
        }
        let all = [STATS_EXT_NDISTINCT, STATS_EXT_DEPENDENCIES, STATS_EXT_MCV];
        let mut asked = Vec::new();
        for kind in &stmt.stat_types {
            asked.push(match kind.as_string().unwrap_or_default() {
                "ndistinct" => STATS_EXT_NDISTINCT,
                "dependencies" => STATS_EXT_DEPENDENCIES,
                "mcv" => STATS_EXT_MCV,
                other => {
                    let text = format!("unrecognized statistics kind \"{other}\"");
                    return Err(SqlError::new(states::SYNTAX_ERROR, text));
                }
            });
        }
        let every = asked.is_empty() && stmt.exprs.len() > 1;
        let mut kinds: Vec<u8> =
            all.into_iter().filter(|kind| every || asked.contains(kind)).collect();
        if !self.expressions.is_empty() {
            kinds.push(STATS_EXT_EXPRESSIONS);
        }
        Ok(kinds)
    }

    /// The columns in order, once it is seen that nothing is there twice.
    fn without_repeated(self) -> SqlResult<Over> {
        let Over { mut columns, expressions } = self;
        columns.sort_unstable();
        if columns.windows(2).any(|two| two[0] == two[1]) {
            return Err(repeated("column name"));
        }
        for (n, expression) in expressions.iter().enumerate() {
            if expressions[..n].contains(expression) {
                return Err(repeated("expression"));
            }
        }
        Ok(Over { columns, expressions })
    }
}

fn has_order(s: &mut Session, of: Oid, what: impl Fn() -> String) -> SqlResult<()> {
    if typcache::lookup(s, of)?.lt_opr.is_valid() {
        return Ok(());
    }
    let text = format!("cannot create multivariate statistics on {}", what());
    let of = format_type_be(s, of)?;
    let detail = format!("The type {of} has no default btree operator class.");
    Err(SqlError::unsupported(text).detail(detail))
}

fn named(s: &mut Session, name: &str, schema: Oid) -> SqlResult<Oid> {
    get_oid(s, CacheId::Statextnamensp, &[name.into(), schema.into()])
}

/// A name for statistics that have none: `ChooseExtendedStatisticName`.
fn free_name(s: &mut Session, of: &PgClass, over: &[Node]) -> SqlResult<String> {
    let mut second = String::new();
    for element in over {
        let Node::StatsElem(element) = element else { continue };
        if !second.is_empty() {
            second.push('_');
        }
        second.push_str(element.name.as_deref().unwrap_or("expr"));
        if second.len() > NAME_MAX {
            break;
        }
    }
    let mut label = "stat".to_owned();
    let mut pass = 0;
    loop {
        let name = make_object_name(&of.relname, Some(&second), Some(&label));
        if !named(s, &name, of.relnamespace)?.is_valid() {
            return Ok(name);
        }
        pass += 1;
        label = format!("stat{pass}");
    }
}

/// `ALTER STATISTICS … SET STATISTICS`: `AlterStatistics`. `None` when they are not there and may not be.
pub(crate) fn alter_statistics(
    s: &mut Session,
    stmt: &AlterStatsStmt,
) -> SqlResult<Option<ObjectAddress>> {
    let target = statistics_target(s, stmt.stxstattarget.as_ref())?;
    let kind = ObjectType::ObjectStatisticExt;
    let names = Node::List(stmt.defnames.clone());
    let how = Search { lock: lock::SHARE_UPDATE_EXCLUSIVE, missing_ok: stmt.missing_ok };
    let itself = object_address(s, kind, &names, how)?.address;
    if !itself.object.is_valid() {
        let QualifiedName { schema, name } = qualified_name(s, &stmt.defnames)?;
        let name = schema.map_or(name.clone(), |schema| format!("{schema}.{name}"));
        let text = format!("statistics object \"{name}\" does not exist, skipping");
        s.notice(SqlError::notice(text));
        return Ok(None);
    }
    let mut form = row(s, itself.object)?;
    let user = s.user;
    if !owner_check(s, PgStatisticExt::CATALOG, itself.object, user)? {
        return Err(denied(AclResult::NotOwner, kind, &name_list_to_string(&stmt.defnames)));
    }
    form.stxstattarget = target;
    save(s, &form)?;
    Ok(Some(itself))
}

fn row(s: &mut Session, oid: Oid) -> SqlResult<PgStatisticExt> {
    cached(s, CacheId::Statextoid, &[oid.into()], &format!("statistics object {oid}"))
}

/// Takes away the statistics of an object, with what they say: `RemoveStatisticsById`.
pub(crate) fn drop_statistics(s: &mut Session, oid: Oid) -> SqlResult<()> {
    let table = relation_of(s, oid)?;
    // Nobody takes the same rows away meanwhile.
    s.txn().lock_table(s, table, lock::SHARE_UPDATE_EXCLUSIVE, WaitPolicy::Block)?;
    let data = PgStatisticExtData::CATALOG;
    erase(s, data, &[(pg_statistic_ext_data::STXOID, oid.into())])?;
    erase(s, PgStatisticExt::CATALOG, &[(pg_statistic_ext::OID, oid.into())])?;
    Ok(())
}

/// The table some statistics are of: `StatisticsGetRelation`.
pub(crate) fn relation_of(s: &mut Session, oid: Oid) -> SqlResult<Oid> {
    row(s, oid).map(|form| form.stxrelid)
}
