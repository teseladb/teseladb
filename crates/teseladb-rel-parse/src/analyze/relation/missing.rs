//! Translated from errorMissingRTE and errorMissingColumn of parser/parse_relation.c of the reference (see NOTICE): what the
//! error of a name that is not found suggests.

use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_core::levenshtein::{Costs, levenshtein};
use teseladb_rel_core::trigger::TransitionTables;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{RTEKind, RangeTblEntry, RangeVar};

use super::{find_cte, find_item, scan_columns};
use crate::analyze::state::{NsItem, ParseState};

/// How many letters away a name can be to be suggested.
const MAX_DISTANCE: i32 = 3;

/// An entry of the range table of one of the queries: how many up, and its place there from 1.
type Place = (u32, i32);

fn entry_name(entry: &RangeTblEntry) -> &str {
    entry.eref.as_deref().and_then(|a| a.aliasname.as_deref()).unwrap_or_default()
}

fn entries<'p>(p: &'p ParseState<'_>) -> impl Iterator<Item = (Place, &'p RangeTblEntry)> {
    let levels = (0..=p.outer.len() as u32).filter_map(|up| Some((up, p.level(up)?)));
    levels.flat_map(|(up, level)| {
        level.rtable.iter().enumerate().map(move |(n, entry)| ((up, n as i32 + 1), entry))
    })
}

/// An entry that is the table of a name though its name cannot be used here.
fn find_entry(s: &mut Session, p: &ParseState<'_>, var: &RangeVar) -> SqlResult<Option<Place>> {
    let name = var.relname.as_deref().unwrap_or_default();
    let mut cte = None;
    let mut transition = false;
    if var.schemaname.is_none() {
        cte = find_cte(p, name).map(|(up, _)| up);
        transition = cte.is_none() && s.slot::<TransitionTables>().0.iter().any(|t| t.name == name);
    }
    let mut relation = Oid::INVALID;
    if cte.is_none() && !transition {
        let how = Lookup { missing_ok: true, ..Lookup::default() };
        relation = range_var_relid(s, var, how, None)?;
    }
    let found = entries(p).find(|((up, _), entry)| {
        let is_it = match entry.rtekind {
            RTEKind::RteRelation => relation.is_valid() && entry.relid == relation,
            RTEKind::RteCte => {
                cte == Some(entry.ctelevelsup + up) && entry.ctename.as_deref() == Some(name)
            }
            RTEKind::RteNamedtuplestore => transition && entry.enrname.as_deref() == Some(name),
            _ => false,
        };
        is_it || entry_name(entry) == name
    });
    Ok(found.map(|(place, _)| place))
}

fn item_of<'p>(p: &'p ParseState<'_>, (up, rtindex): Place) -> Option<&'p NsItem> {
    p.level(up)?.namespace.iter().find(|i| i.rtindex == rtindex)
}

fn visible_if_lateral(p: &ParseState<'_>, place: Place) -> bool {
    !p.top.lateral_active && item_of(p, place).is_some_and(|i| i.lateral_only && i.lateral_ok)
}

/// The error of a table that is not in `FROM`.
pub fn missing_relation(
    s: &mut Session,
    p: &ParseState<'_>,
    schema: Option<&str>,
    name: &str,
    location: i32,
) -> SqlResult<SqlError> {
    let var = RangeVar {
        schemaname: schema.map(str::to_owned),
        relname: Some(name.to_owned()),
        inh: true,
        relpersistence: b'p',
        location,
        ..RangeVar::default()
    };
    let undefined = |message| p.error(states::UNDEFINED_TABLE, message, location);
    let Some(place) = find_entry(s, p, &var)? else {
        return Ok(undefined(format!("missing FROM-clause entry for table \"{name}\"")));
    };
    let entry = p.entry(place.1, place.0)?;
    let known = entry_name(entry);
    let error = undefined(format!("invalid reference to FROM-clause entry for table \"{name}\""));
    // The name of the table instead of its alias, if the alias would do.
    if entry.alias.is_some() && known != name {
        let found = find_item(s, p, None, known, location)?;
        if found.is_some_and(|(item, up)| (up, item.rtindex) == place) {
            let hint = format!("Perhaps you meant to reference the table alias \"{known}\".");
            return Ok(error.hint(hint));
        }
    }
    let error = error.detail(format!(
        "There is an entry for table \"{known}\", but it cannot be referenced from this part of the query."
    ));
    Ok(match visible_if_lateral(p, place) {
        true => error.hint("To reference that table, you must mark this subquery with LATERAL."),
        false => error,
    })
}

