//! What the executor asks the catalogs about operators, their families and the functions of a type. Translated from
//! utils/cache/lsyscache.c and utils/cache/typcache.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_catalog::access_method::builtin_method;
use teseladb_rel_core::ids::{
    pg_amop, pg_amproc, pg_cast, pg_opclass, pg_operator, pg_proc, pg_type,
};
use teseladb_rel_core::{
    CacheId, Datum, FnCall, FnInfo, FnState, HashMap, Oid, Session, SqlError, SqlResult, functions,
    states,
};

use crate::expr::plain_tid;
use crate::typing::type_name;

/// The access methods whose families say what an operator does.
pub(crate) const BTREE: Oid = Oid(403);
const HASH: Oid = Oid(405);
/// The strategies of a B-tree.
pub(crate) const LESS: i16 = 1;
pub(crate) const EQUAL: i16 = 3;
pub(crate) const GREATER: i16 = 5;
/// The support function that compares, and the one that hashes.
const ORDER_PROC: i16 = 1;
const HASH_PROC: i16 = 1;

/// The functions of a type by its default classes of operators.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TypeOps {
    /// The function that compares two values, 0 without one.
    pub compare: Oid,
    /// The function of `=`.
    pub equal: Oid,
    /// The function that hashes a value.
    pub hash: Oid,
}

#[derive(Default)]
struct TypeCache {
    version: u64,
    types: HashMap<Oid, TypeOps>,
}

/// The function an operator calls.
pub(crate) fn operator_function(s: &mut Session, operator: Oid) -> SqlResult<Oid> {
    s.need(CacheId::Operoid, &[operator.into()])?.oid(pg_operator::OPRCODE)
}

/// A place of an operator in a family: the family, its method, the strategy and the types of its sides.
struct Place {
    family: Oid,
    method: Oid,
    /// Whether the method orders, as the B-tree and those with its handler do.
    ordered: bool,
    strategy: i16,
    left: Oid,
    right: Oid,
}

fn places(s: &mut Session, operator: Oid) -> SqlResult<Vec<Place>> {
    places_for(s, operator, pg_amop::AMOP_SEARCH)
}

/// The places of an operator, to search or to order by it.
fn places_for(s: &mut Session, operator: Oid, purpose: u8) -> SqlResult<Vec<Place>> {
    let keys = [operator.into(), purpose.into()];
    let rows = s.catalog().list(s, CacheId::Amopopid, &keys)?;
    rows.iter()
        .map(|row| {
            let method = row.oid(pg_amop::AMOPMETHOD)?;
            Ok(Place {
                family: row.oid(pg_amop::AMOPFAMILY)?,
                method,
                ordered: builtin_method(s, method)? == Some(BTREE),
                strategy: row.need(pg_amop::AMOPSTRATEGY)?.as_i16()?,
                left: row.oid(pg_amop::AMOPLEFTTYPE)?,
                right: row.oid(pg_amop::AMOPRIGHTTYPE)?,
            })
        })
        .collect()
}

/// The strategy of an operator in the family of a class, and the type of its right side.
pub(crate) fn strategy_in(
    s: &mut Session,
    operator: Oid,
    class: Oid,
    ordering: bool,
) -> SqlResult<(i16, Oid)> {
    let family = s.need(CacheId::Claoid, &[class.into()])?.oid(pg_opclass::OPCFAMILY)?;
    let purpose = if ordering { pg_amop::AMOP_ORDER } else { pg_amop::AMOP_SEARCH };
    let found = places_for(s, operator, purpose)?;
    let place = found.iter().find(|p| p.family == family).ok_or_else(|| {
        SqlError::internal(format!("operator {operator} is not a member of opfamily {family}"))
    })?;
    Ok((place.strategy, place.right))
}

/// The type of the right side of an operator, when it is the equality of the family of a class.
pub(crate) fn equal_in(s: &mut Session, operator: Oid, class: Oid) -> SqlResult<Option<Oid>> {
    let family = s.need(CacheId::Claoid, &[class.into()])?.oid(pg_opclass::OPCFAMILY)?;
    let found = places(s, operator)?;
    let place = found.iter().find(|p| p.family == family && p.ordered && p.strategy == EQUAL);
    Ok(place.map(|p| p.right))
}

