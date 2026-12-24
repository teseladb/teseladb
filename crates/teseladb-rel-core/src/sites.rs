//! Where the rows given to a language come from. A record keeps it for its columns of the system (`ctid` and the rest).

use crate::ids::pg_type;
use crate::{Datum, Oid};

/// The place of a row in its table, as the columns of the system say it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Site {
    /// `ctid`, as a block and a place in it.
    pub ctid: (u32, u16),
    /// The transaction that wrote it.
    pub xmin: u64,
    /// Its table.
    pub table: Oid,
}

/// What is known of the place of a row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowSite {
    /// Nothing: who gave the row did not say.
    #[default]
    Unknown,
    /// Its values were put together one by one: its columns of the system are null.
    Loose,
    /// It is not a row of a table, or not as it is there.
    Formed,
    /// It is a row of a table with its own columns.
    Stored(Site),
}

/// The places of the rows of the last result of [`crate::Spi`], in their order, in a slot of the session. The service (035)
/// sets it whenever it gives rows, and who wants them takes them at once.
#[derive(Clone, Debug, Default)]
pub struct ResultSites(pub Vec<RowSite>);

impl ResultSites {
    /// The place of the first row.
    pub fn first(&self) -> RowSite {
        self.0.first().copied().unwrap_or_default()
    }
}

/// The places of the rows of a [`crate::trigger::TriggerData`], in a slot of the session. The one that fires the trigger
/// (035) sets it before each call, and the language takes it when it starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TriggerSites {
    /// That of `row`.
    pub row: RowSite,
    /// That of `new_row`.
    pub new_row: RowSite,
}

/// The columns every table has, with their types.
const SYSTEM_COLUMNS: [(&str, Oid); 6] = [
    ("ctid", pg_type::TIDOID),
    ("xmin", pg_type::XIDOID),
    ("cmin", pg_type::CIDOID),
    ("xmax", pg_type::XIDOID),
    ("cmax", pg_type::CIDOID),
    ("tableoid", pg_type::OIDOID),
];

/// The type of a column of the system.
pub fn system_type(name: &str) -> Option<Oid> {
    SYSTEM_COLUMNS.iter().find(|c| c.0 == name).map(|c| c.1)
}

/// A value of the type `tid`.
pub fn tid((block, place): (u32, u16)) -> Datum {
    let halves = [(block >> 16) as u16, block as u16, place];
    halves.iter().flat_map(|h| h.to_le_bytes()).collect::<Vec<u8>>().into()
}

impl Site {
    /// The value of a column of the system. The commands and the end of a row are not kept: they are 0.
    pub fn value(&self, name: &str) -> Datum {
        match name {
            "ctid" => tid(self.ctid),
            // The column holds the low half of the number of the transaction.
            "xmin" => Oid(self.xmin as u32).into(),
            "tableoid" => self.table.into(),
            _ => Oid(0).into(),
        }
    }
}

impl RowSite {
    /// The value of a column of the system; `None` when nobody said where the row is.
    pub fn value(&self, name: &str) -> Option<Option<Datum>> {
        // What a row has before it is stored.
        const NOWHERE: Site = Site { ctid: (u32::MAX, 0), xmin: 0, table: Oid::INVALID };
        match self {
            RowSite::Unknown => None,
            RowSite::Loose => Some(None),
            RowSite::Formed => Some(Some(NOWHERE.value(name))),
            RowSite::Stored(site) => Some(Some(site.value(name))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_columns_of_the_system_say_where_a_row_is() {
        let site =
            RowSite::Stored(Site { ctid: (0x1_0002, 3), xmin: 0x1_0000_0007, table: Oid(9) });
        let value = |name| site.value(name).unwrap().unwrap();
        assert_eq!(value("ctid").as_bytes().unwrap(), [1, 0, 2, 0, 3, 0]);
        assert_eq!(value("xmin").as_oid().unwrap(), Oid(7));
        assert_eq!(value("tableoid").as_oid().unwrap(), Oid(9));
        assert_eq!(value("cmax").as_oid().unwrap(), Oid(0));
        let formed = RowSite::Formed.value("ctid").unwrap().unwrap();
        assert_eq!(formed.as_bytes().unwrap(), [255, 255, 255, 255, 0, 0]);
        assert_eq!(RowSite::Loose.value("ctid"), Some(None));
        assert_eq!(RowSite::Unknown.value("ctid"), None);
        assert_eq!((system_type("ctid"), system_type("id")), (Some(Oid(27)), None));
    }
}
