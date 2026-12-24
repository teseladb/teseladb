//! Types made by the tests.

use teseladb_rel_core::ids::{pg_attribute, pg_class, pg_type as t};
use teseladb_rel_core::{Datum, Oid, functions as f};

use super::Test;

impl Test {
    /// Adds a type made from another, with some columns of its row changed.
    pub fn add_type(&mut self, from: Oid, set: &[(i16, Datum)]) -> Oid {
        let s = self.s();
        let oid = s.catalog().new_oid(s, t::TYPE_RELATION_ID).unwrap();
        let row = (*s.type_info(from).unwrap().row).clone().with(t::OID, Some(oid.into()));
        let row = row.with(t::TYPNAMESPACE, Some(Oid(2200).into()));
        let row = row.with(t::TYPARRAY, Some(Oid::INVALID.into()));
        let row = set.iter().fold(row, |row, (at, value)| row.with(*at, Some(value.clone())));
        s.catalog().insert(s, t::TYPE_RELATION_ID, row).unwrap();
        oid
    }

    /// Changes a column of the row of a type.
    pub fn change_type(&mut self, oid: Oid, at: i16, value: Datum) {
        let s = self.s();
        let filter = [(t::OID, oid.into())];
        let row = s.catalog().scan(s, t::TYPE_RELATION_ID, &filter).unwrap().remove(0);
        s.catalog().update(s, t::TYPE_RELATION_ID, row.with(at, Some(value))).unwrap();
    }

    /// Changes a column of the row of an attribute.
    pub fn change_attribute(&mut self, table: Oid, number: i16, at: i16, value: Datum) {
        let s = self.s();
        let filter =
            [(pg_attribute::ATTRELID, table.into()), (pg_attribute::ATTNUM, number.into())];
        let relation = pg_attribute::ATTRIBUTE_RELATION_ID;
        let row = s.catalog().scan(s, relation, &filter).unwrap().remove(0);
        s.catalog().update(s, relation, row.with(at, Some(value))).unwrap();
    }

    /// Adds a composite type and that of its arrays. It gives the type and the relation of its columns.
    pub fn composite(&mut self, name: &str, columns: &[(&str, Oid, i32)]) -> (Oid, Oid) {
        let plain: Vec<_> = columns.iter().map(|(name, oid, _)| (*name, *oid)).collect();
        let table = self.kit.table(name, &plain, &[]);
        for (i, (_, _, type_mod)) in columns.iter().enumerate().filter(|(_, c)| c.2 >= 0) {
            let modifier = pg_attribute::ATTTYPMOD;
            self.change_attribute(table, i as i16 + 1, modifier, (*type_mod).into());
        }
        let oid = self.add_type(
            t::INT4OID,
            &[
                (t::TYPNAME, name.into()),
                (t::TYPRELID, table.into()),
                (t::TYPLEN, (-1i16).into()),
                (t::TYPBYVAL, false.into()),
                (t::TYPALIGN, b'd'.into()),
                (t::TYPTYPE, t::TYPTYPE_COMPOSITE.into()),
                (t::TYPCATEGORY, b'C'.into()),
                (t::TYPINPUT, f::F_RECORD_IN.into()),
                (t::TYPOUTPUT, f::F_RECORD_OUT.into()),
                (t::TYPRECEIVE, f::F_RECORD_RECV.into()),
                (t::TYPSEND, f::F_RECORD_SEND.into()),
            ],
        );
        let array = [(t::TYPNAME, format!("_{name}").into()), (t::TYPELEM, oid.into())];
        let array = self.add_type(t::OIDARRAYOID, &array);
        self.change_type(oid, t::TYPARRAY, array.into());
        let s = self.s();
        let filter = [(pg_class::OID, table.into())];
        let relation = pg_class::RELATION_RELATION_ID;
        let row = s.catalog().scan(s, relation, &filter).unwrap().remove(0);
        s.catalog().update(s, relation, row.with(pg_class::RELTYPE, Some(oid.into()))).unwrap();
        (oid, table)
    }
}
