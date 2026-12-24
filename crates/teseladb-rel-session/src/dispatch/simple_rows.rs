//! Translated from access/common/printsimple.c of the reference (see NOTICE): the rows of the commands of replication,
//! written without the catalog, because a connection of replication may have no database.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult, TupleDesc};
use teseladb_rel_nodes::pipeline::Dest;
use teseladb_sqlwire::rel::out::{self, Field, Writer};

use super::output::DATA_ROW;
use crate::channel::{self, Channel};
use crate::encoding;

/// The client reads the rows, as text.
pub(crate) struct Simple {
    channel: Rc<Channel>,
    types: Vec<Oid>,
}

impl Simple {
    pub fn new(s: &mut Session) -> SqlResult<Simple> {
        Ok(Simple { channel: channel::of(s)?, types: Vec::new() })
    }
}

fn unsupported(type_oid: Oid) -> SqlError {
    SqlError::internal(format!("unsupported type OID: {}", type_oid.0))
}

fn length_of(type_oid: Oid) -> SqlResult<i16> {
    match type_oid {
        pg_type::TEXTOID => Ok(-1),
        pg_type::INT4OID | pg_type::OIDOID => Ok(4),
        pg_type::INT8OID => Ok(8),
        other => Err(unsupported(other)),
    }
}

fn shown(type_oid: Oid, value: &Datum) -> SqlResult<String> {
    match type_oid {
        pg_type::TEXTOID => Ok(value.as_str()?.to_owned()),
        pg_type::INT4OID => Ok(value.as_i32()?.to_string()),
        pg_type::INT8OID => Ok(value.as_i64()?.to_string()),
        pg_type::OIDOID => Ok(value.as_oid()?.0.to_string()),
        other => Err(unsupported(other)),
    }
}

impl Dest for Simple {
    fn start(&mut self, s: &mut Session, desc: &Rc<TupleDesc>) -> SqlResult<()> {
        self.types = desc.attributes.iter().map(|a| a.type_oid).collect();
        let fields = desc.attributes.iter().map(|a| {
            Ok(Field {
                name: a.name.as_bytes(),
                table: 0,
                column: 0,
                type_oid: a.type_oid.0,
                type_len: length_of(a.type_oid)?,
                type_mod: a.type_mod,
                format: 0,
            })
        });
        let fields = fields.collect::<SqlResult<Vec<Field<'_>>>>()?;
        self.channel.write(s, |out| out::row_description(out, &fields))
    }

    fn row(&mut self, s: &mut Session, row: &Row) -> SqlResult<bool> {
        let encoding = self.channel.encoding();
        let mut bytes = Vec::new();
        {
            let mut w = Writer::new(&mut bytes, DATA_ROW);
            w.count(self.types.len());
            for (type_oid, value) in self.types.iter().zip(&row.0) {
                let text = value.as_ref().map(|value| shown(*type_oid, value)).transpose()?;
                match text {
                    None => w.value(None),
                    Some(text) => w.value(Some(&encoding::to_client(s, &encoding, &text)?)),
                };
            }
        }
        self.channel.write(s, |out| out.extend_from_slice(&bytes))?;
        Ok(true)
    }
}
