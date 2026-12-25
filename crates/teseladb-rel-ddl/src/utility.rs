//! Translated from ProcessUtilitySlow of tcop/utility.c of the reference (see NOTICE): the commands of this crate.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_rel_catalog::events::CommandWatch;
use teseladb_rel_catalog::forms::{Form, PgClass};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_class::{RELKIND_FOREIGN_TABLE, RELKIND_RELATION};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::definitions::Definitions;
use teseladb_rel_nodes::hooks::{CommandTag, OutsideBlocks};
use teseladb_rel_nodes::pipeline::{Collect, Dest, Params, Pipeline, TopLevel, UtilityResult};
use teseladb_rel_nodes::{CmdType, DefineStmt, Node, ObjectType, PlannedStmt, PlannedStmtOrigin};

use teseladb_rel_lang::event_trigger::{alter_table_end, alter_table_start};

use crate::alter_table::alter_table;
use crate::{
    access_method, acl, aggregate, alter, collation, comment, conversion, database, drop,
    extension, foreign, index, opclass, operator, publication, reloptions, role, rule, schema,
    sec_label, sequence, statistics, table, tablespace, text_search, types, view,
};

/// What a command did, for the event triggers.
enum Done {
    /// It already told of it, or there is nothing to tell.
    Told,
    /// An object, and another it is said with.
    Object(ObjectAddress, ObjectAddress),
}

impl From<ObjectAddress> for Done {
    fn from(object: ObjectAddress) -> Done {
        Done::Object(object, ObjectAddress::default())
    }
}

/// Runs a command that defines objects: this is the stage [`Pipeline::utility`] of the session for them.
pub fn process_utility(
    s: &mut Session,
    plan: &PlannedStmt,
    text: &str,
    _: Params,
    _: &mut dyn Dest,
) -> SqlResult<UtilityResult> {
    let top = std::mem::take(&mut s.slot::<TopLevel>().0);
    s.check_stack()?;
    let command =
        plan.utility_stmt.as_ref().ok_or_else(|| SqlError::internal("a command is empty"))?;
    if let Done::Object(object, other) = run(s, plan, command, text, top)?
        && let Some(collect) = s.slot::<CommandWatch>().collect
    {
        collect(s, object, other, command)?;
    }
    let tag = s.slot::<CommandTag>().0;
    Ok(UtilityResult { tag: tag(command).to_owned() })
}

