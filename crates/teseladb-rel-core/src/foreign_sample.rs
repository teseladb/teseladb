//! The rows of the tables of another place that `ANALYZE` looks at: `AnalyzeForeignTable` and `AcquireSampleRowsFunc` of
//! foreign/fdwapi.h of the reference (see NOTICE).

use std::rc::Rc;

use crate::{HashMap, Relation, Row, Session, SqlResult};

/// Some rows of a table.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sampled {
    /// The rows.
    pub rows: Vec<Row>,
    /// About how many the table has.
    pub total: f64,
}

/// The statistics that the other place keeps of a column.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeptColumn {
    /// Its number here.
    pub number: i16,
    /// Its name here.
    pub name: String,
    /// Their texts, in the order of the arguments of `import_attribute_statistics` after the version: from `null_frac` to
    /// `range_bounds_histogram`.
    pub values: [Option<String>; 13],
}

/// The statistics that the other place keeps of a table, to put here instead of looking at some of its rows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeptStatistics {
    /// The version of the server that has them.
    pub version: i32,
    /// The pages of the table.
    pub pages: u32,
    /// Its rows.
    pub rows: f64,
    /// Those of its columns; none when the table is empty.
    pub columns: Vec<KeptColumn>,
}

/// What a wrapper does for `ANALYZE`.
pub trait ForeignSample {
    /// How many pages a table is thought to have; `None` when its rows cannot be looked at.
    fn pages(&self, s: &mut Session, table: &Rc<Relation>) -> SqlResult<Option<u32>>;
    /// Some rows of a table, no more than `most`. `tells` asks for a message of what was found.
    fn sample(
        &self,
        s: &mut Session,
        table: &Rc<Relation>,
        most: usize,
        tells: bool,
    ) -> SqlResult<Sampled>;
    /// The statistics to put here instead of a sample: the first part of `ImportForeignStatistics`. `None` when a sample has
    /// to be taken. `columns` are the names of those that are asked for, all of them when there are none.
    fn statistics(
        &self,
        _: &mut Session,
        _table: &Rc<Relation>,
        _columns: &[String],
        _tells: bool,
    ) -> SqlResult<Option<KeptStatistics>> {
        Ok(None)
    }
}

/// The wrappers of a session, by the name in the code of their handler.
#[derive(Clone, Default)]
pub struct ForeignSamples(HashMap<&'static str, Rc<dyn ForeignSample>>);

impl ForeignSamples {
    /// Adds a wrapper.
    pub fn add(&mut self, handler: &'static str, sample: Rc<dyn ForeignSample>) {
        self.0.insert(handler, sample);
    }

    /// The one of a handler; `None` when its tables cannot be looked at.
    pub fn of(&self, handler: &str) -> Option<Rc<dyn ForeignSample>> {
        self.0.get(handler).cloned()
    }
}
