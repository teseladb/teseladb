//! The statistics that another server keeps of a table, to use them here: `ImportForeignStatistics`.

use teseladb_rel_catalog::foreign::{column_options, mapping, server, table};
use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_core::foreign_sample::{KeptColumn, KeptStatistics};
use teseladb_rel_core::ids::{pg_attribute, pg_class, pg_statistic_ext as ext};
use teseladb_rel_core::quote::quote_literal;
use teseladb_rel_core::remote::Tuples;
use teseladb_rel_core::{
    CacheId, Oid, Relation, Session, Severity, SqlError, SqlResult, SqlState, states,
};

use super::super::connection::{Link, connection};
use super::super::options::boolean;
use super::sample::{chosen, tell, text, told};

/// The columns of the statement that asks for the statistics of the columns.
const FIELDS: usize = 14;

/// The names of a table there.
struct Far {
    schema: String,
    table: String,
    server: String,
}

/// Why the statistics cannot be taken.
type Refusal = (SqlState, String);

fn warn(s: &mut Session, code: SqlState, text: String) {
    s.notice(SqlError::message(Severity::Warning, code, text));
}

/// The statistics of a table, if its options ask for them and the other server has them.
pub(super) fn of(
    s: &mut Session,
    relation: &Relation,
    columns: &[String],
    tells: bool,
) -> SqlResult<Option<KeptStatistics>> {
    let of = table(s, relation.oid)?;
    let from = server(s, of.server)?;
    let asked = chosen(&from.options, &of.options, "import_stats");
    if !asked.map_or(Ok(false), |value| boolean("import_stats", Some(value)))? {
        return Ok(None);
    }
    let schema = get_namespace_name(s, relation.namespace)?.unwrap_or_default();
    let here = format!("foreign table \"{schema}.{}\"", relation.name);
    let filter = [(ext::STXRELID, relation.oid.into())];
    if !s.catalog().scan(s, ext::STATISTIC_EXT_RELATION_ID, &filter)?.is_empty() {
        let why = "this foreign table has extended statistics objects";
        let text = format!("cannot import statistics for {here} --- {why}");
        warn(s, states::FEATURE_NOT_SUPPORTED, text);
        return Ok(None);
    }
    if tells {
        tell(s, format!("importing statistics for {here}"));
    }
    let name = |option: &str, own: &str| {
        let given = of.options.iter().rev().find(|(name, _)| name == option);
        given.map_or_else(|| own.to_owned(), |(_, value)| value.clone())
    };
    let far = Far {
        schema: name("schema_name", &schema),
        table: name("table_name", &relation.name),
        server: from.name,
    };
    // Who analyzes became the owner of the table before.
    let user = s.user;
    let user = mapping(s, user, of.server)?;
    let link = connection(s, &user, false)?;
    match fetch(s, &link, relation, columns, &far)? {
        Ok(found) => Ok(Some(found)),
        Err((code, why)) => {
            warn(s, code, format!("could not import statistics for {here} --- {why}"));
            Ok(None)
        }
    }
}

