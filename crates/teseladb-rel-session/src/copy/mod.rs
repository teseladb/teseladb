//! Translated from commands/copy.c and part of commands/copyto.c of the reference (see NOTICE): `COPY`.

mod file;
mod from;
pub(crate) mod lines;
pub(crate) mod options;
mod rows;
#[cfg(test)]
mod tests;
mod to;

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_names::rel::COPY_SIGNATURE as SIGNATURE;
use teseladb_rel_catalog::acl;
use teseladb_rel_catalog::known;
use teseladb_rel_catalog::lsyscache::{get_attname, get_namespace_name, get_rel_name};
use teseladb_rel_catalog::namespace::{Lookup, is_temp_namespace, range_var_relid};
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, TupleDesc, states};
use teseladb_rel_nodes::definitions::{DefinitionExpr, Definitions, ExprScope};
use teseladb_rel_nodes::partition::partition_desc;
use teseladb_rel_nodes::pipeline::{ParamTypes, Params, Pipeline};
use teseladb_rel_nodes::{
    A_Star, ACL_INSERT, ACL_SELECT, Bitmapset, CURSOR_OPT_PARALLEL_OK, CmdType, ColumnRef,
    CopyStmt, DefElem, Node, PlannedStmt, QuerySource, RTEPermissionInfo, RangeVar, RawStmt,
    ResTarget, SelectStmt,
};
use teseladb_rel_plan::util::walk::{Walk, walk_children};

use crate::node::{Command, activity};
use crate::{channel, links};
use file::Open;
use from::Giver;
pub(crate) use lines::Give;
use options::{Columns, Options};
pub use rows::FILES;
use to::{Target, Writer};

const ACCESS_SHARE: i32 = 1;
const ROW_EXCLUSIVE: i32 = 3;
/// What is added to the number of a column to put it in a set, as those of the system are negative.
const FIRST_COLUMN: i16 = 7;

fn unsupported(message: &str) -> SqlError {
    SqlError::new(states::FEATURE_NOT_SUPPORTED, message)
}

fn not_referenced(option: &str, column: &str) -> SqlError {
    let message = format!("{option} column \"{column}\" not referenced by COPY");
    SqlError::new(states::INVALID_COLUMN_REFERENCE, message)
}

/// The places of the columns of a list, or of all those a client can write when it is empty.
fn columns(desc: &TupleDesc, relation: Option<&Relation>, names: &[Node]) -> SqlResult<Vec<usize>> {
    if names.is_empty() {
        let all = desc.attributes.iter().enumerate();
        return Ok(all.filter(|(_, a)| !a.dropped && a.generated == 0).map(|(at, _)| at).collect());
    }
    columns_named(desc, relation, names)
}

fn columns_named(
    desc: &TupleDesc,
    relation: Option<&Relation>,
    names: &[Node],
) -> SqlResult<Vec<usize>> {
    let mut found = Vec::with_capacity(names.len());
    for name in names.iter().filter_map(Node::as_string) {
        let at = desc.attributes.iter().position(|a| !a.dropped && &*a.name == name);
        let Some(at) = at else {
            let of = relation.map_or_else(String::new, |r| format!(" of relation \"{}\"", r.name));
            let message = format!("column \"{name}\"{of} does not exist");
            return Err(SqlError::new(states::UNDEFINED_COLUMN, message));
        };
        if desc.attributes[at].generated != 0 {
            let message = format!("column \"{name}\" is a generated column");
            return Err(SqlError::new(states::INVALID_COLUMN_REFERENCE, message)
                .detail("Generated columns cannot be used in COPY."));
        }
        if found.contains(&at) {
            let message = format!("column \"{name}\" specified more than once");
            return Err(SqlError::new(states::DUPLICATE_COLUMN, message));
        }
        found.push(at);
    }
    Ok(found)
}

