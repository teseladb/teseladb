//! Translated from utils/cache/typcache.c, `GetDefaultOpClass` of commands/indexcmds.c and `IsBinaryCoercible` of
//! parser/parse_coerce.c of the reference (see NOTICE): how the values of a type are compared.

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_am, pg_amop, pg_amproc, pg_cast, pg_opclass, pg_operator};
use teseladb_rel_core::ids::{pg_range, pg_type};
use teseladb_rel_core::{
    CacheId, Datum, HashMap, Oid, Session, SqlError, SqlResult, TypeInfo, functions, states,
};

use super::catalog;

const LESS: i16 = 1;
const EQUAL: i16 = 3;
const GREATER: i16 = 5;
pub(crate) const HASH_EQUAL: i16 = 1;
const ORDER_PROC: i16 = 1;
const HASH_PROC: i16 = 1;
const HASH_EXTENDED_PROC: i16 = 2;

const ARRAY_EQ: Oid = Oid(pg_operator::ARRAY_EQ_OP as u32);
const ARRAY_LT: Oid = Oid(pg_operator::ARRAY_LT_OP as u32);
const ARRAY_GT: Oid = Oid(pg_operator::ARRAY_GT_OP as u32);
const RECORD_EQ: Oid = Oid(pg_operator::RECORD_EQ_OP as u32);
const RECORD_LT: Oid = Oid(pg_operator::RECORD_LT_OP as u32);
const RECORD_GT: Oid = Oid(pg_operator::RECORD_GT_OP as u32);

/// How the values of a type are compared; 0 for what it does not have.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TypeOps {
    /// The family of its default order and the type that family works on.
    pub btree: (Oid, Oid),
    /// The family of its default hash and the type that family works on.
    pub hash: (Oid, Oid),
    /// The operator of equality.
    pub eq: Oid,
    /// The operator of less.
    pub lt: Oid,
    /// The operator of greater.
    pub gt: Oid,
    /// The function that orders two values.
    pub compare: Oid,
    /// The function that hashes a value.
    pub hash_proc: Oid,
    /// The function that hashes a value with a seed.
    pub hash_extended: Oid,
}

/// What was worked out with a version of the schema.
#[derive(Default)]
struct Known {
    version: u64,
    types: HashMap<Oid, Rc<TypeOps>>,
}

/// How the values of a type are compared.
pub fn type_ops(s: &mut Session, type_oid: Oid) -> SqlResult<Rc<TypeOps>> {
    let catalog = s.catalog();
    let version = catalog.version(s);
    let known = s.slot::<Known>();
    if known.version != version {
        *known = Known { version, types: HashMap::default() };
    }
    if let Some(ops) = known.types.get(&type_oid) {
        return Ok(ops.clone());
    }
    let ops = Rc::new(work_out(s, type_oid)?);
    s.slot::<Known>().types.insert(type_oid, ops.clone());
    Ok(ops)
}

/// The type under any domains.
pub fn base_type(s: &mut Session, type_oid: Oid) -> SqlResult<Rc<TypeInfo>> {
    let mut info = s.type_info(type_oid)?;
    while info.kind == pg_type::TYPTYPE_DOMAIN {
        info = s.type_info(info.base)?;
    }
    Ok(info)
}

/// Whether a type is an array, and not only a type with a subscript.
pub fn is_true_array(info: &TypeInfo) -> SqlResult<bool> {
    Ok(info.element.is_valid()
        && info.row.oid(pg_type::TYPSUBSCRIPT)? == functions::F_ARRAY_SUBSCRIPT_HANDLER)
}

/// What is known of the parts of a type: whether they have an equality, an order, a hash and a hash with a seed.
#[derive(Clone, Copy)]
struct Parts {
    equality: bool,
    order: bool,
    hashing: bool,
    hashing_extended: bool,
}

const ALL: Parts = Parts { equality: true, order: true, hashing: true, hashing_extended: true };
const NOTHING: Parts =
    Parts { equality: false, order: false, hashing: false, hashing_extended: false };

impl Parts {
    fn and(self, ops: &TypeOps) -> Parts {
        Parts {
            equality: self.equality && ops.eq.is_valid(),
            order: self.order && ops.compare.is_valid(),
            hashing: self.hashing && ops.hash_proc.is_valid(),
            hashing_extended: self.hashing_extended && ops.hash_extended.is_valid(),
        }
    }
}