/// The support function of a family for two types, 0 without one.
pub(crate) fn support(
    s: &mut Session,
    family: Oid,
    left: Oid,
    right: Oid,
    number: i16,
) -> SqlResult<Oid> {
    let keys = [family.into(), left.into(), right.into(), number.into()];
    s.lookup(CacheId::Amprocnum, &keys)?.map_or(Ok(Oid::INVALID), |r| r.oid(pg_amproc::AMPROC))
}

/// The function that compares for an operator of order, and whether the order is from the greatest.
pub(crate) fn sort_function(s: &mut Session, operator: Oid) -> SqlResult<(Oid, bool)> {
    let found = places(s, operator)?;
    let place = found
        .iter()
        .find(|p| p.ordered && matches!(p.strategy, LESS | GREATER) && p.left == p.right)
        .ok_or_else(|| {
            SqlError::internal(format!("operator {operator} is not a valid ordering operator"))
        })?;
    Ok((order_function(s, place.family, place.left, place.right)?, place.strategy == GREATER))
}

/// The function of the equality of the same family as an operator of order.
pub(crate) fn equality_of(s: &mut Session, operator: Oid) -> SqlResult<Oid> {
    let missing = || {
        SqlError::internal(format!("missing equality operator for ordering operator {operator}"))
    };
    for place in places(s, operator)?.iter().filter(|p| p.ordered) {
        let keys = [place.family.into(), place.left.into(), place.right.into(), EQUAL.into()];
        if let Some(row) = s.lookup(CacheId::Amopstrategy, &keys)? {
            let equality = row.oid(pg_amop::AMOPOPR)?;
            return operator_function(s, equality);
        }
    }
    Err(missing())
}

/// Whether the function of an operator gives a null for one.
pub(crate) fn is_strict(s: &mut Session, operator: Oid) -> SqlResult<bool> {
    let function = operator_function(s, operator)?;
    Ok(s.function(function)?.strict)
}

/// The functions that compare the two sides of an operator in a family, and the operator's strategy there.
pub(crate) fn family_compare(
    s: &mut Session,
    operator: Oid,
    family: Oid,
) -> SqlResult<(Oid, i16, Oid, Oid)> {
    let found = places(s, operator)?;
    let place = found.iter().find(|p| p.family == family).ok_or_else(|| {
        SqlError::internal(format!("operator {operator} is not a member of opfamily {family}"))
    })?;
    let function = order_function(s, family, place.left, place.right)?;
    Ok((function, place.strategy, place.left, place.right))
}

/// The function of a family that compares two types.
fn order_function(s: &mut Session, family: Oid, left: Oid, right: Oid) -> SqlResult<Oid> {
    let function = support(s, family, left, right, ORDER_PROC)?;
    if !function.is_valid() {
        return Err(SqlError::internal(format!(
            "missing support function {ORDER_PROC}({left},{right}) in opfamily {family}"
        )));
    }
    Ok(function)
}

/// The functions that hash the left and the right side of an operator of equality.
pub(crate) fn hash_functions(s: &mut Session, operator: Oid) -> SqlResult<(Oid, Oid)> {
    for place in places(s, operator)?.iter().filter(|p| p.method == HASH && p.strategy == 1) {
        let left = support(s, place.family, place.left, place.left, HASH_PROC)?;
        let right = support(s, place.family, place.right, place.right, HASH_PROC)?;
        if left.is_valid() && right.is_valid() {
            return Ok((left, right));
        }
    }
    Err(SqlError::internal(format!("could not find hash function for hash operator {operator}")))
}

/// The operators that compare two values of the left type and two of the right type as an operator between both does.
pub(crate) fn same_side_operators(s: &mut Session, operator: Oid) -> SqlResult<(Oid, Oid)> {
    for place in places(s, operator)?.iter().filter(|p| p.method == HASH && p.strategy == 1) {
        let mut side = |oid: Oid| {
            let keys = [place.family.into(), oid.into(), oid.into(), 1i16.into()];
            s.lookup(CacheId::Amopstrategy, &keys)?
                .map_or(Ok(Oid::INVALID), |r| r.oid(pg_amop::AMOPOPR))
        };
        let (left, right) = (side(place.left)?, side(place.right)?);
        if left.is_valid() && right.is_valid() {
            return Ok((left, right));
        }
    }
    Err(SqlError::internal(format!(
        "could not find compatible hash operator for operator {operator}"
    )))
}

