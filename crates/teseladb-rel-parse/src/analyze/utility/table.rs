//! Translated from `transformCreateStmt` and what it calls in parser/parse_utilcmd.c, and from `check_of_type` of
//! commands/tablecmds.c, of the reference (see NOTICE): `CREATE TABLE`.

use std::rc::Rc;

use teseladb_rel_catalog::dependency::check_membership;
use teseladb_rel_catalog::forms::PgType;
use teseladb_rel_catalog::lsyscache::{format_type_be, get_namespace_name};
use teseladb_rel_catalog::namespace::check_creation_namespace;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::typcache::rowtype_desc;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_class::{
    RELATION_RELATION_ID, RELKIND_COMPOSITE_TYPE, RELPERSISTENCE_TEMP,
};
use teseladb_rel_core::ids::pg_type::TYPTYPE_COMPOSITE;
use teseladb_rel_core::{Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    AlterTableCmd, AlterTableStmt, AlterTableType, ColumnDef, ConstrType, Constraint,
    CreateForeignTableStmt, CreateStmt, Node, ObjectType, RangeVar, TableLikeClause, TypeName,
};

use super::column::name_of;
use super::column_def;
use crate::analyze::state::ParseState;
use crate::analyze::type_name::typename_type;

/// What is gathered from the elements of a table while its command is analysed (`CreateStmtContext`).
pub(super) struct Table<'a> {
    /// The analysis of its expressions.
    pub p: ParseState<'a>,
    /// The command, for the messages.
    pub command: &'static str,
    /// The table.
    pub name: RangeVar,
    /// The table when it exists already.
    pub existing: Option<Rc<Relation>>,
    /// Those it inherits from.
    pub parents: Vec<Node>,
    /// Whether it is a foreign table.
    pub is_foreign: bool,
    /// Whether it is partitioned.
    pub is_partitioned: bool,
    /// Whether it is a partition.
    pub is_partition: bool,
    /// Whether its columns are those of a type.
    pub is_typed: bool,
    /// Its columns.
    pub columns: Vec<ColumnDef>,
    /// Its `CHECK` constraints.
    pub checks: Vec<Constraint>,
    /// Its `NOT NULL` constraints.
    pub not_nulls: Vec<Constraint>,
    /// Its foreign keys.
    pub foreign_keys: Vec<Constraint>,
    /// Its constraints that need an index.
    pub keys: Vec<Constraint>,
    /// What is left of its `LIKE`, for when the table is made.
    pub likes: Vec<TableLikeClause>,
    /// The commands to run before.
    pub before: Vec<Node>,
    /// The commands to run after.
    pub after: Vec<Node>,
}

