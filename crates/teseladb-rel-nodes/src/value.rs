//! The two nodes that hold a value.
#![allow(non_camel_case_types)]

use teseladb_rel_core::{Datum, Oid};

use crate::generated::structs::Node;
use crate::support::{Flow, ReadError, Reader, Text, Visit, Visitor, VisitorMut, Writer};

/// A constant as it was written.
#[derive(Clone, Debug, Default)]
pub struct A_Const {
    /// `Integer`, `Float`, `Boolean`, `String` or `BitString`; `Null` when it is null.
    pub val: Node,
    /// Whether it is `NULL`.
    pub isnull: bool,
    /// Where it was written.
    pub location: i32,
}

impl PartialEq for A_Const {
    fn eq(&self, other: &Self) -> bool {
        self.isnull == other.isnull && self.val == other.val
    }
}

/// A constant of a type.
#[derive(Clone, Debug, Default)]
pub struct Const {
    /// Its type.
    pub consttype: Oid,
    /// The modifier of its type.
    pub consttypmod: i32,
    /// Its collation.
    pub constcollid: Oid,
    /// `typlen`.
    pub constlen: i32,
    /// The value; `None` is null.
    pub constvalue: Option<Datum>,
    /// `typbyval`.
    pub constbyval: bool,
    /// Where it was written.
    pub location: i32,
}

/// Whether two values have the same bytes: 0 and -0 are not the same, and a NaN is the same as itself.
fn identical(a: &Datum, b: &Datum) -> bool {
    match (a, b) {
        (Datum::Float4(a), Datum::Float4(b)) => a.to_bits() == b.to_bits(),
        (Datum::Float8(a), Datum::Float8(b)) => a.to_bits() == b.to_bits(),
        _ => a == b,
    }
}

impl PartialEq for Const {
    fn eq(&self, other: &Self) -> bool {
        let same_value = match (&self.constvalue, &other.constvalue) {
            (Some(a), Some(b)) => identical(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        same_value
            && self.consttype == other.consttype
            && self.consttypmod == other.consttypmod
            && self.constcollid == other.constcollid
    }
}

impl Visit for A_Const {
    fn visit(&self, _: &mut dyn Visitor) -> Flow {
        Flow::Continue(())
    }

    fn visit_mut(&mut self, _: &mut dyn VisitorMut) -> Flow {
        Flow::Continue(())
    }
}

impl Visit for Const {
    fn visit(&self, _: &mut dyn Visitor) -> Flow {
        Flow::Continue(())
    }

    fn visit_mut(&mut self, _: &mut dyn VisitorMut) -> Flow {
        Flow::Continue(())
    }
}

impl Text for A_Const {
    fn write(&self, out: &mut Writer) {
        out.open("A_CONST");
        out.field("val", &self.val);
        out.field("isnull", &self.isnull);
        out.location("location", self.location);
        out.close();
    }

    fn read(input: &mut Reader<'_>) -> Result<Self, ReadError> {
        input.open("A_CONST")?;
        let node = A_Const {
            val: input.field("val")?,
            isnull: input.field("isnull")?,
            location: input.field("location")?,
        };
        input.close()?;
        Ok(node)
    }
}

impl Text for Const {
    fn write(&self, out: &mut Writer) {
        out.open("CONST");
        out.field("consttype", &self.consttype);
        out.field("consttypmod", &self.consttypmod);
        out.field("constcollid", &self.constcollid);
        out.field("constlen", &self.constlen);
        out.field("constbyval", &self.constbyval);
        out.location("location", self.location);
        out.field("constvalue", &self.constvalue);
        out.close();
    }

    fn read(input: &mut Reader<'_>) -> Result<Self, ReadError> {
        input.open("CONST")?;
        let node = Const {
            consttype: input.field("consttype")?,
            consttypmod: input.field("consttypmod")?,
            constcollid: input.field("constcollid")?,
            constlen: input.field("constlen")?,
            constbyval: input.field("constbyval")?,
            location: input.field("location")?,
            constvalue: input.field("constvalue")?,
        };
        input.close()?;
        Ok(node)
    }
}