/// The default class of operators of a type for a method: its family and the type it was declared for.
fn default_class(s: &mut Session, oid: Oid, method: Oid) -> SqlResult<Option<(Oid, Oid)>> {
    let filter = [(pg_opclass::OPCMETHOD, method.into()), (pg_opclass::OPCDEFAULT, true.into())];
    let classes = s.catalog().known(s, pg_opclass::OPERATOR_CLASS_RELATION_ID, &filter)?;
    let of = |wanted: Oid| {
        classes
            .iter()
            .find(|c| c.oid(pg_opclass::OPCINTYPE) == Ok(wanted))
            .map(|c| Ok((c.oid(pg_opclass::OPCFAMILY)?, wanted)))
            .transpose()
    };
    if let Some(found) = of(oid)? {
        return Ok(Some(found));
    }
    let info = s.type_info(oid)?;
    let general = match info.kind {
        pg_type::TYPTYPE_ENUM => pg_type::ANYENUMOID,
        pg_type::TYPTYPE_COMPOSITE => pg_type::RECORDOID,
        pg_type::TYPTYPE_RANGE => pg_type::ANYRANGEOID,
        pg_type::TYPTYPE_MULTIRANGE => pg_type::ANYMULTIRANGEOID,
        _ if info.element.is_valid() && info.layout.length == -1 => pg_type::ANYARRAYOID,
        _ => Oid::INVALID,
    };
    if general.is_valid() {
        return of(general);
    }
    // A type that is another one with the same bytes uses its class; a preferred type goes first.
    let casts = s.catalog().known(
        s,
        pg_cast::CAST_RELATION_ID,
        &[(pg_cast::CASTSOURCE, oid.into()), (pg_cast::CASTMETHOD, b'b'.into())],
    )?;
    let mut found = None;
    for cast in casts.iter() {
        if cast.char(pg_cast::CASTCONTEXT)? != b'i' {
            continue;
        }
        let target = cast.oid(pg_cast::CASTTARGET)?;
        if let Some(class) = of(target)? {
            let preferred = s.type_info(target)?.row.bool(pg_type::TYPISPREFERRED)?;
            if preferred || found.is_none() {
                found = Some(class);
            }
            if preferred {
                break;
            }
        }
    }
    Ok(found)
}

/// The functions a type compares and hashes with.
pub(crate) fn type_ops(s: &mut Session, oid: Oid) -> SqlResult<TypeOps> {
    let version = s.catalog().version(s);
    let cache = s.slot::<TypeCache>();
    if cache.version != version {
        *cache = TypeCache { version, types: HashMap::default() };
    }
    if let Some(ops) = cache.types.get(&oid) {
        return Ok(*ops);
    }
    let info = s.type_info(oid)?;
    if info.kind == pg_type::TYPTYPE_DOMAIN {
        return type_ops(s, info.base);
    }
    let mut ops = TypeOps::default();
    if let Some((family, of)) = default_class(s, oid, BTREE)? {
        ops.compare = support(s, family, of, of, ORDER_PROC)?;
        let keys = [family.into(), of.into(), of.into(), EQUAL.into()];
        if let Some(row) = s.lookup(CacheId::Amopstrategy, &keys)? {
            ops.equal = operator_function(s, row.oid(pg_amop::AMOPOPR)?)?;
        }
    }
    if let Some((family, of)) = default_class(s, oid, HASH)? {
        ops.hash = support(s, family, of, of, HASH_PROC)?;
        if !ops.equal.is_valid() {
            let keys = [family.into(), of.into(), of.into(), 1i16.into()];
            if let Some(row) = s.lookup(CacheId::Amopstrategy, &keys)? {
                ops.equal = operator_function(s, row.oid(pg_amop::AMOPOPR)?)?;
            }
        }
    }
    s.slot::<TypeCache>().types.insert(oid, ops);
    Ok(ops)
}

/// The function that compares two values of a type, or the error of a type without order.
pub(crate) fn need_compare(s: &mut Session, oid: Oid) -> SqlResult<Oid> {
    let function = type_ops(s, oid)?.compare;
    if function.is_valid() {
        return Ok(function);
    }
    let name = type_name(s, oid);
    Err(SqlError::new(
        states::UNDEFINED_FUNCTION,
        format!("could not identify a comparison function for type {name}"),
    ))
}