/// The places of the columns of an option.
fn chosen(desc: &TupleDesc, relation: Option<&Relation>, given: &Columns) -> SqlResult<Vec<usize>> {
    match given {
        Columns::None => Ok(Vec::new()),
        Columns::All => Ok((0..desc.len()).collect()),
        Columns::Named(names) => columns_named(desc, relation, names),
    }
}

/// Only some roles use the files of the node.
fn check_file_role(s: &mut Session, command: &CopyStmt) -> SqlResult<()> {
    let (role, name, what, may) = if command.is_program {
        let what = "to or from an external program";
        (known::ROLE_PG_EXECUTE_SERVER_PROGRAM, "pg_execute_server_program", what, what)
    } else if command.is_from {
        (known::ROLE_PG_READ_SERVER_FILES, "pg_read_server_files", "from a file", "from a file")
    } else {
        (known::ROLE_PG_WRITE_SERVER_FILES, "pg_write_server_files", "to a file", "to a file")
    };
    let user = s.user;
    if acl::has_privs_of_role(s, user, role)? {
        return Ok(());
    }
    let message = format!("permission denied to COPY {what}");
    Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message)
        .detail(format!("Only roles with privileges of the \"{name}\" role may COPY {may}."))
        .hint(
            "Anyone can COPY to stdout or from stdin. psql's \\copy command also works for anyone.",
        ))
}

/// An index and a composite type are not opened as tables.
fn check_opens(relation: &Relation) -> SqlResult<()> {
    let what = match relation.kind {
        pg_class::RELKIND_INDEX => "indexes",
        pg_class::RELKIND_PARTITIONED_INDEX => "partitioned indexes",
        pg_class::RELKIND_COMPOSITE_TYPE => "composite types",
        _ => return Ok(()),
    };
    let message = format!("cannot open relation \"{}\"", relation.name);
    Err(SqlError::new(states::WRONG_OBJECT_TYPE, message)
        .detail(format!("This operation is not supported for {what}.")))
}

/// `COPY`: gives how many rows it copied. `of` is where the statement is in the text.
pub fn run(s: &mut Session, command: &CopyStmt, text: &str, of: (i32, i32)) -> SqlResult<u64> {
    if command.filename.is_some() {
        check_file_role(s, command)?;
    }
    let raw = |stmt| RawStmt { stmt: Some(stmt), stmt_location: of.0, stmt_len: of.1 };
    let Some(name) = &command.relation else {
        let query = command.query.clone();
        let query = query.ok_or_else(|| SqlError::internal("COPY without a table or a query"))?;
        return query_to(s, command, &raw(query), text, Oid::INVALID);
    };
    let lock = if command.is_from { ROW_EXCLUSIVE } else { ACCESS_SHARE };
    let how = Lookup { lock, ..Lookup::default() };
    let oid = range_var_relid(s, name, how, None)?;
    let relation = s.relation(oid)?;
    check_opens(&relation)?;
    let condition = condition(s, command, &relation, text)?;
    let places = columns(&relation.desc, Some(&relation), &command.attlist)?;
    let set: Bitmapset = places.iter().map(|at| at + 1 + FIRST_COLUMN as usize).collect();
    let permissions = RTEPermissionInfo {
        relid: oid,
        required_perms: if command.is_from { ACL_INSERT } else { ACL_SELECT },
        selected_cols: if command.is_from { Bitmapset::new() } else { set.clone() },
        inserted_cols: if command.is_from { set } else { Bitmapset::new() },
        ..RTEPermissionInfo::default()
    };
    (links::of(s).check_permissions)(s, &permissions)?;
    if (links::of(s).row_security)(s, oid)? {
        if command.is_from {
            return Err(unsupported("COPY FROM not supported with row-level security")
                .hint("Use INSERT statements instead."));
        }
        let select = select_of(s, command, &relation)?;
        return query_to(s, command, &raw(select), text, oid);
    }
    if !command.is_from {
        return table_to(s, command, &relation, text);
    }
    if s.txn().read_only(s) && !is_temp_namespace(s, relation.namespace) {
        return Err(crate::dispatch::utility::read_only("COPY FROM"));
    }
    let options = options::read(s, &command.options, true, text)?;
    let from = Giver::Command(Open::new);
    from::copy(s, &relation, command, condition.as_ref(), options, from)
}

