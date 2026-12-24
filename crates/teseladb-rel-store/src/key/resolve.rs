//! Which encoding a column of an index has, from its class of operators.

use std::rc::Rc;

use teseladb_rel_catalog::typcache;
use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::{pg_amproc, pg_collation, pg_opclass, pg_range, pg_type as t};
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult};

use super::{Codec, KeyColumn};

/// `C`, `POSIX`, `ucs_basic`, `pg_c_utf8` and `pg_unicode_fast`: by code point, which is by byte in UTF-8.
const BY_BYTES: [Oid; 5] = [pg_collation::C_COLLATION_OID, Oid(951), Oid(962), Oid(811), Oid(6411)];
/// `indoption` of a descending column.
const DESCENDING: i16 = 1;
/// `indoption` of a column whose nulls come first.
const NULLS_FIRST: i16 = 2;
/// The comparison function of a class of a B-tree.
const COMPARE: i16 = 1;

/// Whether a collation orders by the bytes of the text without asking anyone. The one of the database is not known here.
pub fn orders_by_bytes(collation: Oid) -> bool {
    !collation.is_valid() || BY_BYTES.contains(&collation)
}

/// Whether two types of one family of operators are encoded in the same way.
pub fn same_order(a: Oid, b: Oid) -> bool {
    const GROUPS: [&[Oid]; 4] = [
        &[t::INT2OID, t::INT4OID, t::INT8OID],
        &[t::FLOAT4OID, t::FLOAT8OID],
        &[t::TEXTOID, t::VARCHAROID, t::NAMEOID],
        &[t::INETOID, t::CIDROID],
    ];
    GROUPS.iter().any(|g| g.contains(&a) && g.contains(&b))
}

/// The type under a domain, or under several.
pub fn base_type(s: &mut Session, mut oid: Oid) -> SqlResult<Oid> {
    loop {
        let info = s.type_info(oid)?;
        if info.kind != t::TYPTYPE_DOMAIN {
            return Ok(oid);
        }
        oid = info.base;
    }
}

/// The default class of operators of a type in an access method: its own, or that of a type it can be read as.
pub fn default_class(s: &mut Session, method: Oid, oid: Oid) -> SqlResult<Option<Oid>> {
    let class = typcache::default_opclass(s, oid, method)?;
    Ok(Some(class).filter(|c| c.is_valid()))
}

/// A support function of a class, for its own type.
pub fn support_function(s: &mut Session, class: Oid, number: i16) -> SqlResult<Option<Oid>> {
    let class = s.need(CacheId::Claoid, &[class.into()])?;
    let input: Datum = class.oid(pg_opclass::OPCINTYPE)?.into();
    let family = class.oid(pg_opclass::OPCFAMILY)?.into();
    let row = s.lookup(CacheId::Amprocnum, &[family, input.clone(), input, number.into()])?;
    row.map(|r| r.oid(pg_amproc::AMPROC)).transpose()
}

/// The function that compares two values of a type by default.
pub fn default_compare(s: &mut Session, oid: Oid) -> SqlResult<Option<Oid>> {
    Ok(Some(typcache::lookup(s, oid)?.cmp_proc).filter(|f| f.is_valid()))
}

/// The function that compares two values of a type, which has to have one.
pub fn compare_function(s: &mut Session, oid: Oid) -> SqlResult<Oid> {
    default_compare(s, oid)?.ok_or_else(|| {
        SqlError::internal(format!("could not identify a comparison function for type {oid}"))
    })
}

/// Whether two texts that are equal by a collation have the same bytes.
pub fn deterministic(s: &mut Session, collation: Oid) -> SqlResult<bool> {
    if orders_by_bytes(collation) || collation == pg_collation::DEFAULT_COLLATION_OID {
        return Ok(true);
    }
    s.need(CacheId::Colloid, &[collation.into()])?.bool(pg_collation::COLLISDETERMINISTIC)
}

/// The encoding of the values of a type by its default class.
pub fn default_codec(s: &mut Session, oid: Oid, collation: Oid) -> SqlResult<Codec> {
    let compare = compare_function(s, oid)?;
    codec(s, compare, oid, collation)
}

