//! Translated from access/common/printtup.c of the reference (see NOTICE): the rows, as the client reads them.

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_type, pg_type as t};
use teseladb_rel_core::{
    Datum, FnCall, FnInfo, FnState, Oid, Row, Session, SqlError, SqlResult, TupleDesc, states,
};
use teseladb_rel_nodes::Node;
use teseladb_rel_nodes::pipeline::Dest;
use teseladb_sqlwire::rel::out::{self, Field, Writer};

use crate::channel::{self, Channel};
use crate::encoding;
use crate::portal::{self, Portal};
use crate::prepare;

pub(crate) const DATA_ROW: u8 = b'D';

/// The error of a format that is not text nor binary.
pub(crate) fn unsupported_format(format: i16) -> SqlError {
    let message = format!("unsupported format code: {format}");
    SqlError::new(states::INVALID_PARAMETER_VALUE, message)
}

/// The function that writes the values of a type: `typoutput` or `typsend`.
pub(crate) fn writer_of(s: &mut Session, type_oid: Oid, format: i16) -> SqlResult<Rc<FnInfo>> {
    let info = s.type_info(type_oid)?;
    let (at, kind) = match format {
        0 => (1, "output"),
        1 => (3, "binary output"),
        other => return Err(unsupported_format(other)),
    };
    let function = info.io[at];
    if !function.is_valid() {
        let name = info.row.str(t::TYPNAME)?;
        let message = format!("no {kind} function available for type {name}");
        return Err(SqlError::new(states::UNDEFINED_FUNCTION, message));
    }
    s.function(function)
}

/// A value as a client reads it, in a format.
pub(crate) fn value(
    s: &mut Session,
    channel: &Channel,
    type_oid: Oid,
    format: i16,
    value: Datum,
) -> SqlResult<Vec<u8>> {
    let function = writer_of(s, type_oid, format)?;
    let mut state = FnState::default();
    let args = [Some(value)];
    let written = s
        .invoke(&mut FnCall {
            args: &args,
            collation: Oid::INVALID,
            info: &function,
            state: &mut state,
        })?
        .ok_or_else(|| SqlError::internal(format!("function {} returned NULL", function.name)))?;
    match format {
        0 => Ok(encoding::to_client(s, &channel.encoding(), written.as_str()?)?.into_owned()),
        _ => Ok(written.as_bytes()?.to_vec()),
    }
}

struct Column {
    function: Rc<FnInfo>,
    state: FnState,
    binary: bool,
}

/// The client reads the rows.
pub(crate) struct ToClient {
    channel: Rc<Channel>,
    formats: Rc<[i16]>,
    /// The table and the column each one comes from, to tell the client the columns before the rows; `None` when it
    /// already knows them.
    origins: Option<Vec<(Oid, i16)>>,
    columns: Vec<Column>,
    /// The bytes of a row, which are used again for the next one.
    row: Vec<u8>,
}

impl ToClient {
    /// For the rows of a portal.
    pub fn new(s: &mut Session, portal: &Portal, describes: bool) -> SqlResult<ToClient> {
        let origins = if describes { Some(origins_of(s, portal)?) } else { None };
        let (channel, formats) = (channel::of(s)?, portal.formats());
        Ok(ToClient { channel, formats, origins, columns: Vec::new(), row: Vec::new() })
    }
}

impl Dest for ToClient {
    fn start(&mut self, s: &mut Session, desc: &Rc<TupleDesc>) -> SqlResult<()> {
        if let Some(origins) = &self.origins {
            describe_rows(s, &self.channel, desc, origins, &self.formats)?;
        }
        self.columns.clear();
        for (i, a) in desc.attributes.iter().enumerate() {
            let format = self.formats.get(i).copied().unwrap_or_default();
            let function = writer_of(s, a.type_oid, format)?;
            self.columns.push(Column { function, state: FnState::default(), binary: format == 1 });
        }
        Ok(())
    }