impl<'a> Table<'a> {
    pub fn new(p: ParseState<'a>, command: &'static str, name: RangeVar) -> Table<'a> {
        Table {
            p,
            command,
            name,
            existing: None,
            parents: Vec::new(),
            is_foreign: false,
            is_partitioned: false,
            is_partition: false,
            is_typed: false,
            columns: Vec::new(),
            checks: Vec::new(),
            not_nulls: Vec::new(),
            foreign_keys: Vec::new(),
            keys: Vec::new(),
            likes: Vec::new(),
            before: Vec::new(),
            after: Vec::new(),
        }
    }

    /// Its name without its schema.
    pub fn relname(&self) -> &str {
        self.name.relname.as_deref().unwrap_or_default()
    }

    /// Something a foreign table cannot have.
    fn not_foreign(&self, what: &str, location: i32) -> SqlResult<()> {
        if !self.is_foreign {
            return Ok(());
        }
        let message = format!("{what} constraints are not supported on foreign tables");
        Err(self.p.error(states::FEATURE_NOT_SUPPORTED, message, location))
    }

    /// A constraint that needs an index.
    pub fn add_key(&mut self, constraint: Constraint) -> SqlResult<()> {
        let what = match constraint.contype {
            ConstrType::ConstrPrimary => "primary key",
            ConstrType::ConstrUnique => "unique",
            _ => "exclusion",
        };
        self.not_foreign(what, constraint.location)?;
        self.keys.push(constraint);
        Ok(())
    }

    /// A foreign key.
    pub fn add_foreign_key(&mut self, constraint: Constraint) -> SqlResult<()> {
        self.not_foreign("foreign key", constraint.location)?;
        self.foreign_keys.push(constraint);
        Ok(())
    }

    /// Fails for a `NOT NULL` that is not inherited in a partitioned table.
    pub fn check_not_null(&self, constraint: &Constraint) -> SqlResult<()> {
        if self.is_partitioned && constraint.is_no_inherit {
            let message = "not-null constraints on partitioned tables cannot be NO INHERIT";
            return Err(SqlError::unsupported(message));
        }
        Ok(())
    }

    /// `transformTableConstraint`: a constraint written apart from the columns.
    pub fn add_constraint(&mut self, constraint: Constraint) -> SqlResult<()> {
        use ConstrType::*;
        match constraint.contype {
            ConstrPrimary | ConstrUnique | ConstrExclusion => self.add_key(constraint)?,
            ConstrCheck => self.checks.push(constraint),
            ConstrNotnull => {
                self.check_not_null(&constraint)?;
                self.not_nulls.push(constraint);
            }
            ConstrForeign => self.add_foreign_key(constraint)?,
            other => {
                let message = format!("invalid context for constraint type {}", other as i32);
                return Err(SqlError::internal(message));
            }
        }
        Ok(())
    }

    /// `transformOfType`: the columns of the type of the table.
    fn add_type(&mut self, s: &mut Session, name: &mut TypeName) -> SqlResult<()> {
        let (form, _) = typename_type(s, name, self.p.text)?;
        check_of_type(s, &form)?;
        name.type_oid = form.oid;
        let desc = rowtype_desc(s, form.oid, -1)?;
        for a in desc.attributes.iter().filter(|a| !a.dropped) {
            let made = column_def(&a.name, a.type_oid, a.type_mod, a.collation);
            self.columns.push(ColumnDef { is_from_type: true, ..made });
        }
        Ok(())
    }

    /// Notes that a column with a `NOT NULL` of the table has it.
    fn mark_not_nulls(&mut self) {
        for constraint in &self.not_nulls {
            let Some(name) = constraint.keys.first().and_then(Node::as_string) else { continue };
            if let Some(column) = self.columns.iter_mut().find(|c| name_of(c) == name) {
                column.is_not_null = true;
            }
        }
    }
}

/// `transformCheckConstraints` and the start of `transformFKConstraints`: a table with no rows has none to look at.
pub(super) fn skip_validation(constraints: &mut [Constraint]) {
    for constraint in constraints {
        constraint.skip_validation = true;
        constraint.initially_valid = constraint.is_enforced;
    }
}

/// The step of an `ALTER TABLE` that adds a constraint.
pub(super) fn add_constraint_step(constraint: Constraint) -> Node {
    AlterTableCmd {
        subtype: AlterTableType::AtAddConstraint,
        def: Some(constraint.into()),
        ..AlterTableCmd::default()
    }
    .into()
}

/// Fails for a type that is not a composite one made with `CREATE TYPE`.
pub fn check_of_type(s: &mut Session, form: &PgType) -> SqlResult<()> {
    let name = format_type_be(s, form.oid)?;
    if form.typtype != TYPTYPE_COMPOSITE {
        let message = format!("type {name} is not a composite type");
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message));
    }
    if s.relation(form.typrelid)?.kind == RELKIND_COMPOSITE_TYPE {
        return Ok(());
    }
    let message = format!("type {name} is the row type of another table");
    Err(SqlError::new(states::WRONG_OBJECT_TYPE, message)
        .detail("A typed table must use a stand-alone composite type created with CREATE TYPE."))
}

/// `CREATE TABLE`, for `Definitions::create_table`.
pub(super) fn create_table(s: &mut Session, stmt: &CreateStmt, text: &str) -> SqlResult<Vec<Node>> {
    create(s, stmt.clone(), text, false, Node::from)
}

