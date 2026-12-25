//! The variables a function or a command runs with, as the session sets them: one level inside another.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::TEXTOID;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, Session, SqlResult};
use teseladb_rel_nodes::hooks::Settings;

/// What there was before each level.
#[derive(Default)]
struct Levels(Vec<Vec<(String, Option<String>)>>);

fn enter(s: &mut Session, values: &Datum) -> SqlResult<usize> {
    let values = Array::from_datum(values, ElementLayout::builtin(TEXTOID).expect("a layout"))?;
    let mut before = Vec::new();
    for value in values.values.iter().flatten() {
        let (name, value) = value.as_str()?.split_once('=').expect("a value");
        before.push((name.to_owned(), s.guc.get(name).map(str::to_owned)));
        s.guc.set(name, value);
    }
    let levels = s.slot::<Levels>();
    levels.0.push(before);
    Ok(levels.0.len() - 1)
}

fn leave(s: &mut Session, level: usize) -> SqlResult<()> {
    for (name, value) in s.slot::<Levels>().0.split_off(level).into_iter().flatten().rev() {
        match value {
            Some(value) => s.guc.set(&name, &value),
            None => s.guc.clear(&name),
        }
    }
    Ok(())
}

/// The levels alone: what a kit has.
pub(crate) fn settings() -> Settings {
    Settings { enter, leave, undo: leave, ..Settings::default() }
}
