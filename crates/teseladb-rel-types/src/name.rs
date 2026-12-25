//! Translated from utils/adt/name.c of the reference (see NOTICE): `name` (029 FR-004, FR-012).

use teseladb_rel_core::ids::pg_authid::ROLNAME;
use teseladb_rel_core::session::SystemUser;
use teseladb_rel_core::{CacheId, Datum, FnTable, Oid, Session, SqlError, states};

use crate::encoding;
use crate::support::{Ret, clip, f, get, ok};
use crate::text::NAME_LENGTH;

fn role(s: &mut Session, oid: Oid) -> Ret {
    match s.lookup(CacheId::Authoid, &[oid.into()])? {
        Some(row) => ok(row.str(ROLNAME)?),
        None => Err(SqlError::new(states::UNDEFINED_OBJECT, format!("invalid role OID: {oid}"))),
    }
}

pub(crate) fn register(table: &mut FnTable) {
    table.add(&[
        ("namein", f!(|v: &str| clip(v, NAME_LENGTH))),
        ("nameout", f!(|v: &Datum| v.clone())),
        ("namesend", encoding::send),
        ("namerecv", |s, c| {
            let name = encoding::client_to_server(s, get(c.args, 0)?)?;
            if name.len() > NAME_LENGTH {
                return Err(SqlError::new(states::NAME_TOO_LONG, "identifier too long")
                    .detail("Identifier must be less than 64 characters."));
            }
            ok(&*name)
        }),
        (
            "nameconcatoid",
            f!(|name: &str, oid: Oid| {
                let end = format!("_{oid}");
                format!("{}{end}", clip(name, NAME_LENGTH - end.len()))
            }),
        ),
        ("current_user", |s, _| role(s, s.user)),
        ("session_user", |s, _| role(s, s.session_user)),
        ("system_user", |s, _| Ok(s.slot::<SystemUser>().0.as_deref().map(Datum::text))),
    ]);
}
