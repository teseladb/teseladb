//! Translated from `transformColumnDefinition` and `generateSerialExtraStmts` of parser/parse_utilcmd.c of the reference (see
//! NOTICE): a column of a table, with the constraints and the sequence it brings.

use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_catalog::namespace::{
    adjust_persistence, range_var as names_to_range_var, range_var_creation_namespace,
};
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_class::{
    RELPERSISTENCE_PERMANENT, RELPERSISTENCE_TEMP, RELPERSISTENCE_UNLOGGED,
};
use teseladb_rel_core::ids::pg_type::{INT2OID, INT4OID, INT8OID};
use teseladb_rel_core::quote::quote_qualified_identifier;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::definitions::CommandFacts;
use teseladb_rel_nodes::{
    A_Const, AlterSeqStmt, AlterTableCmd, AlterTableStmt, AlterTableType, CoercionForm, ColumnDef,
    ConstrType, Constraint, CreateSeqStmt, DefElem, Node, ObjectType, TypeCast,
};

use super::attributes::{check_type, gather};
use super::table::Table;
use super::{not_null, option, type_name_of};
use crate::analyze::type_name::typename_type;
use crate::grammar::build::{func_call, range_var, system_func_name, system_type_name};

/// The integers whose value comes from a sequence.
fn serial_type(name: &str) -> Option<Oid> {
    match name {
        "smallserial" | "serial2" => Some(INT2OID),
        "serial" | "serial4" => Some(INT4OID),
        "bigserial" | "serial8" => Some(INT8OID),
        _ => None,
    }
}

/// What the constraints of a column have said so far.
#[derive(Default)]
struct Seen {
    nullable: bool,
    default: bool,
    identity: bool,
    generated: bool,
    /// Whether something asks for `NOT NULL` that nobody has written.
    need_not_null: bool,
    /// Whether its `NOT NULL` has to be inherited.
    inherited: bool,
    /// Its `NOT NULL`, by its place among those of the table.
    not_null: Option<usize>,
}

/// A sequence to be made for a column.
struct Sequence<'a> {
    of_type: Oid,
    options: Vec<Node>,
    for_identity: bool,
    column: &'a mut ColumnDef,
}