fn parts(s: &mut Session, type_oid: Oid) -> SqlResult<Parts> {
    // The hash of an anonymous row is looked for when it runs.
    if type_oid == pg_type::RECORDOID {
        return Ok(Parts { equality: true, order: true, ..NOTHING });
    }
    let info = base_type(s, type_oid)?;
    if is_true_array(&info)? {
        return Ok(ALL.and(&*type_ops(s, info.element)?));
    }
    match info.kind {
        pg_type::TYPTYPE_COMPOSITE => {
            let desc = s.relation(info.relation)?.desc.clone();
            let mut parts = ALL;
            for column in desc.attributes.iter().filter(|c| !c.dropped) {
                parts = parts.and(&*type_ops(s, column.type_oid)?);
            }
            Ok(parts)
        }
        pg_type::TYPTYPE_RANGE => range_parts(s, CacheId::Rangetype, info.oid),
        pg_type::TYPTYPE_MULTIRANGE => range_parts(s, CacheId::Rangemultirange, info.oid),
        _ => Ok(NOTHING),
    }
}

fn range_parts(s: &mut Session, cache: CacheId, type_oid: Oid) -> SqlResult<Parts> {
    let row = s.lookup(cache, &[type_oid.into()])?.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for range type {type_oid}"))
    })?;
    let subtype = row.oid(pg_range::RNGSUBTYPE)?;
    Ok(ALL.and(&*type_ops(s, subtype)?))
}

fn work_out(s: &mut Session, type_oid: Oid) -> SqlResult<TypeOps> {
    s.check_stack()?;
    let info = s.catalog().type_info(s, type_oid)?.ok_or_else(|| {
        SqlError::new(states::UNDEFINED_OBJECT, format!("type with OID {type_oid} does not exist"))
    })?;
    if !info.row.bool(pg_type::TYPISDEFINED)? {
        let name = info.row.str(pg_type::TYPNAME)?;
        return Err(SqlError::new(
            states::UNDEFINED_OBJECT,
            format!("type \"{name}\" is only a shell"),
        ));
    }
    let btree = default_family(s, type_oid, pg_am::BTREE_AM_OID)?;
    let hash = default_family(s, type_oid, pg_am::HASH_AM_OID)?;
    let hash_eq = own_member(s, hash, HASH_EQUAL)?;
    let mut ops = TypeOps {
        btree,
        hash,
        eq: own_member(s, btree, EQUAL)?,
        lt: own_member(s, btree, LESS)?,
        gt: own_member(s, btree, GREATER)?,
        compare: own_proc(s, btree, ORDER_PROC)?,
        ..TypeOps::default()
    };
    if !ops.eq.is_valid() {
        ops.eq = hash_eq;
    }
    let general = matches!(ops.eq, ARRAY_EQ | RECORD_EQ)
        || matches!(ops.lt, ARRAY_LT | RECORD_LT)
        || matches!(ops.gt, ARRAY_GT | RECORD_GT)
        || hash.0.is_valid();
    let parts = if general { parts(s, type_oid)? } else { NOTHING };
    let keep = |oid: Oid, needs: bool, has: bool| if needs && !has { Oid::INVALID } else { oid };
    ops.eq = keep(ops.eq, matches!(ops.eq, ARRAY_EQ | RECORD_EQ), parts.equality);
    ops.lt = keep(ops.lt, matches!(ops.lt, ARRAY_LT | RECORD_LT), parts.order);
    ops.gt = keep(ops.gt, matches!(ops.gt, ARRAY_GT | RECORD_GT), parts.order);
    let of_parts = matches!(ops.compare, functions::F_BTARRAYCMP | functions::F_BTRECORDCMP);
    ops.compare = keep(ops.compare, of_parts, parts.order);
    // A hash is of use only with the equality it goes with.
    if !ops.eq.is_valid() || ops.eq == hash_eq {
        ops.hash_proc = own_proc(s, hash, HASH_PROC)?;
        ops.hash_extended = own_proc(s, hash, HASH_EXTENDED_PROC)?;
        let of_parts = matches!(
            ops.hash_proc,
            functions::F_HASH_ARRAY
                | functions::F_HASH_RECORD
                | functions::F_HASH_RANGE
                | functions::F_HASH_MULTIRANGE
        );
        ops.hash_proc = keep(ops.hash_proc, of_parts, parts.hashing);
        let of_parts = matches!(
            ops.hash_extended,
            functions::F_HASH_ARRAY_EXTENDED
                | functions::F_HASH_RECORD_EXTENDED
                | functions::F_HASH_RANGE_EXTENDED
                | functions::F_HASH_MULTIRANGE_EXTENDED
        );
        ops.hash_extended = keep(ops.hash_extended, of_parts, parts.hashing_extended);
    }
    Ok(ops)
}