/// Fails when the role cannot call a function. Without a list of grants everyone can.
pub(crate) fn check_execute(s: &mut Session, function: Oid) -> SqlResult<()> {
    let user = s.user;
    check_execute_as(s, user, function, "function")
}

/// The same for another role, with what the function is for the error.
pub(crate) fn check_execute_as(
    s: &mut Session,
    user: Oid,
    function: Oid,
    what: &str,
) -> SqlResult<()> {
    let row = s.need(CacheId::Procoid, &[function.into()])?;
    if row.get(pg_proc::PROACL).is_none() {
        return Ok(());
    }
    let args = [Some(user.into()), Some(function.into()), Some(Datum::text("EXECUTE"))];
    let allowed = s.call(functions::F_HAS_FUNCTION_PRIVILEGE_OID_OID_TEXT, Oid::INVALID, &args)?;
    if allowed == Some(true.into()) {
        return Ok(());
    }
    let what =
        if row.char(pg_proc::PROKIND)? == pg_proc::PROKIND_PROCEDURE { "procedure" } else { what };
    Err(SqlError::new(
        states::INSUFFICIENT_PRIVILEGE,
        format!("permission denied for {what} {}", row.str(pg_proc::PRONAME)?),
    ))
}

/// A function ready to be called many times, with what it keeps between calls.
pub(crate) struct Site {
    pub info: Rc<FnInfo>,
    pub collation: Oid,
    pub state: FnState,
    /// Whether it takes a `ctid`, which between nodes carries the place of its row.
    tids: bool,
}

impl Site {
    /// The function, with the types `pg_proc` declares.
    pub fn new(s: &mut Session, function: Oid, collation: Oid) -> SqlResult<Site> {
        let info = s.function(function)?;
        let tids = info.arg_types.contains(&pg_type::TIDOID);
        Ok(Site { info, collation, state: FnState::default(), tids })
    }

    /// The function with the types of this call.
    pub fn typed(mut self, args: Vec<Oid>, result: Oid, variadic: bool) -> Site {
        self.tids = args.contains(&pg_type::TIDOID);
        self.info = Rc::new(FnInfo {
            arg_types: args,
            result_type: result,
            variadic,
            ..(*self.info).clone()
        });
        self
    }

    /// Calls it.
    pub fn call(&mut self, s: &mut Session, args: &[Option<Datum>]) -> SqlResult<Option<Datum>> {
        let plain: Vec<_>;
        let args = if self.tids {
            let is_tid = |at: usize| self.info.arg_types.get(at) == Some(&pg_type::TIDOID);
            let given = args.iter().cloned().enumerate();
            plain = given.map(|(at, a)| if is_tid(at) { a.map(plain_tid) } else { a }).collect();
            &plain[..]
        } else {
            args
        };
        s.invoke(&mut FnCall {
            args,
            collation: self.collation,
            info: &self.info,
            state: &mut self.state,
        })
    }

    /// Calls a function that gives a boolean; a null is `false`.
    pub fn test(&mut self, s: &mut Session, args: &[Option<Datum>]) -> SqlResult<bool> {
        self.call(s, args)?.map_or(Ok(false), |v| v.as_bool())
    }
}

/// Calls a function of the reference that has no row in `pg_proc`. The crate that writes it registers it in the table of
/// functions under its own name.
pub(crate) fn call_unlisted(
    s: &mut Session,
    name: &'static str,
    types: Vec<Oid>,
    result: Oid,
    args: &[Option<Datum>],
    soft: bool,
) -> SqlResult<(Option<Datum>, FnState)> {
    let info = FnInfo {
        oid: Oid::INVALID,
        name: Rc::from(name),
        source: Rc::from(name),
        language: teseladb_rel_core::ids::pg_language::INTERNALLANGUAGE_ID,
        strict: false,
        returns_set: false,
        arg_types: types,
        result_type: result,
        variadic: false,
        function: s.functions().get(name),
    };
    let mut state = FnState { soft_error: soft.then_some(None), ..FnState::default() };
    let value =
        s.invoke(&mut FnCall { args, collation: Oid::INVALID, info: &info, state: &mut state })?;
    Ok((value, state))
}
