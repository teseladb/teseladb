//! What the indexes and their access methods can do: utils/adt/amutils.c of the reference (see NOTICE), and what each
//! method answers for itself.

use teseladb_rel_catalog::access_method::{IndexMethod, builtin_method, index_method};
use teseladb_rel_catalog::forms::{Form, PgAm, PgAmop, PgClass, PgIndex, PgOpclass};
use teseladb_rel_catalog::lsyscache::{
    get_index_column_opclass, get_op_rettype, get_opclass_opfamily_and_input_type,
    get_opfamily_proc,
};
use teseladb_rel_core::ids::{pg_am, pg_amop, pg_class, pg_opclass};
use teseladb_rel_core::index_support::{self, PLACEHOLDER, SpgConfig};
use teseladb_rel_core::{CacheId, FnCall, Oid, Session, SqlResult};
use teseladb_rel_plan::info::rel::AmRoutine;

use super::Answer;

/// The bits of `pg_index.indoption`.
const DESCENDING: i16 = 1;
const NULLS_FIRST: i16 = 2;
/// The support functions of GiST.
const COMPRESS: i16 = 3;
const DISTANCE: i16 = 8;
const FETCH: i16 = 9;
/// The one of SP-GiST that says how a class is.
const CONFIG: i16 = 1;

/// `pg_indexam_has_property`.
pub(super) fn of_method(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let name = call.arg_str(1)?.to_ascii_lowercase();
    let method = call.arg_oid(0)?;
    let Some(of) = known(s, method)? else { return Ok(None) };
    Ok(match name.as_str() {
        "can_order" => Some(of.ordered),
        "can_unique" => Some(of.unique),
        "can_multi_col" => Some(of.several_columns),
        "can_exclude" => Some(of.one_by_one),
        "can_include" => Some(of.include),
        _ => None,
    }
    .map(Into::into))
}

/// `pg_index_has_property`.
pub(super) fn of_index(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let name = call.arg_str(1)?.to_ascii_lowercase();
    let Some((method, _)) = index(s, call.arg_oid(0)?)? else { return Ok(None) };
    let Some(of) = known(s, method)? else { return Ok(None) };
    Ok(match name.as_str() {
        "clusterable" => Some(of.clusterable),
        "index_scan" => Some(of.one_by_one),
        "bitmap_scan" => Some(reads(method).has_getbitmap),
        "backward_scan" => Some(of.backward),
        _ => None,
    }
    .map(Into::into))
}

/// `pg_index_column_has_property`.
pub(super) fn of_column(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let (oid, number) = (call.arg_oid(0)?, call.arg_i32(1)?);
    let name = call.arg_str(2)?.to_ascii_lowercase();
    let Some((method, columns)) = index(s, oid)? else { return Ok(None) };
    let Some(number) = i16::try_from(number).ok().filter(|n| (1..=columns).contains(n)) else {
        return Ok(None);
    };
    let Some(of) = known(s, method)? else { return Ok(None) };
    let Some(row) = s.lookup(CacheId::Indexrelid, &[oid.into()])? else { return Ok(None) };
    let form = PgIndex::of(&row)?;
    // Of a column that is only included most is not known.
    let is_key = !of.include || number <= form.indnkeyatts;
    let options = form.indoption.0.get(usize::from(number.unsigned_abs()) - 1);
    let options = options.copied().unwrap_or_default();
    let of_key = |value: bool| is_key.then_some(value);
    Ok(match name.as_str() {
        "asc" => of_key(of.ordered && options & DESCENDING == 0),
        "desc" => of_key(of.ordered && options & DESCENDING != 0),
        "nulls_first" => of_key(of.ordered && options & NULLS_FIRST != 0),
        "nulls_last" => of_key(of.ordered && options & NULLS_FIRST == 0),
        "orderable" => Some(is_key && of.ordered),
        "distance_orderable" => distance(s, method, oid, number, is_key && of.orders_by_operator)?,
        "returnable" => returnable(s, method, oid, number)?,
        "search_array" => of_key(reads(method).search_array),
        "search_nulls" => of_key(reads(method).search_nulls),
        _ => None,
    }
    .map(Into::into))
}

/// `pg_indexam_progress_phasename`: only the trees say what they are doing.
pub(super) fn phase_name(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    const PHASES: [&str; 5] = [
        "initializing",
        "scanning table",
        "sorting live tuples",
        "sorting dead tuples",
        "loading tuples in tree",
    ];
    let method = call.arg_oid(0)?;
    if known(s, method)?.is_none() || builtin_method(s, method)? != Some(pg_am::BTREE_AM_OID) {
        return Ok(None);
    }
    let place = usize::try_from(call.arg_i64(1)? - 1).ok();
    Ok(place.and_then(|place| PHASES.get(place)).map(|name| (*name).into()))
}

fn reads(method: Oid) -> AmRoutine {
    AmRoutine::of(method).unwrap_or_default()
}