/// Copies into some columns of a table the rows that another server sends, with nobody asking whether the user may.
pub(crate) fn from_server(
    s: &mut Session,
    relation: &Rc<Relation>,
    columns: Vec<String>,
    binary: bool,
    give: Give,
) -> SqlResult<u64> {
    let binary = binary.then(|| {
        DefElem {
            defname: Some("format".to_owned()),
            arg: Some(Node::string("binary")),
            ..DefElem::default()
        }
        .into()
    });
    let command = CopyStmt {
        attlist: columns.into_iter().map(Node::string).collect(),
        is_from: true,
        options: binary.into_iter().collect(),
        ..CopyStmt::default()
    };
    let options = options::read(s, &command.options, true, "")?;
    from::copy(s, relation, &command, None, options, Giver::Server(give))
}

/// The columns of a table that an expression reads.
#[derive(Default)]
struct Read(Vec<i16>);

impl Walk for Read {
    fn node(&mut self, node: &Node) -> SqlResult<bool> {
        if let Node::Var(v) = node {
            if v.varlevelsup == 0 && !self.0.contains(&v.varattno) {
                self.0.push(v.varattno);
            }
            return Ok(false);
        }
        walk_children(node, self)
    }
}

/// `WHERE` of `COPY FROM`, as an expression over the columns of the table.
fn condition(
    s: &mut Session,
    command: &CopyStmt,
    relation: &Relation,
    text: &str,
) -> SqlResult<Option<Node>> {
    let Some(given) = &command.where_clause else { return Ok(None) };
    let transform = s.slot::<Definitions>().expression;
    let scope =
        ExprScope { kind: DefinitionExpr::CopyWhere, relation: relation.oid, value: None, text };
    let condition = transform(s, given, &scope)?;
    let mut read = Read::default();
    read.node(&condition)?;
    // The whole row is every column.
    let whole = read.0.contains(&0);
    let system = read.0.iter().copied().filter(|at| *at < 0).min();
    let wrong = |what: &str, name: &str, kind: &str| {
        let message = format!("{what} columns are not supported in COPY FROM WHERE conditions");
        Err(SqlError::new(states::INVALID_COLUMN_REFERENCE, message)
            .detail(format!("Column \"{name}\" is a {kind} column.")))
    };
    if let Some(at) = system {
        let name = get_attname(s, relation.oid, at, false)?.unwrap_or_default();
        return wrong("system", &name, "system");
    }
    for (i, a) in relation.desc.attributes.iter().enumerate() {
        let is_read = whole || read.0.contains(&(i as i16 + 1));
        if is_read && a.generated != 0 && !a.dropped {
            return wrong("generated", &a.name, "generated");
        }
    }
    let prepare = s.slot::<Pipeline>().prepare;
    prepare(s, condition).map(Some)
}

/// The query that reads a table as its policies let.
fn select_of(s: &mut Session, command: &CopyStmt, relation: &Relation) -> SqlResult<Node> {
    let target = |field: Node| {
        let column = ColumnRef { fields: vec![field], location: -1 };
        ResTarget { val: Some(column.into()), location: -1, ..ResTarget::default() }.into()
    };
    let target_list = if command.attlist.is_empty() {
        vec![target(A_Star {}.into())]
    } else {
        command.attlist.iter().cloned().map(target).collect()
    };
    let from = RangeVar {
        schemaname: get_namespace_name(s, relation.namespace)?,
        relname: Some(relation.name.clone()),
        inh: relation.kind == pg_class::RELKIND_PARTITIONED_TABLE,
        relpersistence: relation.persistence,
        location: -1,
        ..RangeVar::default()
    };
    Ok(SelectStmt { target_list, from_clause: vec![from.into()], ..SelectStmt::default() }.into())
}