fn run(
    s: &mut Session,
    plan: &PlannedStmt,
    command: &Node,
    text: &str,
    top: bool,
) -> SqlResult<Done> {
    let relation = |oid: Oid| Done::from(ObjectAddress::new(PgClass::CATALOG, oid));
    Ok(match command {
        Node::CreateSchemaStmt(stmt) => {
            schema::create_schema(s, stmt, text)?;
            Done::Told
        }
        Node::CreateStmt(stmt) => {
            let analyse = s.slot::<Definitions>().create_table;
            let steps = analyse(s, stmt, text)?;
            create_table(s, steps, text)?;
            Done::Told
        }
        Node::CreateForeignTableStmt(stmt) => {
            let analyse = s.slot::<Definitions>().create_foreign_table;
            let steps = analyse(s, stmt, text)?;
            create_table(s, steps, text)?;
            Done::Told
        }
        Node::CreateFdwStmt(stmt) => foreign::create_wrapper(s, stmt, text)?.into(),
        Node::AlterFdwStmt(stmt) => foreign::alter_wrapper(s, stmt, text)?.into(),
        Node::CreateForeignServerStmt(stmt) => {
            foreign::create_server(s, stmt)?.map_or(Done::Told, Done::from)
        }
        Node::AlterForeignServerStmt(stmt) => foreign::alter_server(s, stmt)?.into(),
        Node::CreateUserMappingStmt(stmt) => {
            foreign::create_mapping(s, stmt)?.map_or(Done::Told, Done::from)
        }
        Node::AlterUserMappingStmt(stmt) => foreign::alter_mapping(s, stmt)?.into(),
        Node::DropUserMappingStmt(stmt) => {
            foreign::drop_mapping(s, stmt)?;
            Done::Told
        }
        Node::ImportForeignSchemaStmt(stmt) => {
            foreign::import_schema(s, stmt)?;
            Done::Told
        }
        Node::AlterTableStmt(stmt) => {
            alter_table(s, stmt, text, top)?;
            Done::Told
        }
        Node::TruncateStmt(stmt) => {
            table::truncate(s, stmt)?;
            Done::Told
        }
        Node::ViewStmt(stmt) => {
            let at = (plan.stmt_location, plan.stmt_len);
            alter_table_start(s, command);
            let made = view::create_view(s, stmt, text, at)?;
            alter_table_end(s);
            relation(made)
        }
        Node::IndexStmt(stmt) => index::create_index(s, stmt, text, top)?.into(),
        Node::ReindexStmt(stmt) => {
            index::reindex(s, stmt, command, text, top)?;
            Done::Told
        }
        Node::CreateSeqStmt(stmt) => relation(sequence::create_sequence(s, stmt, text)?),
        Node::AlterSeqStmt(stmt) => relation(sequence::alter_sequence(s, stmt, text)?),
        Node::CreateExtensionStmt(stmt) => extension::create_extension(s, stmt, text)?.into(),
        Node::AlterExtensionStmt(stmt) => extension::update_extension(s, stmt, text)?.into(),
        Node::AlterExtensionContentsStmt(stmt) => {
            let (extension, object) = extension::change_contents(s, stmt)?;
            Done::Object(extension, object)
        }
        Node::CompositeTypeStmt(stmt) => types::create_composite(s, stmt)?.into(),
        Node::CreateEnumStmt(stmt) => types::create_enum(s, stmt)?.into(),
        Node::CreateRangeStmt(stmt) => types::create_range(s, stmt, text)?.into(),
        Node::AlterEnumStmt(stmt) => types::alter_enum(s, stmt)?.into(),
        Node::CreateDomainStmt(stmt) => types::create_domain(s, stmt, text)?.into(),
        Node::AlterDomainStmt(stmt) => {
            let (domain, constraint) = types::alter_domain(s, stmt)?;
            Done::Object(domain, constraint)
        }
        Node::AlterTypeStmt(stmt) => types::alter_type(s, stmt)?.into(),
        Node::CreateStatsStmt(stmt) => {
            statistics::create_statistics(s, stmt, text)?.map_or(Done::Told, Done::from)
        }
        Node::AlterStatsStmt(stmt) => {
            statistics::alter_statistics(s, stmt)?.map_or(Done::Told, Done::from)
        }
        Node::CreateConversionStmt(stmt) => conversion::create_conversion(s, stmt)?.into(),
        Node::CreateAmStmt(stmt) => access_method::create_access_method(s, stmt)?.into(),
        Node::CreateOpClassStmt(stmt) => opclass::define_class(s, stmt)?.into(),
        Node::CreateOpFamilyStmt(stmt) => opclass::define_family(s, stmt)?.into(),
        Node::AlterOpFamilyStmt(stmt) => opclass::alter_family(s, stmt)?.into(),
        Node::AlterOperatorStmt(stmt) => operator::alter_operator(s, stmt)?.into(),
        Node::AlterCollationStmt(stmt) => collation::refresh_version(s, stmt)?.into(),
        Node::AlterTSDictionaryStmt(stmt) => text_search::alter_dictionary(s, stmt)?.into(),
        Node::AlterTSConfigurationStmt(stmt) => text_search::alter_config(s, stmt)?.into(),
        Node::DefineStmt(stmt) => define_object(s, stmt, text)?,
        Node::RenameStmt(stmt) => alter::rename(s, stmt)?.into(),
        Node::AlterObjectSchemaStmt(stmt) => {
            let (object, old) = alter::set_schema(s, stmt)?;
            Done::Object(object, old)
        }
        Node::AlterOwnerStmt(stmt) => alter::owner(s, stmt)?.into(),
        Node::AlterObjectDependsStmt(stmt) => {
            let (object, extension) = alter::depends(s, stmt)?;
            Done::Object(object, extension)
        }
        Node::RuleStmt(stmt) => rule::create_rule(s, stmt, text)?.into(),
        Node::CommentStmt(stmt) => comment::comment(s, stmt)?.into(),
        Node::SecLabelStmt(stmt) => sec_label::security_label(s, stmt)?.into(),
        Node::CreatePublicationStmt(stmt) => publication::create(s, stmt, text)?.into(),
        Node::AlterPublicationStmt(stmt) => {
            publication::alter(s, stmt, command, text)?;
            Done::Told
        }
        Node::CreateRoleStmt(stmt) => {
            role::create_role(s, stmt, text)?;
            Done::Told
        }
        Node::AlterRoleStmt(stmt) => {
            role::alter_role(s, stmt, text)?;
            Done::Told
        }
        Node::AlterRoleSetStmt(stmt) => {
            role::alter_role_set(s, stmt)?;
            Done::Told
        }
        Node::DropRoleStmt(stmt) => {
            role::drop_roles(s, stmt)?;
            Done::Told
        }
        Node::GrantRoleStmt(stmt) => {
            role::grant_role(s, stmt, text)?;
            Done::Told
        }
        Node::DropOwnedStmt(stmt) => {
            role::drop_owned(s, stmt)?;
            Done::Told
        }
        Node::ReassignOwnedStmt(stmt) => {
            role::reassign_owned(s, stmt)?;
            Done::Told
        }
        Node::CreatedbStmt(stmt) => {
            outside_blocks(s, top, "CREATE DATABASE")?;
            database::create_database(s, stmt, text)?;
            Done::Told
        }
        Node::AlterDatabaseStmt(stmt) => {
            database::alter_database(s, stmt, text, top)?;
            Done::Told
        }
        Node::AlterDatabaseRefreshCollStmt(stmt) => {
            database::refresh_collation(s, stmt)?;
            Done::Told
        }
        Node::AlterDatabaseSetStmt(stmt) => {
            database::alter_database_set(s, stmt)?;
            Done::Told
        }
        Node::DropdbStmt(stmt) => {
            outside_blocks(s, top, "DROP DATABASE")?;
            database::drop_database(s, stmt, text)?;
            Done::Told
        }
        Node::CreateTableSpaceStmt(stmt) => {
            outside_blocks(s, top, "CREATE TABLESPACE")?;
            tablespace::create_tablespace(s, stmt)?;
            Done::Told
        }
        Node::DropTableSpaceStmt(stmt) => {
            outside_blocks(s, top, "DROP TABLESPACE")?;
            tablespace::drop_tablespace(s, stmt)?;
            Done::Told
        }
        Node::AlterTableSpaceOptionsStmt(stmt) => {
            tablespace::alter_options(s, stmt)?;
            Done::Told
        }
        Node::AlterTableMoveAllStmt(stmt) => {
            tablespace::move_all(s, stmt, text)?;
            Done::Told
        }
        Node::GrantStmt(stmt) => {
            acl::grant(s, stmt)?;
            Done::Told
        }
        Node::AlterDefaultPrivilegesStmt(stmt) => {
            acl::alter_default_privileges(s, stmt, text)?;
            Done::Told
        }
        Node::DropStmt(stmt) => {
            drop::drop_statement(s, stmt, top)?;
            Done::Told
        }
        other => {
            let text = format!("unrecognized node type: {}", other.tag());
            return Err(SqlError::internal(text));
        }
    })
}