/// What a method can do, if it is one of indexes.
fn known(s: &mut Session, method: Oid) -> SqlResult<Option<IndexMethod>> {
    let Some(row) = s.lookup(CacheId::Amoid, &[method.into()])? else { return Ok(None) };
    let form = PgAm::of(&row)?;
    if form.amtype != pg_am::AMTYPE_INDEX || !form.amhandler.is_valid() {
        return Ok(None);
    }
    index_method(s, form.amhandler).map(Some)
}

/// The method of an index, that of the initial catalogs for one with its handler, and how many columns it has.
fn index(s: &mut Session, oid: Oid) -> SqlResult<Option<(Oid, i16)>> {
    let Some(row) = s.lookup(CacheId::Reloid, &[oid.into()])? else { return Ok(None) };
    let form = PgClass::of(&row)?;
    let kinds = [pg_class::RELKIND_INDEX, pg_class::RELKIND_PARTITIONED_INDEX];
    if !kinds.contains(&form.relkind) {
        return Ok(None);
    }
    let method = builtin_method(s, form.relam)?.unwrap_or(form.relam);
    Ok(Some((method, form.relnatts)))
}

/// The family of the class of a column and the type it is for.
fn class_of(s: &mut Session, index: Oid, number: i16) -> SqlResult<Option<(Oid, Oid)>> {
    let class = get_index_column_opclass(s, index, number)?;
    if class.is_valid() { get_opclass_opfamily_and_input_type(s, class) } else { Ok(None) }
}

/// Whether the rows can be read by how near they are. `can` is what the method says of all its columns.
fn distance(
    s: &mut Session,
    method: Oid,
    index: Oid,
    number: i16,
    can: bool,
) -> SqlResult<Option<bool>> {
    if !matches!(method, pg_am::GIST_AM_OID | pg_am::SPGIST_AM_OID) {
        // The other methods that order by an operator are those of the vectors, which do it by their first column.
        return Ok(Some(can && number == 1));
    }
    let Some((family, of)) = class_of(s, index, number)? else { return Ok(None) };
    if method == pg_am::GIST_AM_OID {
        return Ok(Some(get_opfamily_proc(s, family, of, of, DISTANCE)?.is_valid()));
    }
    for operator in s.catalog().scan(s, PgAmop::CATALOG, &[(pg_amop::AMOPFAMILY, family.into())])? {
        let operator = PgAmop::of(&operator)?;
        if operator.amoppurpose != pg_amop::AMOP_ORDER
            || (operator.amoplefttype != of && operator.amoprighttype != of)
        {
            continue;
        }
        let result = get_op_rettype(s, operator.amopopr)?;
        if orders(s, operator.amopsortfamily, result)? {
            return Ok(Some(true));
        }
    }
    Ok(Some(false))
}

/// `opfamily_can_sort_type`: whether a family of trees has a class for a type.
fn orders(s: &mut Session, family: Oid, of: Oid) -> SqlResult<bool> {
    let filter = [(pg_opclass::OPCFAMILY, family.into())];
    for class in s.catalog().scan(s, PgOpclass::CATALOG, &filter)? {
        let class = PgOpclass::of(&class)?;
        if class.opcmethod == pg_am::BTREE_AM_OID && class.opcintype == of {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the index gives back the value of a column.
fn returnable(s: &mut Session, method: Oid, index: Oid, number: i16) -> SqlResult<Option<bool>> {
    Ok(match method {
        pg_am::BTREE_AM_OID => Some(true),
        pg_am::GIST_AM_OID => match class_of(s, index, number)? {
            Some((family, of)) => Some(
                get_opfamily_proc(s, family, of, of, FETCH)?.is_valid()
                    || !get_opfamily_proc(s, family, of, of, COMPRESS)?.is_valid(),
            ),
            None => None,
        },
        pg_am::SPGIST_AM_OID if number > 1 => Some(true),
        pg_am::SPGIST_AM_OID => match class_of(s, index, number)? {
            Some((family, of)) => {
                let function = get_opfamily_proc(s, family, of, of, CONFIG)?;
                let args = [const { Some(PLACEHOLDER) }; 2];
                let asked = SpgConfig { attribute: of, ..SpgConfig::default() };
                let config = index_support::call(s, function, Oid::INVALID, &args, &None, asked)?.1;
                Some(config.can_return_data)
            }
            None => Some(false),
        },
        _ => Some(false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::kit;

    /// As `hnswproperty` and `ivfflatproperty` say.
    #[test]
    fn an_index_of_vectors_orders_by_distance_in_its_first_column() {
        let mut kit = kit();
        let s = &mut kit.session;
        let (method, index) = (Oid(20_000), Oid(20_001));
        assert_eq!(distance(s, method, index, 1, true).unwrap(), Some(true));
        assert_eq!(distance(s, method, index, 2, true).unwrap(), Some(false));
        assert_eq!(distance(s, pg_am::BTREE_AM_OID, index, 1, false).unwrap(), Some(false));
    }
}
