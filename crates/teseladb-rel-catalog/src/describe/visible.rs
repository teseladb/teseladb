//! Translated from the functions of SQL of catalog/namespace.c and utils/adt/format_type.c of the reference (see NOTICE).

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::*;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, FnCall, Oid, PgFn, Session, SqlError, SqlResult};

use crate::lsyscache::format_type_extended;
use crate::namespace::{is_other_temp_namespace, is_visible_or_missing, temp};

macro_rules! visible {
    ($($name:literal $catalog:path;)*) => {
        const VISIBLE: &[(&str, PgFn)] = &[$(($name, |s, call| {
            let object = call.arg_oid(0)?;
            Ok(is_visible_or_missing(s, $catalog, object)?.map(Datum::from))
        })),*];
    };
}

visible! {
    "pg_table_is_visible" pg_class::RELATION_RELATION_ID;
    "pg_type_is_visible" pg_type::TYPE_RELATION_ID;
    "pg_function_is_visible" pg_proc::PROCEDURE_RELATION_ID;
    "pg_operator_is_visible" pg_operator::OPERATOR_RELATION_ID;
    "pg_opclass_is_visible" pg_opclass::OPERATOR_CLASS_RELATION_ID;
    "pg_opfamily_is_visible" pg_opfamily::OPERATOR_FAMILY_RELATION_ID;
    "pg_collation_is_visible" pg_collation::COLLATION_RELATION_ID;
    "pg_conversion_is_visible" pg_conversion::CONVERSION_RELATION_ID;
    "pg_statistics_obj_is_visible" pg_statistic_ext::STATISTIC_EXT_RELATION_ID;
    "pg_ts_parser_is_visible" pg_ts_parser::TSPARSER_RELATION_ID;
    "pg_ts_dict_is_visible" pg_ts_dict::TSDICTIONARY_RELATION_ID;
    "pg_ts_template_is_visible" pg_ts_template::TSTEMPLATE_RELATION_ID;
    "pg_ts_config_is_visible" pg_ts_config::TSCONFIG_RELATION_ID;
}

fn my_temp_schema(s: &mut Session, _: &mut FnCall) -> SqlResult<Option<Datum>> {
    Ok(Some(temp::current(s)?.schema.into()))
}

fn other_temp_schema(s: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    Ok(Some(is_other_temp_namespace(s, call.arg_oid(0)?)?.into()))
}

/// The name of a type that may not be there.
pub(super) fn any_type(s: &mut Session, of: Oid, typmod: Option<i32>) -> SqlResult<String> {
    if !of.is_valid() {
        return Ok("-".to_owned());
    }
    Ok(format_type_extended(s, of, typmod, false)?.unwrap_or_else(|| "???".to_owned()))
}

fn format_type(s: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    let Some(of) = call.arg_opt(0).map(Datum::as_oid).transpose()? else { return Ok(None) };
    let typmod = call.arg_opt(1).map(Datum::as_i32).transpose()?;
    Ok(Some(any_type(s, of, typmod)?.as_str().into()))
}

fn oidvectortypes(s: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    let layout = ElementLayout::builtin(pg_type::OIDOID)
        .ok_or_else(|| SqlError::internal("the layout of oid is missing"))?;
    let mut names = Vec::new();
    for of in Array::from_datum(call.arg(0)?, layout)?.values.iter().flatten() {
        names.push(any_type(s, of.as_oid()?, None)?);
    }
    Ok(Some(names.join(", ").as_str().into()))
}

/// The functions of this module.
pub(super) fn functions() -> Vec<(&'static str, PgFn)> {
    let mut all = VISIBLE.to_vec();
    all.extend([
        ("pg_my_temp_schema", my_temp_schema as PgFn),
        ("pg_is_other_temp_schema", other_temp_schema),
        ("format_type", format_type),
        ("oidvectortypes", oidvectortypes),
    ]);
    all
}