fn target(s: &mut Session, command: &CopyStmt) -> SqlResult<Target> {
    Ok(match &command.filename {
        Some(path) => Target::File(Open::new(s, command, path)?),
        None => Target::Client(channel::of(s)?),
    })
}

/// The numbers that `COPY` says of itself, by place.
mod told {
    pub const BYTES: usize = 0;
    pub const TOTAL: usize = 1;
    pub const ROWS: usize = 2;
    pub const EXCLUDED: usize = 3;
    pub const COMMAND: usize = 4;
    pub const TYPE: usize = 5;
    /// The type of a copy whose rows are given by a function.
    pub const SENT: i64 = 4;
    pub const SKIPPED: usize = 6;
}

/// Every how many rows it says how many went.
const TELL: u64 = 256;

/// Says that the command starts, from where or to where and how many bytes there are.
fn starts(s: &mut Session, command: &CopyStmt, relation: Oid, total: i64) {
    let kind = match (&command.filename, command.is_program) {
        (None, _) => 3,
        (_, true) => 2,
        _ => 1,
    };
    activity::progress_starts(s, Command::Copy, relation);
    let way = if command.is_from { 1 } else { 2 };
    activity::progress(s, &[(told::COMMAND, way), (told::TYPE, kind), (told::TOTAL, total)]);
}

/// Fails for a relation without rows of its own, and gives the partitions with rows of one that has them.
fn readable(s: &mut Session, relation: &Relation) -> SqlResult<Vec<Oid>> {
    let name = &relation.name;
    let wrong = |what: &str| {
        let message = format!("cannot copy from {what} \"{name}\"");
        SqlError::new(states::WRONG_OBJECT_TYPE, message)
    };
    let variant = "Try the COPY (SELECT ...) TO variant.";
    match relation.kind {
        pg_class::RELKIND_RELATION => {}
        pg_class::RELKIND_VIEW => return Err(wrong("view").hint(variant)),
        pg_class::RELKIND_MATVIEW => {
            if !relation.row.bool(pg_class::RELISPOPULATED)? {
                let message = format!("cannot copy from unpopulated materialized view \"{name}\"");
                return Err(
                    unsupported(&message).hint("Use the REFRESH MATERIALIZED VIEW command.")
                );
            }
        }
        pg_class::RELKIND_FOREIGN_TABLE => return Err(wrong("foreign table").hint(variant)),
        pg_class::RELKIND_SEQUENCE => return Err(wrong("sequence")),
        pg_class::RELKIND_PARTITIONED_TABLE => return leaves(s, relation, variant),
        _ => return Err(wrong("non-table relation")),
    }
    Ok(Vec::new())
}

/// The partitions with rows: each level by its identifiers, after the one above.
fn leaves(s: &mut Session, root: &Relation, variant: &str) -> SqlResult<Vec<Oid>> {
    let (mut leaves, mut parents) = (Vec::new(), VecDeque::from([root.oid]));
    while let Some(parent) = parents.pop_front() {
        let mut children = partition_desc(s, parent, true)?.oids.clone();
        children.sort_unstable();
        for child in children {
            s.txn().lock_table(s, child, ACCESS_SHARE, Default::default())?;
            match s.relation(child)?.kind {
                pg_class::RELKIND_PARTITIONED_TABLE => parents.push_back(child),
                pg_class::RELKIND_FOREIGN_TABLE => {
                    let (name, root) = (get_rel_name(s, child)?.unwrap_or_default(), &root.name);
                    let message = format!("cannot copy from foreign table \"{name}\"");
                    let detail = format!(
                        "Partition \"{name}\" is a foreign table in partitioned table \"{root}\"."
                    );
                    let error = SqlError::new(states::WRONG_OBJECT_TYPE, message);
                    return Err(error.detail(detail).hint(variant));
                }
                _ => leaves.push(child),
            }
        }
    }
    Ok(leaves)
}