impl Table<'_> {
    /// Adds a column.
    pub fn add_column(&mut self, s: &mut Session, mut column: ColumnDef) -> SqlResult<()> {
        let serial = self.resolve_serial(&mut column)?;
        check_type(s, &self.p, &column)?;
        let mut seen = Seen::default();
        if let Some(of_type) = serial {
            let options = Vec::new();
            let sequence = Sequence { of_type, options, for_identity: false, column: &mut column };
            let (schema, name) = self.add_sequence(s, sequence, false)?;
            let default = next_value(s, schema.as_deref(), &name);
            column.constraints.push(default.into());
            seen.need_not_null = true;
            seen.inherited = true;
        }
        let constraints = gather(&self.p, std::mem::take(&mut column.constraints))?;
        seen.inherited |= constraints
            .iter()
            .any(|c| matches!(c.contype, ConstrType::ConstrIdentity | ConstrType::ConstrPrimary));
        for constraint in constraints {
            let location = constraint.location;
            self.add_to_column(s, &mut column, &mut seen, constraint)?;
            let both = match (seen.default, seen.identity, seen.generated) {
                (true, true, _) => "default and identity",
                (true, _, true) => "default and generation expression",
                (_, true, true) => "identity and generation expression",
                _ => continue,
            };
            return Err(self.in_column(&column, format!("both {both} specified for"), location));
        }
        // What is asked for and nobody wrote.
        if seen.need_not_null && !(seen.nullable && column.is_not_null) {
            column.is_not_null = true;
            self.not_nulls.push(not_null(name_of(&column)));
        }
        if !column.fdwoptions.is_empty() {
            let command = AlterTableCmd {
                subtype: AlterTableType::AtAlterColumnGenericOptions,
                name: column.colname.clone(),
                def: Some(Node::List(column.fdwoptions.clone())),
                ..AlterTableCmd::default()
            };
            let command = AlterTableStmt {
                relation: Some(Box::new(self.name.clone())),
                cmds: vec![command.into()],
                objtype: ObjectType::ObjectForeignTable,
                ..AlterTableStmt::default()
            };
            self.after.push(command.into());
        }
        self.columns.push(column);
        Ok(())
    }

    /// An error of the constraints of a column.
    fn in_column(&self, column: &ColumnDef, what: String, location: i32) -> SqlError {
        let message =
            format!("{what} column \"{}\" of table \"{}\"", name_of(column), self.relname());
        self.p.error(states::SYNTAX_ERROR, message, location)
    }

    fn null_conflict(&self, column: &ColumnDef, location: i32) -> SqlError {
        self.in_column(column, "conflicting NULL/NOT NULL declarations for".to_owned(), location)
    }

    /// Changes `serial` for its integer, which it gives.
    fn resolve_serial(&self, column: &mut ColumnDef) -> SqlResult<Option<Oid>> {
        let Some(name) = &mut column.type_name else { return Ok(None) };
        let [Node::String(word)] = &name.names[..] else { return Ok(None) };
        let Some(of_type) = serial_type(word).filter(|_| !name.pct_type) else { return Ok(None) };
        name.names = Vec::new();
        name.type_oid = of_type;
        if name.array_bounds.is_empty() {
            return Ok(Some(of_type));
        }
        let message = "array of serial is not implemented";
        Err(self.p.error(states::FEATURE_NOT_SUPPORTED, message, name.location))
    }

    /// Takes a constraint of a column.
    fn add_to_column(
        &mut self,
        s: &mut Session,
        column: &mut ColumnDef,
        seen: &mut Seen,
        mut constraint: Constraint,
    ) -> SqlResult<()> {
        use ConstrType::*;
        let at = constraint.location;
        match constraint.contype {
            ConstrNull => {
                if (seen.nullable && column.is_not_null) || seen.need_not_null {
                    return Err(self.null_conflict(column, at));
                }
                column.is_not_null = false;
                seen.nullable = true;
            }
            ConstrNotnull => self.add_not_null(column, seen, constraint)?,
            ConstrDefault => {
                if seen.default {
                    let what = "multiple default values specified for".to_owned();
                    return Err(self.in_column(column, what, at));
                }
                column.raw_default = constraint.raw_expr;
                seen.default = true;
            }
            ConstrIdentity => self.add_identity(s, column, seen, constraint)?,
            ConstrGenerated => {
                if self.is_typed {
                    let message = "generated columns are not supported on typed tables";
                    return Err(SqlError::unsupported(message));
                }
                if seen.generated {
                    let what = "multiple generation clauses specified for".to_owned();
                    return Err(self.in_column(column, what, at));
                }
                column.generated = constraint.generated_kind;
                column.raw_default = constraint.raw_expr;
                seen.generated = true;
            }
            ConstrCheck => self.checks.push(constraint),
            ConstrPrimary | ConstrUnique => {
                if constraint.contype == ConstrPrimary {
                    if seen.nullable && !column.is_not_null {
                        return Err(self.null_conflict(column, at));
                    }
                    seen.need_not_null = true;
                }
                if constraint.keys.is_empty() {
                    constraint.keys = vec![Node::string(name_of(column))];
                }
                self.add_key(constraint)?;
            }
            ConstrExclusion => {
                return Err(SqlError::internal("column exclusion constraints are not supported"));
            }
            ConstrForeign => {
                constraint.fk_attrs = vec![Node::string(name_of(column))];
                self.add_foreign_key(constraint)?;
            }
            // Those that `gather` has put in their constraint.
            ConstrAttrDeferrable
            | ConstrAttrNotDeferrable
            | ConstrAttrDeferred
            | ConstrAttrImmediate
            | ConstrAttrEnforced
            | ConstrAttrNotEnforced => {}
        }
        Ok(())
    }

    fn add_not_null(
        &mut self,
        column: &mut ColumnDef,
        seen: &mut Seen,
        mut constraint: Constraint,
    ) -> SqlResult<()> {
        self.check_not_null(&constraint)?;
        if seen.nullable && !column.is_not_null {
            return Err(self.null_conflict(column, constraint.location));
        }
        let name = name_of(column).to_owned();
        let conflict = || {
            let message = format!(
                "conflicting NO INHERIT declarations for not-null constraints on column \"{name}\""
            );
            Err(SqlError::new(states::SYNTAX_ERROR, message))
        };
        if seen.inherited && constraint.is_no_inherit {
            return conflict();
        }
        if !column.is_not_null {
            column.is_not_null = true;
            seen.nullable = true;
            seen.need_not_null = false;
            constraint.keys = vec![Node::string(&name)];
            seen.not_null = Some(self.not_nulls.len());
            self.not_nulls.push(constraint);
            return Ok(());
        }
        // Another one says the same: the name of any of them is good, if they do not have two.
        let Some(first) = seen.not_null.and_then(|i| self.not_nulls.get_mut(i)) else {
            return Ok(());
        };
        if let (Some(one), Some(other)) = (&first.conname, &constraint.conname)
            && one != other
        {
            let message =
                format!("conflicting not-null constraint names \"{one}\" and \"{other}\"");
            return Err(SqlError::internal(message));
        }
        if first.is_no_inherit != constraint.is_no_inherit {
            return conflict();
        }
        if first.conname.is_none() {
            first.conname = constraint.conname;
        }
        Ok(())
    }

    fn add_identity(
        &mut self,
        s: &mut Session,
        column: &mut ColumnDef,
        seen: &mut Seen,
        constraint: Constraint,
    ) -> SqlResult<()> {
        if self.is_typed {
            let message = "identity columns are not supported on typed tables";
            return Err(SqlError::unsupported(message));
        }
        if self.is_partition {
            let message = "identity columns are not supported on partitions";
            return Err(SqlError::unsupported(message));
        }
        let name = column.type_name.as_ref();
        let name = name.ok_or_else(|| SqlError::internal("an identity column has no type"))?;
        let of_type = typename_type(s, name, self.p.text)?.0.oid;
        if seen.identity {
            let what = "multiple identity specifications for".to_owned();
            return Err(self.in_column(column, what, constraint.location));
        }
        let sequence =
            Sequence { of_type, options: constraint.options, for_identity: true, column };
        self.add_sequence(s, sequence, false)?;
        column.identity = constraint.generated_when;
        seen.identity = true;
        if !seen.nullable {
            seen.need_not_null = true;
        } else if !column.is_not_null {
            return Err(self.null_conflict(column, constraint.location));
        }
        Ok(())
    }

    /// The commands that make the sequence of an identity column of a `LIKE`, of the type its options say.
    pub fn add_like_identity(
        &mut self,
        s: &mut Session,
        column: &mut ColumnDef,
        options: Vec<Node>,
    ) -> SqlResult<()> {
        let of_type = Oid::INVALID;
        self.add_sequence(s, Sequence { of_type, options, for_identity: true, column }, false)?;
        Ok(())
    }

    /// The same for a column the table has already, of its type.
    pub fn add_new_identity(
        &mut self,
        s: &mut Session,
        column: &mut ColumnDef,
        of_type: Oid,
        options: Vec<Node>,
    ) -> SqlResult<()> {
        self.add_sequence(s, Sequence { of_type, options, for_identity: true, column }, true)?;
        Ok(())
    }

    /// The commands that make the sequence of a column and give it to the column; what it returns is its schema and its name.
    /// A column that `exists` can have it at once.
    fn add_sequence(
        &mut self,
        s: &mut Session,
        sequence: Sequence<'_>,
        exists: bool,
    ) -> SqlResult<(Option<String>, String)> {
        let Sequence { of_type, options, for_identity, column } = sequence;
        let (mut options, named, logged) = self.split_options(options)?;
        let (schema, name) = self.sequence_name(s, column, named)?;
        let (relname, colname) = (self.relname().to_owned(), name_of(column).to_owned());
        s.notice(SqlError::message(
            Severity::Debug(1),
            states::SUCCESSFUL_COMPLETION,
            format!(
                "{} will create implicit sequence \"{name}\" for serial column \"{relname}.{colname}\"",
                self.command
            ),
        ));
        // It is as lasting as the table, unless the options say otherwise.
        let own = self.existing.as_ref().map_or(self.name.relpersistence, |r| r.persistence);
        let persistence = match logged {
            None => own,
            Some(option) if own == RELPERSISTENCE_TEMP => {
                let message = "cannot set logged status of a temporary sequence";
                let code = states::INVALID_TABLE_DEFINITION;
                return Err(self.p.error(code, message, option.location));
            }
            Some(option) if option.defname.as_deref() == Some("logged") => RELPERSISTENCE_PERMANENT,
            Some(_) => RELPERSISTENCE_UNLOGGED,
        };
        if of_type.is_valid() {
            options.insert(0, option("as", type_name_of(of_type, -1).into()));
        }
        let owner = match &self.existing {
            Some(table) => {
                use teseladb_rel_catalog::forms::{Form, PgClass};
                PgClass::of(&table.row)?.relowner
            }
            None => Oid::INVALID,
        };
        let place = range_var(schema.clone(), Some(name.clone()), -1);
        let made = teseladb_rel_nodes::RangeVar { relpersistence: persistence, ..place.clone() };
        column.identity_sequence = Some(Box::new(made.clone()));
        let create = CreateSeqStmt {
            sequence: Some(Box::new(made)),
            options,
            owner_id: owner,
            for_identity,
            if_not_exists: false,
        };
        self.before.push(create.into());
        let of = [schema.as_deref().unwrap_or_default(), &relname, &colname];
        let of = Node::List(of.into_iter().map(Node::string).collect());
        let own = AlterSeqStmt {
            sequence: Some(Box::new(place)),
            options: vec![option("owned_by", of)],
            for_identity,
            missing_ok: false,
        };
        let list = if exists { &mut self.before } else { &mut self.after };
        list.push(own.into());
        Ok((schema, name))
    }

    /// Takes out of the options of a sequence the two that are not of `CREATE SEQUENCE`: its name and whether it is logged.
    fn split_options(&self, options: Vec<Node>) -> SqlResult<Split> {
        let (mut named, mut logged) = (None, None);
        let mut rest = Vec::with_capacity(options.len());
        for node in options {
            let Node::DefElem(option) = node else {
                return Err(SqlError::internal("an option of a sequence is not one"));
            };
            let place = match option.defname.as_deref() {
                Some("sequence_name") => &mut named,
                Some("logged" | "unlogged") => &mut logged,
                _ => {
                    rest.push(Node::DefElem(option));
                    continue;
                }
            };
            if place.is_some() {
                let message = "conflicting or redundant options";
                return Err(self.p.error(states::SYNTAX_ERROR, message, option.location));
            }
            *place = Some(*option);
        }
        Ok((rest, named, logged))
    }

    fn sequence_name(
        &mut self,
        s: &mut Session,
        column: &ColumnDef,
        named: Option<DefElem>,
    ) -> SqlResult<(Option<String>, String)> {
        if let Some(option) = named {
            // The one of the options, which is how a dump keeps the names.
            let Some(Node::List(names)) = option.arg else {
                return Err(SqlError::internal("the name of a sequence is not one"));
            };
            let name = names_to_range_var(&names)?;
            let schema = match name.schemaname {
                Some(schema) => Some(schema),
                None => {
                    let schema = self.schema(s)?;
                    get_namespace_name(s, schema)?
                }
            };
            return Ok((schema, name.relname.unwrap_or_default()));
        }
        let schema = self.schema(s)?;
        if self.existing.is_none() {
            self.name.relpersistence = adjust_persistence(s, self.name.relpersistence, schema)?;
        }
        let free_name = s.slot::<CommandFacts>().free_name;
        let name = free_name(s, self.relname(), Some(name_of(column)), "seq", schema, false)?;
        Ok((get_namespace_name(s, schema)?, name))
    }

    /// The schema of the table.
    fn schema(&self, s: &mut Session) -> SqlResult<Oid> {
        match &self.existing {
            Some(table) => Ok(table.namespace),
            None => range_var_creation_namespace(s, &self.name),
        }
    }
}

/// The options for `CREATE SEQUENCE`, that of its name and that of whether it is logged.
type Split = (Vec<Node>, Option<DefElem>, Option<DefElem>);

pub(super) fn name_of(column: &ColumnDef) -> &str {
    column.colname.as_deref().unwrap_or_default()
}

/// `DEFAULT nextval('…')`.
fn next_value(s: &Session, schema: Option<&str>, name: &str) -> Constraint {
    let name = quote_qualified_identifier(s, schema, name);
    let name = A_Const { val: Node::String(name), isnull: false, location: -1 };
    let sequence = TypeCast {
        arg: Some(name.into()),
        type_name: Some(Box::new(system_type_name("regclass"))),
        location: -1,
    };
    let call = func_call(
        system_func_name("nextval"),
        vec![sequence.into()],
        CoercionForm::CoerceExplicitCall,
        -1,
    );
    Constraint {
        contype: ConstrType::ConstrDefault,
        location: -1,
        raw_expr: Some(call.into()),
        ..Constraint::default()
    }
}