/// Fails for a command that cannot be undone inside a block.
fn outside_blocks(s: &mut Session, top: bool, command: &str) -> SqlResult<()> {
    let prevent = s.slot::<OutsideBlocks>().0;
    prevent(s, top, command)
}

/// `CREATE` of the kinds of objects that are said with a list of options.
fn define_object(s: &mut Session, stmt: &DefineStmt, text: &str) -> SqlResult<Done> {
    Ok(match stmt.kind {
        ObjectType::ObjectType => {
            types::define_type(s, &stmt.defnames, &stmt.definition, text)?.into()
        }
        ObjectType::ObjectAggregate => aggregate::define_aggregate(s, stmt, text)?.into(),
        ObjectType::ObjectOperator => {
            operator::define_operator(s, &stmt.defnames, &stmt.definition)?.into()
        }
        ObjectType::ObjectCollation => {
            collation::define_collation(s, stmt, text)?.unwrap_or_default().into()
        }
        ObjectType::ObjectTsparser => {
            text_search::define_parser(s, &stmt.defnames, &stmt.definition)?.into()
        }
        ObjectType::ObjectTsdictionary => {
            text_search::define_dictionary(s, &stmt.defnames, &stmt.definition)?.into()
        }
        ObjectType::ObjectTstemplate => {
            text_search::define_template(s, &stmt.defnames, &stmt.definition)?.into()
        }
        ObjectType::ObjectTsconfiguration => {
            let (made, copied) = text_search::define_config(s, &stmt.defnames, &stmt.definition)?;
            Done::Object(made, copied)
        }
        kind => {
            let text = format!("unrecognized define stmt type: {}", kind as i32);
            return Err(SqlError::internal(text));
        }
    })
}