/// `CREATE FOREIGN TABLE`, for `Definitions::create_foreign_table`.
pub(super) fn create_foreign_table(
    s: &mut Session,
    stmt: &CreateForeignTableStmt,
    text: &str,
) -> SqlResult<Vec<Node>> {
    let CreateForeignTableStmt { base, servername, options } = stmt.clone();
    create(s, base, text, true, |base| CreateForeignTableStmt { base, servername, options }.into())
}

fn create(
    s: &mut Session,
    mut stmt: CreateStmt,
    text: &str,
    is_foreign: bool,
    whole: impl FnOnce(CreateStmt) -> Node,
) -> SqlResult<Vec<Node>> {
    let p = ParseState { text: Some(text), ..ParseState::default() };
    let name = stmt.relation.take().ok_or_else(|| SqlError::internal("a table has no name"))?;
    let mut name = *name;
    let at = name.location;
    let found = check_creation_namespace(s, &mut name, 0).map_err(|e| p.called_at(e, at))?;
    let (schema, existing) = found;
    if stmt.if_not_exists && existing.is_valid() {
        // In the script of an extension it has to be of that extension.
        check_membership(s, ObjectAddress::new(RELATION_RELATION_ID, existing))?;
        let relname = name.relname.as_deref().unwrap_or_default();
        let message = format!("relation \"{relname}\" already exists, skipping");
        s.notice(SqlError::message(Severity::Notice, states::DUPLICATE_TABLE, message));
        return Ok(Vec::new());
    }
    // The commands around it find the table in its schema, whatever the search path is then.
    if name.schemaname.is_none() && name.relpersistence != RELPERSISTENCE_TEMP {
        name.schemaname = get_namespace_name(s, schema)?;
    }
    let command = if is_foreign { "CREATE FOREIGN TABLE" } else { "CREATE TABLE" };
    let mut table = Table {
        parents: stmt.inh_relations.clone(),
        is_foreign,
        is_partitioned: stmt.partspec.is_some(),
        is_partition: stmt.partbound.is_some(),
        is_typed: stmt.of_typename.is_some(),
        ..Table::new(p, command, name)
    };
    if let Some(name) = &mut stmt.of_typename {
        table.add_type(s, name)?;
    }
    if table.is_partitioned && !table.parents.is_empty() && !table.is_partition {
        let message = "cannot create partitioned table as inheritance child";
        return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, message));
    }
    for element in std::mem::take(&mut stmt.table_elts) {
        match element {
            Node::ColumnDef(column) => table.add_column(s, *column)?,
            Node::Constraint(constraint) => table.add_constraint(*constraint)?,
            Node::TableLikeClause(like) => table.add_like(s, *like)?,
            other => {
                let message = format!("unrecognized node type: {}", other.tag());
                return Err(SqlError::internal(message));
            }
        }
    }
    table.mark_not_nulls();
    // What the columns leave for after goes after the indexes.
    let last = std::mem::take(&mut table.after);
    let indexes = table.make_indexes(s)?;
    if !is_foreign {
        skip_validation(&mut table.checks);
    }
    skip_validation(&mut table.foreign_keys);
    let relation = Some(Box::new(table.name));
    let foreign_keys = AlterTableStmt {
        relation: relation.clone(),
        cmds: table.foreign_keys.into_iter().map(add_constraint_step).collect(),
        objtype: ObjectType::ObjectTable,
        ..AlterTableStmt::default()
    };
    stmt.relation = relation;
    stmt.table_elts = table.columns.into_iter().map(Node::from).collect();
    stmt.constraints = table.checks.into_iter().map(Node::from).collect();
    stmt.nnconstraints = table.not_nulls.into_iter().map(Node::from).collect();
    let mut steps = table.before;
    steps.push(whole(stmt));
    steps.extend(indexes.into_iter().map(Node::from));
    // The LIKE come after the indexes, so that theirs do not take the names of these, and before the foreign keys, which
    // can need them.
    steps.extend(table.likes.into_iter().map(Node::from));
    if !foreign_keys.cmds.is_empty() {
        steps.push(foreign_keys.into());
    }
    steps.extend(last);
    Ok(steps)
}