fn own_member(s: &mut Session, (family, input): (Oid, Oid), strategy: i16) -> SqlResult<Oid> {
    if family.is_valid() {
        opfamily_member(s, family, input, input, strategy)
    } else {
        Ok(Oid::INVALID)
    }
}

fn own_proc(s: &mut Session, (family, input): (Oid, Oid), number: i16) -> SqlResult<Oid> {
    if family.is_valid() {
        opfamily_proc(s, family, input, input, number)
    } else {
        Ok(Oid::INVALID)
    }
}

/// The operator of a family that searches with a strategy, or 0.
pub fn opfamily_member(
    s: &mut Session,
    family: Oid,
    left: Oid,
    right: Oid,
    strategy: i16,
) -> SqlResult<Oid> {
    let keys = [family.into(), left.into(), right.into(), strategy.into()];
    match s.lookup(CacheId::Amopstrategy, &keys)? {
        Some(row) => row.oid(pg_amop::AMOPOPR),
        None => Ok(Oid::INVALID),
    }
}

/// The support function of a family, or 0.
pub fn opfamily_proc(
    s: &mut Session,
    family: Oid,
    left: Oid,
    right: Oid,
    number: i16,
) -> SqlResult<Oid> {
    let keys = [family.into(), left.into(), right.into(), number.into()];
    match s.lookup(CacheId::Amprocnum, &keys)? {
        Some(row) => row.oid(pg_amproc::AMPROC),
        None => Ok(Oid::INVALID),
    }
}

/// The family of the default class of a type in an access method, and the type the class works on.
fn default_family(s: &mut Session, type_oid: Oid, method: Oid) -> SqlResult<(Oid, Oid)> {
    let class = default_opclass(s, type_oid, method)?;
    if !class.is_valid() {
        return Ok((Oid::INVALID, Oid::INVALID));
    }
    let row = s
        .lookup(CacheId::Claoid, &[class.into()])?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for opclass {class}")))?;
    Ok((row.oid(pg_opclass::OPCFAMILY)?, row.oid(pg_opclass::OPCINTYPE)?))
}

/// The class an access method uses for a type when the index names none, or 0.
pub fn default_opclass(s: &mut Session, type_oid: Oid, method: Oid) -> SqlResult<Oid> {
    let info = base_type(s, type_oid)?;
    let category = info.row.char(pg_type::TYPCATEGORY)?;
    let (mut exact, mut preferred, mut compatible) = (0, 0, 0);
    let mut result = Oid::INVALID;
    let catalog = s.catalog();
    for class in catalog.list(s, CacheId::Claamnamensp, &[method.into()])? {
        if !class.bool(pg_opclass::OPCDEFAULT)? {
            continue;
        }
        let input = class.oid(pg_opclass::OPCINTYPE)?;
        let oid = class.oid(pg_opclass::OID)?;
        if input == info.oid {
            exact += 1;
            result = oid;
        } else if exact == 0 && binary_coercible(s, info.oid, input)? {
            let input = s.type_info(input)?;
            if input.row.char(pg_type::TYPCATEGORY)? == category
                && input.row.bool(pg_type::TYPISPREFERRED)?
            {
                preferred += 1;
                result = oid;
            } else if preferred == 0 {
                compatible += 1;
                result = oid;
            }
        }
    }
    if exact > 1 {
        let name = catalog::format_type(s, info.oid)?;
        return Err(SqlError::new(
            states::DUPLICATE_OBJECT,
            format!("there are multiple default operator classes for data type {name}"),
        ));
    }
    let found = exact == 1 || preferred == 1 || (preferred == 0 && compatible == 1);
    Ok(if found { result } else { Oid::INVALID })
}

/// Whether a value of a type is a value of another one as it is.
pub fn binary_coercible(s: &mut Session, from: Oid, to: Oid) -> SqlResult<bool> {
    if from == to
        || matches!(to, pg_type::ANYOID | pg_type::ANYELEMENTOID | pg_type::ANYCOMPATIBLEOID)
    {
        return Ok(true);
    }
    if !from.is_valid() {
        return Ok(false);
    }
    let info = base_type(s, from)?;
    if info.oid == to {
        return Ok(true);
    }
    let general = match to {
        pg_type::ANYARRAYOID | pg_type::ANYCOMPATIBLEARRAYOID => is_true_array(&info)?,
        pg_type::ANYNONARRAYOID | pg_type::ANYCOMPATIBLENONARRAYOID => !is_true_array(&info)?,
        pg_type::ANYENUMOID => info.kind == pg_type::TYPTYPE_ENUM,
        pg_type::ANYRANGEOID | pg_type::ANYCOMPATIBLERANGEOID => {
            info.kind == pg_type::TYPTYPE_RANGE
        }
        pg_type::ANYMULTIRANGEOID | pg_type::ANYCOMPATIBLEMULTIRANGEOID => {
            info.kind == pg_type::TYPTYPE_MULTIRANGE
        }
        pg_type::RECORDOID => info.relation.is_valid(),
        pg_type::RECORDARRAYOID => {
            is_true_array(&info)? && base_type(s, info.element)?.relation.is_valid()
        }
        _ => false,
    };
    if general {
        return Ok(true);
    }
    let keys: [Datum; 2] = [info.oid.into(), to.into()];
    Ok(match s.lookup(CacheId::Castsourcetarget, &keys)? {
        Some(cast) => {
            cast.char(pg_cast::CASTMETHOD)? == COERCION_METHOD_BINARY
                && cast.char(pg_cast::CASTCONTEXT)? == COERCION_CODE_IMPLICIT
        }
        None => false,
    })
}

