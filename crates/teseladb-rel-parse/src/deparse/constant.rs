//! Translated from get_coercion_expr, get_const_expr and get_range_partbound_string of utils/adt/ruleutils.c of the
//! reference (see NOTICE): the constants, the conversions and the bounds of the partitions.

use teseladb_rel_catalog::lsyscache::{get_typcollation, get_type_output_info};
use teseladb_rel_core::ids::pg_type::{BOOLOID, INT4OID, NUMERICOID, UNKNOWNOID};
use teseladb_rel_core::{Datum, Oid, Session, SqlResult};
use teseladb_rel_nodes::{
    Const, Node, PartitionBoundSpec, PartitionRangeDatumKind, PartitionStrategy,
};

use super::writer::{Writer, internal};

/// `simple_quote_literal`: a text between quotes that is read back as it is.
pub(super) fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// `OidOutputFunctionCall`: the text of a value.
pub(super) fn text_of(s: &mut Session, of: Oid, value: &Datum) -> SqlResult<String> {
    let (output, _) = get_type_output_info(s, of)?;
    match s.call(output, Oid::INVALID, &[Some(value.clone())])? {
        Some(text) => Ok(text.as_str()?.to_owned()),
        None => internal(format!("function {output} returned NULL")),
    }
}

impl<'q> Writer<'q, '_> {
    pub fn literal(&mut self, text: &str) {
        self.put(&literal(text));
    }

    /// `get_coercion_expr`: the conversion of `arg` that `parent` is.
    pub fn coercion(
        &mut self,
        arg: &'q Node,
        to: Oid,
        modifier: i32,
        parent: &'q Node,
    ) -> SqlResult<()> {
        match arg {
            // The conversion to a length of a constant of the type: its type once is enough.
            Node::Const(value) if value.consttype == to && value.consttypmod == -1 => {
                self.constant(value, -1)?;
            }
            arg => {
                self.open();
                self.inner(arg, false, parent)?;
                self.close();
            }
        }
        self.type_label(to, modifier)
    }

    /// `get_const_expr`. A negative `label` leaves its type out, a positive one always puts it, and zero does when it would
    /// be read as another one.
    pub fn constant(&mut self, value: &Const, label: i32) -> SqlResult<()> {
        let Some(datum) = &value.constvalue else {
            self.put("NULL");
            if label >= 0 {
                self.type_label(value.consttype, value.consttypmod)?;
                self.constant_collation(value)?;
            }
            return Ok(());
        };
        let text = text_of(self.s, value.consttype, datum)?;
        let mut needed = false;
        match value.consttype {
            // `-1::int4` is `-(1::int4)`.
            INT4OID if !text.starts_with('-') => self.put(&text),
            NUMERICOID
                if text.starts_with(|c: char| c.is_ascii_digit())
                    && text.contains(['e', 'E', '.']) =>
            {
                self.put(&text);
            }
            INT4OID | NUMERICOID => {
                self.put(&format!("'{text}'"));
                needed = true;
            }
            BOOLOID => self.put(if text == "t" { "true" } else { "false" }),
            _ => self.literal(&text),
        }
        if label < 0 {
            return Ok(());
        }
        let needed = match value.consttype {
            BOOLOID | UNKNOWNOID => false,
            INT4OID => needed,
            NUMERICOID => needed || value.consttypmod >= 0,
            _ => true,
        };
        if needed || label > 0 {
            self.type_label(value.consttype, value.consttypmod)?;
        }
        self.constant_collation(value)
    }

    fn constant_collation(&mut self, value: &Const) -> SqlResult<()> {
        if value.constcollid.is_valid()
            && value.constcollid != get_typcollation(self.s, value.consttype)?
        {
            self.collate(value.constcollid)?;
        }
        Ok(())
    }

    /// The bound of a partition.
    pub fn partition_bound(&mut self, spec: &'q PartitionBoundSpec) -> SqlResult<()> {
        if spec.is_default {
            self.put("DEFAULT");
            return Ok(());
        }
        const HASH: u8 = PartitionStrategy::PartitionStrategyHash as u8;
        const LIST: u8 = PartitionStrategy::PartitionStrategyList as u8;
        const RANGE: u8 = PartitionStrategy::PartitionStrategyRange as u8;
        match spec.strategy {
            HASH => self.put(&format!(
                "FOR VALUES WITH (modulus {}, remainder {})",
                spec.modulus, spec.remainder
            )),
            LIST => {
                self.put("FOR VALUES IN (");
                for (place, value) in spec.listdatums.iter().enumerate() {
                    if place > 0 {
                        self.put(", ");
                    }
                    self.bound_value(value)?;
                }
                self.put(")");
            }
            RANGE => {
                self.put("FOR VALUES FROM ");
                self.range_bound(&spec.lowerdatums)?;
                self.put(" TO ");
                self.range_bound(&spec.upperdatums)?;
            }
            other => return internal(format!("unrecognized partition strategy: {other}")),
        }
        Ok(())
    }

    fn bound_value(&mut self, value: &Node) -> SqlResult<()> {
        match value {
            Node::Const(value) => self.constant(value, -1),
            other => internal(format!("unrecognized node type: {}", other.tag())),
        }
    }

    /// `get_range_partbound_string`.
    pub fn range_bound(&mut self, values: &[Node]) -> SqlResult<()> {
        self.put("(");
        for (place, value) in values.iter().enumerate() {
            let Node::PartitionRangeDatum(value) = value else {
                return internal(format!("unrecognized node type: {}", value.tag()));
            };
            if place > 0 {
                self.put(", ");
            }
            match (value.kind, &value.value) {
                (PartitionRangeDatumKind::PartitionRangeDatumMinvalue, _) => self.put("MINVALUE"),
                (PartitionRangeDatumKind::PartitionRangeDatumMaxvalue, _) => self.put("MAXVALUE"),
                (_, Some(value)) => self.bound_value(value)?,
                (_, None) => return internal("the bound of a partition has no value"),
            }
        }
        self.put(")");
        Ok(())
    }
}