/// The columns whose names are the nearest to one.
#[derive(Default)]
struct Nearest {
    distance: i32,
    found: Vec<(String, String)>,
}

impl Nearest {
    fn see(&mut self, table: &str, penalty: i32, name: &str, wanted: &str) -> SqlResult<()> {
        if penalty > self.distance || name.is_empty() {
            return Ok(());
        }
        let max = u32::try_from(self.distance + 1 - penalty).ok();
        let distance = levenshtein(name, wanted, Costs::ONE, max, true)?;
        // More than half of the name is another name.
        if distance > (wanted.len() / 2) as i32 {
            return Ok(());
        }
        let distance = distance + penalty;
        if distance < self.distance {
            self.distance = distance;
            self.found = vec![(table.to_owned(), name.to_owned())];
        } else if distance == self.distance {
            match self.found.len() {
                0 => {}
                1 => self.found.push((table.to_owned(), name.to_owned())),
                // With more than two as near none is said, until a nearer one comes.
                _ => self.found.clear(),
            }
        }
        Ok(())
    }
}

/// The error of a column that does not exist.
pub fn missing_column(
    s: &mut Session,
    p: &ParseState<'_>,
    table: Option<&str>,
    column: &str,
    location: i32,
) -> SqlResult<SqlError> {
    let mut nearest = Nearest { distance: MAX_DISTANCE + 1, ..Nearest::default() };
    let mut exact: Vec<Place> = Vec::new();
    for (place, entry) in entries(p) {
        // The columns of a join are those of its sides.
        if entry.rtekind == RTEKind::RteJoin {
            continue;
        }
        let known = entry_name(entry);
        let penalty = match table {
            Some(table) => {
                levenshtein(table, known, Costs::ONE, Some(MAX_DISTANCE as u32 + 1), true)?
            }
            None => 0,
        };
        let names = entry.eref.as_deref().cloned().unwrap_or_default();
        let found = scan_columns(s, p, entry, &names, column, location, &mut |name, _| {
            nearest.see(known, penalty, name, column)
        })?;
        if found.is_some() && penalty == 0 {
            exact.push(place);
        }
    }
    let message = match table {
        Some(table) => format!("column {table}.{column} does not exist"),
        None => format!("column \"{column}\" does not exist"),
    };
    let error = p.error(states::UNDEFINED_COLUMN, message, location);
    Ok(match exact[..] {
        [] => match &nearest.found[..] {
            [] => error,
            [(t, c)] => {
                error.hint(format!("Perhaps you meant to reference the column \"{t}.{c}\"."))
            }
            [(t, c), (u, d), ..] => error.hint(format!(
                "Perhaps you meant to reference the column \"{t}.{c}\" or the column \"{u}.{d}\"."
            )),
        },
        [place] => {
            let known = entry_name(p.entry(place.1, place.0)?);
            let error = error.detail(format!(
                "There is a column named \"{column}\" in table \"{known}\", but it cannot be referenced from this part of the query."
            ));
            let hidden = item_of(p, place).is_some_and(|i| i.rel_visible && !i.cols_visible);
            if visible_if_lateral(p, place) {
                error.hint("To reference that column, you must mark this subquery with LATERAL.")
            } else if table.is_none() && hidden {
                error.hint("To reference that column, you must use a table-qualified name.")
            } else {
                error
            }
        }
        _ => {
            let error = error.detail(format!(
                "There are columns named \"{column}\", but they are in tables that cannot be referenced from this part of the query."
            ));
            match table {
                None => error.hint("Try using a table-qualified name."),
                Some(_) => error,
            }
        }
    })
}