const COERCION_METHOD_BINARY: u8 = b'b';
const COERCION_CODE_IMPLICIT: u8 = b'i';

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_core::ids::pg_type::{
        INT4ARRAYOID, INT4OID, INT4RANGEOID, JSONOID, POINTOID, RECORDOID, TEXTOID, VARCHAROID,
        XIDOID,
    };
    use teseladb_rel_testkit::Kit;

    #[test]
    fn a_type_has_the_operators_of_its_default_classes() {
        let s = &mut Kit::new(&[]).session;
        let int = type_ops(s, INT4OID).unwrap();
        assert_eq!((int.eq, int.lt, int.gt), (Oid(96), Oid(97), Oid(521)));
        assert_eq!((int.compare, int.hash_proc), (functions::F_BTINT4CMP, functions::F_HASHINT4));
        // Those of the type it can be read as.
        let (varchar, text) = (type_ops(s, VARCHAROID).unwrap(), type_ops(s, TEXTOID).unwrap());
        assert_eq!(varchar, text);
    }

    #[test]
    fn a_type_with_only_a_hash_has_an_equality_and_no_order() {
        let s = &mut Kit::new(&[]).session;
        let xid = type_ops(s, XIDOID).unwrap();
        assert!(xid.eq.is_valid() && xid.hash_proc.is_valid());
        assert!(!xid.lt.is_valid() && !xid.compare.is_valid());
        assert_eq!(*type_ops(s, JSONOID).unwrap(), TypeOps::default());
    }

    #[test]
    fn an_array_is_compared_when_its_elements_are() {
        let s = &mut Kit::new(&[]).session;
        let ints = type_ops(s, INT4ARRAYOID).unwrap();
        assert_eq!((ints.eq, ints.hash_proc), (ARRAY_EQ, functions::F_HASH_ARRAY));
        let points = s.type_info(POINTOID).unwrap().array;
        let points = type_ops(s, points).unwrap();
        assert_eq!((points.eq, points.compare, points.hash_proc), Default::default());
        let range = type_ops(s, INT4RANGEOID).unwrap();
        assert_eq!(range.hash_proc, functions::F_HASH_RANGE);
    }

    #[test]
    fn a_row_is_compared_when_its_columns_are() {
        let kit = &mut Kit::new(&[]);
        let good = kit.table("good", &[("a", INT4OID), ("b", TEXTOID)], &["a"]);
        let bad = kit.table("bad", &[("a", INT4OID), ("p", POINTOID)], &["a"]);
        let s = &mut kit.session;
        let mut parts_of = |table| {
            let desc = s.relation(table).unwrap().desc.clone();
            desc.attributes.iter().fold(ALL, |all, c| all.and(&type_ops(s, c.type_oid).unwrap()))
        };
        let (good, bad) = (parts_of(good), parts_of(bad));
        assert!(good.equality && good.order && good.hashing && good.hashing_extended);
        assert!(!bad.equality && !bad.order && !bad.hashing);
        // Of a row without a type nothing is known until it runs, and its hash is not given.
        let record = type_ops(s, RECORDOID).unwrap();
        assert_eq!((record.eq, record.hash_proc), (RECORD_EQ, Oid::INVALID));
    }

    #[test]
    fn a_missing_type_is_an_error() {
        let s = &mut Kit::new(&[]).session;
        let error = type_ops(s, Oid(9_999_999)).unwrap_err();
        assert_eq!(error.message, "type with OID 9999999 does not exist");
        assert!(binary_coercible(s, VARCHAROID, TEXTOID).unwrap());
        assert!(!binary_coercible(s, INT4OID, TEXTOID).unwrap());
        assert!(binary_coercible(s, INT4ARRAYOID, pg_type::ANYARRAYOID).unwrap());
    }
}
