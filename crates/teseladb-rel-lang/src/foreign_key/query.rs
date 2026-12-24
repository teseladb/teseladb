//! The texts of the queries of a foreign key. Translated from utils/adt/ri_triggers.c of the reference (see NOTICE).

use teseladb_rel_catalog::forms::{Form, PgCollation};
use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_core::ids::{pg_class, pg_type};
use teseladb_rel_core::{CacheId, Oid, Relation, Session, SqlError, SqlResult};

use super::info::{Info, Period};
use super::run::Tables;
use crate::operator_text::operator_clause;

/// What a query is for (`RI_PLAN_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum What {
    /// The key of a row of the referencing table.
    Look,
    /// The key of a row of the referenced one, which another row can have now.
    LookAgain,
    CascadeDelete,
    CascadeUpdate,
    NoAction,
    Restrict,
    SetNullOnDelete,
    SetNullOnUpdate,
    SetDefaultOnDelete,
    SetDefaultOnUpdate,
}

impl What {
    /// Whether it reads the referenced table, as its owner.
    pub fn is_on_referenced(self) -> bool {
        matches!(self, What::Look | What::LookAgain)
    }

    /// The tag of its query.
    pub fn tag(self) -> &'static str {
        match self {
            What::Look | What::LookAgain | What::NoAction | What::Restrict => "SELECT",
            What::CascadeDelete => "DELETE",
            _ => "UPDATE",
        }
    }
}

/// A name in quotes, whether it needs them or not: `quoteOneName`.
pub(super) fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// `quoteRelationName`
pub(super) fn table_name(s: &mut Session, table: &Relation) -> SqlResult<String> {
    let schema = get_namespace_name(s, table.namespace)?.unwrap_or_default();
    Ok(format!("{}.{}", quoted(&schema), quoted(&table.name)))
}

/// A table without those that inherit from it, unless they are its partitions.
pub(super) fn only(s: &mut Session, table: &Relation) -> SqlResult<String> {
    let only = if table.kind == pg_class::RELKIND_PARTITIONED_TABLE { "" } else { "ONLY " };
    Ok(format!("{only}{}", table_name(s, table)?))
}

/// The name of a column in quotes, its type and its collation.
pub(super) fn column(table: &Relation, number: i16) -> SqlResult<(String, Oid, Oid)> {
    let of = table.desc.attribute(number).ok_or_else(|| {
        SqlError::internal(format!("a foreign key is over the column {number} of {}", table.name))
    })?;
    Ok((quoted(&of.name), of.type_oid, of.collation))
}

/// `ri_GenerateQualCollation`
pub(super) fn collate(s: &mut Session, collation: Oid) -> SqlResult<String> {
    if !collation.is_valid() {
        return Ok(String::new());
    }
    let row = s.lookup(CacheId::Colloid, &[collation.into()])?.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for collation {collation}"))
    })?;
    let of = PgCollation::of(&row)?;
    let schema = get_namespace_name(s, of.collnamespace)?.unwrap_or_default();
    Ok(format!(" COLLATE {}.{}", quoted(&schema), quoted(&of.collname)))
}

/// The rows of a table with the key in some parameters.
struct WithKey<'a> {
    table: &'a Relation,
    columns: &'a [i16],
    operators: &'a [Oid],
    /// The types of the parameters.
    types: &'a [Oid],
    /// The number of the first one.
    first: usize,
    /// Whether the operators take a parameter on the left.
    params_on_left: bool,
}

impl WithKey<'_> {
    fn write(&self, s: &mut Session) -> SqlResult<String> {
        let mut out = String::new();
        for (at, number) in self.columns.iter().enumerate() {
            let (name, of, _) = column(self.table, *number)?;
            let param = format!("${}", self.first + at);
            let (param, own) = ((&*param, self.types[at]), (&*name, of));
            let (left, right) = if self.params_on_left { (param, own) } else { (own, param) };
            let word = if at == 0 { "WHERE" } else { "AND" };
            let clause = operator_clause(s, left, self.operators[at], right)?;
            out += &format!(" {word} {clause}");
        }
        Ok(out)
    }
}

fn types_of(table: &Relation, columns: &[i16]) -> SqlResult<Vec<Oid>> {
    columns.iter().map(|c| column(table, *c).map(|c| c.1)).collect()
}

/// The last column of a key, which is the one of its period.
fn last(table: &Relation, columns: &[i16]) -> SqlResult<(String, Oid)> {
    let number = columns.last().copied().unwrap_or_default();
    column(table, number).map(|(name, of, _)| (name, of))
}