    fn row(&mut self, s: &mut Session, row: &Row) -> SqlResult<bool> {
        let encoding = self.channel.encoding();
        self.row.clear();
        {
            let mut w = Writer::new(&mut self.row, DATA_ROW);
            w.count(self.columns.len());
            for (column, value) in self.columns.iter_mut().zip(&row.0) {
                let Some(_) = value else {
                    w.value(None);
                    continue;
                };
                let mut call = FnCall {
                    args: std::slice::from_ref(value),
                    collation: Oid::INVALID,
                    info: &column.function,
                    state: &mut column.state,
                };
                let written = s.invoke(&mut call)?.ok_or_else(|| {
                    SqlError::internal(format!("function {} returned NULL", column.function.name))
                })?;
                if column.binary || encoding.is_server() {
                    w.value(Some(written.as_bytes()?));
                } else {
                    w.value(Some(&encoding::to_client(s, &encoding, written.as_str()?)?));
                }
            }
        }
        self.channel.write(s, |out| out.extend_from_slice(&self.row))?;
        Ok(true)
    }
}

/// The table and the column of each target of a list.
pub(crate) fn origins(targets: &[Node]) -> Vec<(Oid, i16)> {
    let of = |n: &Node| match n {
        Node::TargetEntry(t) if !t.resjunk => Some((t.resorigtbl, t.resorigcol)),
        _ => None,
    };
    targets.iter().filter_map(of).collect()
}

/// The same for the columns of a portal.
fn origins_of(s: &mut Session, portal: &Portal) -> SqlResult<Vec<(Oid, i16)>> {
    let Some(plan) = portal.primary() else { return Ok(Vec::new()) };
    match &plan.utility_stmt {
        None => Ok(origins(portal::targets(plan))),
        Some(command) => origins_of_command(s, command),
    }
}

pub(crate) fn origins_of_command(s: &mut Session, command: &Node) -> SqlResult<Vec<(Oid, i16)>> {
    match command {
        Node::FetchStmt(n) => {
            let name = n.portalname.as_deref().unwrap_or_default();
            let of = portal::get(s, name).ok_or_else(|| portal::undefined(name))?;
            origins_of(s, &of)
        }
        Node::ExecuteStmt(n) => {
            let prepared = prepare::need(s, n.name.as_deref().unwrap_or_default())?;
            origins_of_source(s, &prepared.source)
        }
        _ => Ok(Vec::new()),
    }
}

/// The same for the columns of a prepared statement.
pub(crate) fn origins_of_source(
    s: &mut Session,
    source: &prepare::Source,
) -> SqlResult<Vec<(Oid, i16)>> {
    let queries = source.queries(s)?;
    match queries.iter().find(|q| q.can_set_tag).and_then(|q| q.utility_stmt.as_ref()) {
        Some(command) => origins_of_command(s, command),
        None => Ok(origins(prepare::targets(&queries))),
    }
}

/// A type and its modifier, or those of the type under it when it is a domain.
fn base_type(s: &mut Session, mut type_oid: Oid, mut type_mod: i32) -> SqlResult<(Oid, i32, i16)> {
    loop {
        let info = s.type_info(type_oid)?;
        if info.kind != b'd' {
            return Ok((type_oid, type_mod, info.row.need(pg_type::TYPLEN)?.as_i16()?));
        }
        type_mod = info.row.need(pg_type::TYPTYPMOD)?.as_i32()?;
        type_oid = info.base;
    }
}

/// `RowDescription`.
pub(crate) fn describe_rows(
    s: &mut Session,
    channel: &Channel,
    desc: &TupleDesc,
    origins: &[(Oid, i16)],
    formats: &[i16],
) -> SqlResult<()> {
    let encoding = channel.encoding();
    let mut columns = Vec::with_capacity(desc.len());
    for a in &desc.attributes {
        let name = encoding::to_client(s, &encoding, &a.name)?.into_owned();
        columns.push((name, base_type(s, a.type_oid, a.type_mod)?));
    }
    let fields: Vec<Field<'_>> = columns
        .iter()
        .enumerate()
        .map(|(i, (name, (type_oid, type_mod, type_len)))| {
            let (table, column) = origins.get(i).copied().unwrap_or_default();
            Field {
                name,
                table: table.0,
                column,
                type_oid: type_oid.0,
                type_len: *type_len,
                type_mod: *type_mod,
                format: formats.get(i).copied().unwrap_or_default(),
            }
        })
        .collect();
    channel.write(s, |out| out::row_description(out, &fields))
}

/// `NoData`, or the columns of a portal.
pub(crate) fn describe_portal(s: &mut Session, portal: &Portal) -> SqlResult<()> {
    let channel = channel::of(s)?;
    match portal.desc() {
        None => channel.write(s, out::no_data),
        Some(desc) => {
            let origins = origins_of(s, portal)?;
            describe_rows(s, &channel, &desc, &origins, &portal.formats())
        }
    }
}