/// Tells whoever watches the command what it made.
pub(crate) fn tell(s: &mut Session, object: ObjectAddress, command: &Node) -> SqlResult<()> {
    match s.slot::<CommandWatch>().collect {
        Some(collect) => collect(s, object, ObjectAddress::default(), command),
        None => Ok(()),
    }
}

/// `CREATE TABLE` and `CREATE FOREIGN TABLE`: the table and what its analysis asks for before it and after it.
fn create_table(s: &mut Session, steps: Vec<Node>, text: &str) -> SqlResult<()> {
    let mut steps = VecDeque::from(steps);
    let mut made = Oid::INVALID;
    while let Some(step) = steps.pop_front() {
        match &step {
            Node::CreateStmt(table) => {
                made = table::define_relation(s, table, RELKIND_RELATION, Oid::INVALID, text)?;
                tell(s, ObjectAddress::new(PgClass::CATALOG, made), &step)?;
                increment(s)?;
                reloptions::check_toast(s, &table.options)?;
            }
            Node::CreateForeignTableStmt(table) => {
                let kind = RELKIND_FOREIGN_TABLE;
                made = table::define_relation(s, &table.base, kind, Oid::INVALID, text)?;
                increment(s)?;
                foreign::create_table(s, table, made)?;
                tell(s, ObjectAddress::new(PgClass::CATALOG, made), &step)?;
            }
            Node::TableLikeClause(like) => {
                // What it leaves goes before the steps that wait.
                let expand = s.slot::<Definitions>().table_like;
                for step in expand(s, made, like)?.into_iter().rev() {
                    steps.push_front(step);
                }
            }
            _ => run_inner(s, step, text)?,
        }
        increment(s)?;
    }
    Ok(())
}

/// Runs a command that is a step of another, whatever the crate it is of.
pub(crate) fn run_inner(s: &mut Session, command: Node, text: &str) -> SqlResult<()> {
    let plan = PlannedStmt {
        command_type: CmdType::CmdUtility,
        plan_origin: PlannedStmtOrigin::PlanStmtInternal,
        utility_stmt: Some(command),
        ..PlannedStmt::default()
    };
    let utility = s.slot::<Pipeline>().utility;
    utility(s, &plan, text, Rc::from([]), &mut Collect::default())?;
    increment(s)
}
