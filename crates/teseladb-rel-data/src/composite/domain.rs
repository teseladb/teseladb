//! The values of a domain: those of the type under it that meet its constraints. The evaluator of expressions tests them.

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{CoerceToDomain, Const, Node};

use crate::support::call::IoKind;
use crate::support::{Fail, Io, Read, finish, format_type};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("domain_in", |s, call| {
            let value = read(s, call, IoKind::Input);
            finish(call, value)
        }),
        ("domain_recv", |s, call| Ok(read(s, call, IoKind::Receive)?)),
    ]);
}

/// The type under a domain and the modifier its values have. The error is of a type that is not a domain.
pub(crate) fn base(s: &mut Session, domain: Oid) -> SqlResult<(Oid, i32)> {
    let (mut oid, mut type_mod) = (domain, -1);
    loop {
        let info = s.type_info(oid)?;
        if info.kind == pg_type::TYPTYPE_DOMAIN {
            (oid, type_mod) = (info.base, info.row.need(pg_type::TYPTYPMOD)?.as_i32()?);
        } else if oid != domain {
            return Ok((oid, type_mod));
        } else {
            let name = format_type(s, domain)?;
            return Err(SqlError::new(
                states::DATATYPE_MISMATCH,
                format!("type {name} is not a domain"),
            ));
        }
    }
}

fn read(s: &mut Session, call: &FnCall<'_>, kind: IoKind) -> Read<Option<Datum>> {
    let Some(domain) = call.arg_opt(1) else { return Ok(None) };
    let domain = domain.as_oid()?;
    let (base, type_mod) = base(s, domain)?;
    let text = call.arg_opt(0).map(Datum::as_bytes).transpose()?;
    let value = Io::new(s, base, kind)?.read(s, text, type_mod)?;
    check(s, domain, value)
}

/// Tests a value against the constraints of a domain and gives it back.
pub fn check(s: &mut Session, domain: Oid, value: Option<Datum>) -> Read<Option<Datum>> {
    let (base, type_mod) = base(s, domain)?;
    let info = s.type_info(base)?;
    let arg = Const {
        consttype: base,
        consttypmod: type_mod,
        constcollid: info.collation,
        constlen: i32::from(info.layout.length),
        constbyval: info.row.bool(pg_type::TYPBYVAL)?,
        constvalue: value,
        location: -1,
    };
    let node = Node::CoerceToDomain(Box::new(CoerceToDomain {
        arg: Some(Node::Const(Box::new(arg))),
        resulttype: domain,
        resulttypmod: -1,
        resultcollid: info.collation,
        location: -1,
        ..CoerceToDomain::default()
    }));
    let evaluate = s.slot::<Pipeline>().evaluate;
    evaluate(s, &node, &Row(vec![])).map_err(|e| {
        let own = matches!(e.code, states::NOT_NULL_VIOLATION | states::CHECK_VIOLATION);
        if own { Fail::Soft(e) } else { Fail::Hard(e) }
    })
}