/// `fetch_remote_statistics`
fn fetch(
    s: &mut Session,
    link: &Link,
    relation: &Relation,
    columns: &[String],
    far: &Far,
) -> SqlResult<Result<KeptStatistics, Refusal>> {
    /// The first version that tells a table nobody looked at from an empty one.
    const TELLS_UNKNOWN: i32 = 140_000;
    const HAS_COLLATIONS: i32 = 90_100;
    let there = format!("remote table \"{}.{}\"", far.schema, far.table);
    let refuse = |why: String| Ok(Err((states::WARNING, why)));
    let version = link.version();
    let told = told(s, link, relation)?;
    let kind = told.kind;
    let is_table = matches!(kind, pg_class::RELKIND_RELATION | pg_class::RELKIND_FOREIGN_TABLE);
    let is_partitioned = kind == pg_class::RELKIND_PARTITIONED_TABLE;
    if !is_table && !is_partitioned && kind != pg_class::RELKIND_MATVIEW {
        let kind = char::from(kind);
        return refuse(format!("{there} is of relkind \"{kind}\" which cannot have statistics"));
    }
    if is_table && told.has_children {
        let why = format!("{there} is (or was once) inherited");
        return Ok(Err((states::FEATURE_NOT_SUPPORTED, why)));
    }
    let unknown = if version < TELLS_UNKNOWN { 0.0 } else { -1.0 };
    if told.rows == unknown {
        return refuse(format!("{there} has no relation statistics to import"));
    }
    let mut kept = Vec::new();
    let wanted = if told.rows > 0.0 { wanted(s, relation, columns)? } else { Vec::new() };
    if !wanted.is_empty() {
        if version < HAS_COLLATIONS {
            let name = &far.server;
            let why = "is too old to support attribute statistics import";
            return refuse(format!("foreign server \"{name}\" {why}"));
        }
        let tuples = link.rows(s, &columns_sql(version, far, &wanted))?;
        if tuples.columns.len() != FIELDS {
            return Err(unexpected());
        }
        match matched(&tuples, wanted, &there)? {
            Ok(found) => kept = found,
            Err(why) => return refuse(why),
        }
    }
    // A partitioned table has no pages of its own, as when its rows are looked at.
    let pages = if is_partitioned { 0 } else { told.pages };
    Ok(Ok(KeptStatistics { version, pages, rows: told.rows, columns: kept }))
}

fn unexpected() -> SqlError {
    SqlError::internal("unexpected result from fetch_attstats query")
}

/// A column to look at: its number, its name and the one it has there.
struct Wanted {
    number: i16,
    name: String,
    far: String,
}

/// `build_remattrmap`: the columns that are asked for, in their order here.
fn wanted(s: &mut Session, relation: &Relation, asked: &[String]) -> SqlResult<Vec<Wanted>> {
    let mut wanted = Vec::new();
    for (number, column) in (1i16..).zip(&relation.desc.attributes) {
        if !asked.is_empty() && !asked.iter().any(|name| **name == *column.name) {
            continue;
        }
        if column.dropped
            || column.generated == pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL
            || !is_looked_at(s, relation.oid, number)?
        {
            continue;
        }
        let options = column_options(s, relation.oid, number)?;
        let far = options.into_iter().find(|(name, _)| name == "column_name");
        let far = far.map_or_else(|| column.name.to_string(), |(_, name)| name);
        wanted.push(Wanted { number, name: column.name.to_string(), far });
    }
    Ok(wanted)
}

/// The end of `attribute_is_analyzable`: whether the target of the column is not 0.
fn is_looked_at(s: &mut Session, relation: Oid, number: i16) -> SqlResult<bool> {
    let row = s.need(CacheId::Attnum, &[relation.into(), number.into()])?;
    let target = row.get(pg_attribute::ATTSTATTARGET).map(|v| v.as_i16()).transpose()?;
    Ok(target != Some(0))
}

/// The text of `fetch_attstats`.
fn columns_sql(version: i32, far: &Far, wanted: &[Wanted]) -> String {
    const HAS_ELEMENTS: i32 = 90_200;
    const COLLATES_NAMES: i32 = 120_000;
    const HAS_RANGES: i32 = 170_000;
    let name = if version >= COLLATES_NAMES { "attname" } else { "attname::text" };
    let elements = if version >= HAS_ELEMENTS {
        "most_common_elems, most_common_elem_freqs, elem_count_histogram"
    } else {
        "NULL, NULL, NULL"
    };
    let ranges = if version >= HAS_RANGES {
        "range_length_histogram, range_empty_frac, range_bounds_histogram"
    } else {
        "NULL, NULL, NULL"
    };
    let columns: Vec<String> = wanted.iter().map(|w| quote_literal(&w.far)).collect();
    format!(
        "SELECT DISTINCT ON ({name} COLLATE \"C\") attname, null_frac, avg_width, n_distinct, \
         most_common_vals, most_common_freqs, histogram_bounds, correlation, {elements}, {ranges} \
         FROM pg_catalog.pg_stats WHERE schemaname = {} AND tablename = {} \
         AND attname = ANY(ARRAY[{}]) ORDER BY {name} COLLATE \"C\", inherited DESC",
        quote_literal(&far.schema),
        quote_literal(&far.table),
        columns.join(", ")
    )
}