/// The row with a key in the referenced table. With a period, those that cover it all together.
fn look(
    s: &mut Session,
    info: &Info,
    tables: Tables<'_>,
    again: bool,
) -> SqlResult<(String, Vec<Oid>)> {
    let Tables { fk, pk } = tables;
    let (operators, types) = if again {
        (&info.pp_operators, types_of(pk, &info.pk_columns)?)
    } else {
        (&info.pf_operators, types_of(fk, &info.fk_columns)?)
    };
    let columns = &info.pk_columns;
    let key =
        WithKey { table: pk, columns, operators, types: &types, first: 1, params_on_left: false };
    let (key, from) = (key.write(s)?, only(s, pk)?);
    let Some(period) = &info.period else {
        return Ok((format!("SELECT 1 FROM {from} x{key} FOR KEY SHARE OF x"), types));
    };
    let name = last(pk, columns)?.0;
    let param = format!("${}", columns.len());
    let of = last(fk, &info.fk_columns)?.1;
    let all = ("pg_catalog.range_agg", pg_type::ANYMULTIRANGEOID);
    let covered = operator_clause(s, (&param, of), period.in_aggregate, all)?;
    let text = format!(
        "SELECT 1 FROM (SELECT {name} AS r FROM {from} x{key} FOR KEY SHARE OF x) x1 HAVING   \
         {covered}(x1.r)"
    );
    Ok((text, types))
}

/// That the part of a period that a row referenced is not covered by the rows there are now.
fn uncovered(
    s: &mut Session,
    info: &Info,
    period: &Period,
    Tables { fk, pk }: Tables<'_>,
    types: &[Oid],
) -> SqlResult<String> {
    let (own, own_type) = last(fk, &info.fk_columns)?;
    let (other, other_type) = last(pk, &info.pk_columns)?;
    let param = format!("${}", info.pk_columns.len());
    let right = (&*param, other_type);
    let common = operator_clause(s, (&own, own_type), period.intersection, right)?;
    let key = WithKey {
        table: pk,
        columns: &info.pk_columns,
        operators: &info.pp_operators,
        types,
        first: 1,
        params_on_left: true,
    };
    let (key, from) = (key.write(s)?, only(s, pk)?);
    let now = format!(
        "(SELECT pg_catalog.range_agg(r) FROM (SELECT y.{other} r FROM {from} y{key} FOR KEY SHARE \
         OF y) y2)"
    );
    let left = (&*format!("(  {common})"), own_type);
    let now = (&*now, pg_type::ANYMULTIRANGEOID);
    Ok(format!(
        " AND NOT coalesce(  {}, false)",
        operator_clause(s, left, period.in_aggregate, now)?
    ))
}

/// The text of a query and the types of its parameters.
pub(super) fn write(
    s: &mut Session,
    info: &Info,
    what: What,
    tables: Tables<'_>,
) -> SqlResult<(String, Vec<Oid>)> {
    let Tables { fk, pk } = tables;
    let types = types_of(pk, &info.pk_columns)?;
    let mut referencing = WithKey {
        table: fk,
        columns: &info.fk_columns,
        operators: &info.pf_operators,
        types: &types,
        first: 1,
        params_on_left: true,
    };
    let text = match what {
        What::Look | What::LookAgain => return look(s, info, tables, what == What::LookAgain),
        What::NoAction | What::Restrict => {
            let mut text = format!("SELECT 1 FROM {} x{}", only(s, fk)?, referencing.write(s)?);
            if let (Some(period), What::NoAction) = (&info.period, what) {
                text += &uncovered(s, info, period, tables, &types)?;
            }
            text + " FOR KEY SHARE OF x"
        }
        What::CascadeDelete => format!("DELETE FROM {}{}", only(s, fk)?, referencing.write(s)?),
        What::CascadeUpdate => {
            // The new key goes in the first parameters.
            referencing.first = types.len() + 1;
            let mut set = Vec::new();
            for (at, number) in info.fk_columns.iter().enumerate() {
                set.push(format!(" {} = ${}", column(fk, *number)?.0, at + 1));
            }
            let (from, key) = (only(s, fk)?, referencing.write(s)?);
            let text = format!("UPDATE {from} SET{}{key}", set.join(","));
            return Ok((text, [&types[..], &types].concat()));
        }
        What::SetNullOnDelete
        | What::SetNullOnUpdate
        | What::SetDefaultOnDelete
        | What::SetDefaultOnUpdate => {
            let on_delete = matches!(what, What::SetNullOnDelete | What::SetDefaultOnDelete);
            let named = on_delete && !info.set_columns.is_empty();
            let null = matches!(what, What::SetNullOnDelete | What::SetNullOnUpdate);
            let value = if null { "NULL" } else { "DEFAULT" };
            let mut set = Vec::new();
            for number in if named { &info.set_columns } else { &info.fk_columns } {
                set.push(format!(" {} = {value}", column(fk, *number)?.0));
            }
            format!("UPDATE {} SET{}{}", only(s, fk)?, set.join(","), referencing.write(s)?)
        }
    };
    Ok((text, types))
}