/// The encoding that keeps the order of a comparison function on the values of a type.
pub fn codec(s: &mut Session, compare: Oid, oid: Oid, collation: Oid) -> SqlResult<Codec> {
    Ok(match compare {
        f::F_BTINT2CMP | f::F_BTINT4CMP | f::F_BTINT8CMP | f::F_DATE_CMP | f::F_TIME_CMP => {
            Codec::Int
        }
        f::F_TIMESTAMP_CMP | f::F_TIMESTAMPTZ_CMP | f::F_CASH_CMP => Codec::Int,
        f::F_XID8CMP | f::F_PG_LSN_CMP | f::F_BTOID8CMP => Codec::Uint,
        f::F_BTOIDCMP | f::F_BTCHARCMP | f::F_BTBOOLCMP => Codec::Small,
        f::F_BTFLOAT4CMP | f::F_BTFLOAT8CMP => Codec::Float,
        f::F_NUMERIC_CMP => Codec::Numeric,
        f::F_BTTEXT_PATTERN_CMP | f::F_BYTEACMP => Codec::Bytes,
        f::F_BTBPCHAR_PATTERN_CMP => Codec::Trimmed,
        f::F_BTTEXTCMP | f::F_BTNAMECMP | f::F_BPCHARCMP => Codec::Text {
            collation,
            trim: compare == f::F_BPCHARCMP,
            deterministic: deterministic(s, collation)?,
        },
        f::F_UUID_CMP => Codec::Raw(16),
        f::F_MACADDR_CMP => Codec::Raw(6),
        f::F_MACADDR8_CMP => Codec::Raw(8),
        f::F_INTERVAL_CMP => Codec::Interval,
        f::F_TIMETZ_CMP => Codec::TimeTz,
        f::F_NETWORK_CMP => Codec::Network,
        f::F_BITCMP | f::F_VARBITCMP => Codec::Bits,
        f::F_BTTIDCMP => Codec::Tid,
        f::F_BTOIDVECTORCMP => Codec::OidVector,
        f::F_ENUM_CMP => Codec::Enum,
        f::F_BTARRAYCMP => {
            let base = base_type(s, oid)?;
            let element = s.type_info(base)?.element;
            if !element.is_valid() {
                return Ok(Codec::Compared(compare));
            }
            let layout = s.type_info(element)?.layout;
            match default_codec(s, element, collation)? {
                codec if codec.ordered() => Codec::Array(Rc::new(codec), layout),
                _ => Codec::Compared(compare),
            }
        }
        f::F_BTRECORDCMP if record_ordered(s, oid)? => Codec::Record,
        f::F_RANGE_CMP => {
            let base = base_type(s, oid)?;
            let Some(range) = s.lookup(CacheId::Rangetype, &[base.into()])? else {
                return Ok(Codec::Compared(compare));
            };
            let subtype = range.oid(pg_range::RNGSUBTYPE)?;
            let layout = s.type_info(subtype)?.layout;
            let class = range.oid(pg_range::RNGSUBOPC)?;
            let inner = support_function(s, class, COMPARE)?
                .ok_or_else(|| SqlError::internal(format!("class {class} has no comparison")))?;
            match codec(s, inner, subtype, range.oid(pg_range::RNGCOLLATION)?)? {
                codec if codec.ordered() => Codec::Range(Rc::new(codec), layout),
                _ => Codec::Compared(compare),
            }
        }
        _ => Codec::Compared(compare),
    })
}

/// Whether every column of a composite type has an order in its bytes. The columns of a plain `record` are not known.
fn record_ordered(s: &mut Session, oid: Oid) -> SqlResult<bool> {
    let base = base_type(s, oid)?;
    if s.type_info(base)?.kind != t::TYPTYPE_COMPOSITE {
        return Ok(false);
    }
    s.check_stack()?;
    let desc = teseladb_rel_core::record::row_type(s, base, -1)?;
    for a in desc.attributes.iter().filter(|a| !a.dropped) {
        let Some(compare) = default_compare(s, a.type_oid)? else { return Ok(false) };
        if !codec(s, compare, a.type_oid, a.collation)?.ordered() {
            return Ok(false);
        }
    }
    Ok(true)
}

impl KeyColumn {
    /// A column of a hash index: by the default order of its type, or by its bytes when it has none.
    pub fn by_default(s: &mut Session, type_oid: Oid, collation: Oid) -> SqlResult<KeyColumn> {
        if default_compare(s, type_oid)?.is_some() {
            return KeyColumn::resolve(s, type_oid, Oid::INVALID, collation, 0);
        }
        let type_oid = base_type(s, type_oid)?;
        Ok(KeyColumn {
            codec: Codec::Compared(Oid::INVALID),
            type_oid,
            collation,
            compare: Oid::INVALID,
            descending: false,
            nulls_first: false,
            storage: s.type_info(type_oid)?.layout.storage,
        })
    }

    /// A column of a B-tree: its type, its class (0 for the default one), its collation and its `indoption`.
    pub fn resolve(
        s: &mut Session,
        type_oid: Oid,
        class: Oid,
        collation: Oid,
        option: i16,
    ) -> SqlResult<KeyColumn> {
        let compare = if class.is_valid() {
            support_function(s, class, COMPARE)?
                .ok_or_else(|| SqlError::internal(format!("class {class} has no comparison")))?
        } else {
            compare_function(s, type_oid)?
        };
        let type_oid = base_type(s, type_oid)?;
        Ok(KeyColumn {
            codec: codec(s, compare, type_oid, collation)?,
            type_oid,
            collation,
            compare,
            descending: option & DESCENDING != 0,
            nulls_first: option & NULLS_FIRST != 0,
            storage: s.type_info(type_oid)?.layout.storage,
        })
    }
}