/// `match_attrmap`: joins the columns with the rows that came, both in the order of the names there. The inner `Err` says what
/// is missing.
fn matched(
    tuples: &Tuples,
    mut wanted: Vec<Wanted>,
    there: &str,
) -> SqlResult<Result<Vec<KeptColumn>, String>> {
    if tuples.rows.is_empty() {
        return Ok(Err(format!("{there} has no attribute statistics to import")));
    }
    wanted.sort_by(|a, b| a.far.cmp(&b.far));
    let name = |row: usize| text(tuples, row, 0).unwrap_or_default();
    let (mut found, mut next) = (Vec::with_capacity(wanted.len()), 0);
    for column in wanted {
        let far = column.far.as_str();
        let is_the_last_one = next > 0 && name(next - 1) == far;
        if !is_the_last_one {
            if next >= tuples.rows.len() || far < name(next) {
                let what = "no attribute statistics found for column";
                return Ok(Err(format!("{what} \"{far}\" of {there}")));
            }
            if far > name(next) {
                return Err(unexpected());
            }
            next += 1;
        }
        let value = |at: usize| text(tuples, next - 1, at + 1).map(str::to_owned);
        let values = std::array::from_fn(value);
        found.push(KeptColumn { number: column.number, name: column.name, values });
    }
    if next < tuples.rows.len() {
        return Err(unexpected());
    }
    Ok(Ok(found))
}

#[cfg(test)]
mod tests {
    use teseladb_rel_core::remote::RemoteColumn;

    use super::*;

    fn came(names: &[&str]) -> Tuples {
        let row = |name: &&str| {
            let mut row = vec![None; FIELDS];
            row[0] = Some(name.as_bytes().to_vec());
            row[1] = Some(b"0.5".to_vec());
            row
        };
        let columns = vec![RemoteColumn::default(); FIELDS];
        Tuples { columns, rows: names.iter().map(row).collect(), tag: String::new() }
    }

    fn wanted(names: &[(&str, i16)]) -> Vec<Wanted> {
        let one = |(far, number): &(&str, i16)| Wanted {
            number: *number,
            name: format!("c{number}"),
            far: (*far).to_owned(),
        };
        names.iter().map(one).collect()
    }

    #[test]
    fn each_column_finds_its_row_and_two_can_share_one() {
        let found = matched(&came(&["a", "b"]), wanted(&[("b", 1), ("a", 2), ("b", 3)]), "t");
        let found = found.expect("rows").expect("all of them");
        let numbers: Vec<_> = found.iter().map(|c| c.number).collect();
        assert_eq!(numbers, [2, 1, 3]);
        assert_eq!(found[0].values[0].as_deref(), Some("0.5"));
        assert_eq!(found[0].values[1], None);
    }

    #[test]
    fn a_column_without_its_row_says_which_one_it_is() {
        let there = "remote table \"s.t\"";
        for (names, column) in [(&["b"][..], "a"), (&["a"][..], "b")] {
            let why = matched(&came(names), wanted(&[("a", 1), ("b", 2)]), there);
            let why = why.expect("rows").expect_err("one is missing");
            assert_eq!(
                why,
                format!("no attribute statistics found for column \"{column}\" of {there}")
            );
        }
        let why = matched(&came(&[]), wanted(&[("a", 1)]), there).expect("rows").err();
        assert_eq!(why, Some(format!("{there} has no attribute statistics to import")));
    }

    #[test]
    fn a_row_of_no_column_is_an_error() {
        for names in [&["a", "b"][..], &["b"][..]] {
            assert!(matched(&came(names), wanted(&[("a", 1)]), "t").is_err() == (names.len() == 2));
        }
    }
}