fn table_to(
    s: &mut Session,
    command: &CopyStmt,
    relation: &Rc<Relation>,
    text: &str,
) -> SqlResult<u64> {
    let partitions = readable(s, relation)?;
    let options = options::read(s, &command.options, false, text)?;
    let places = columns(&relation.desc, Some(relation), &command.attlist)?;
    let mut writer = writer(s, command, options, &relation.desc, Some(relation), &places)?;
    if relation.kind == pg_class::RELKIND_PARTITIONED_TABLE {
        for partition in partitions {
            let partition = s.relation(partition)?;
            writer.partition(s, relation, &partition)?;
        }
    } else {
        writer.table(s, relation)?;
    }
    writer.finish(s)
}

fn writer(
    s: &mut Session,
    command: &CopyStmt,
    options: Options,
    desc: &TupleDesc,
    relation: Option<&Relation>,
    places: &[usize],
) -> SqlResult<Writer> {
    let quoted = to::quoted(desc, relation, &options, places)?;
    let target = target(s, command)?;
    starts(s, command, relation.map_or(Oid::INVALID, |r| r.oid), 0);
    Writer::start(s, options, target, desc, places, &quoted)
}

/// The plan of the query of `COPY (…) TO`.
fn plan(s: &mut Session, raw: &RawStmt, text: &str) -> SqlResult<PlannedStmt> {
    let stages = *s.slot::<Pipeline>();
    let mut types = ParamTypes { fixed: true, ..ParamTypes::default() };
    let query = (stages.analyze)(s, raw, text, &mut types)?;
    let mut queries = (stages.rewrite)(s, query)?;
    if queries.len() > 1 {
        let has = |source| queries.iter().any(|q| q.query_source == source);
        return Err(unsupported(if has(QuerySource::QsrcQualInsteadRule) {
            "conditional DO INSTEAD rules are not supported for COPY"
        } else if has(QuerySource::QsrcNonInsteadRule) {
            "DO ALSO rules are not supported for COPY"
        } else {
            "multi-statement DO INSTEAD rules are not supported for COPY"
        }));
    }
    let Some(query) = queries.pop() else {
        return Err(unsupported("DO INSTEAD NOTHING rules are not supported for COPY"));
    };
    match &query.utility_stmt {
        Some(Node::CreateTableAsStmt(_)) => {
            return Err(unsupported("COPY (SELECT INTO) is not supported"));
        }
        Some(_) => return Err(unsupported("COPY query must not be a utility command")),
        None => {}
    }
    if query.command_type != CmdType::CmdSelect && query.returning_list.is_empty() {
        return Err(unsupported("COPY query must have a RETURNING clause"));
    }
    (stages.plan)(s, query, CURSOR_OPT_PARALLEL_OK, None)
}

/// `COPY (…) TO`. `relation` is the table the query was made for, if it was.
fn query_to(
    s: &mut Session,
    command: &CopyStmt,
    raw: &RawStmt,
    text: &str,
    relation: Oid,
) -> SqlResult<u64> {
    let options = options::read(s, &command.options, false, text)?;
    let plan = plan(s, raw, text)?;
    if relation.is_valid() && !plan.relation_oids.contains(&Node::OidItem(relation)) {
        return Err(SqlError::new(
            states::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "relation referenced by COPY statement has changed",
        ));
    }
    let execute = s.slot::<Pipeline>().execute;
    let mut execution = execute(s, Rc::new(plan), Params::from([]))?;
    let desc = execution.desc();
    let places = columns(&desc, None, &command.attlist)?;
    let mut writer = writer(s, command, options, &desc, None, &places)?;
    execution.run(s, true, 0, &mut writer)?;
    let processed = writer.finish(s)?;
    execution.finish(s)?;
    Ok(processed)
}
