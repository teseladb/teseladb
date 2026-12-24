//! Partitioned tables in the session in memory.

use teseladb_rel_core::ids::{
    pg_class, pg_inherits, pg_opclass, pg_partitioned_table as part, pg_type,
};
use teseladb_rel_core::{Oid, Row};
use teseladb_rel_nodes::partition::PARTITION_STRATEGY_HASH;
use teseladb_rel_nodes::{Node, PartitionBoundSpec, to_text};

use crate::{Kit, Memory, vector};

impl Kit {
    /// Makes a table partitioned by some of its columns with the class of operators of their types.
    pub fn partitioned(
        &mut self,
        name: &str,
        columns: &[(&str, Oid)],
        strategy: u8,
        key: &[i16],
    ) -> Oid {
        let table = self.memory.new_oid();
        self.relation(table, name, pg_class::RELKIND_PARTITIONED_TABLE, columns, &[]);
        self.add_partition_key(table, strategy, key);
        table
    }

    fn add_partition_key(&mut self, table: Oid, strategy: u8, key: &[i16]) {
        let desc = self.session.relation(table).expect("the table").desc.clone();
        let of = |k: &i16| desc.attribute(*k).expect("a column").clone();
        let method = if strategy == PARTITION_STRATEGY_HASH { Oid(405) } else { Oid(403) };
        let known = self.memory.rows(pg_opclass::OPERATOR_CLASS_RELATION_ID);
        let class = |of: Oid| {
            let found = known.iter().find(|c| {
                c.oid(pg_opclass::OPCMETHOD) == Ok(method)
                    && c.oid(pg_opclass::OPCINTYPE) == Ok(of)
                    && c.bool(pg_opclass::OPCDEFAULT) == Ok(true)
            });
            found.and_then(|c| c.oid(pg_opclass::OID).ok()).expect("a class of operators")
        };
        let classes: Vec<Oid> = key.iter().map(|k| class(of(k).type_oid)).collect();
        let collations: Vec<Oid> = key.iter().map(|k| of(k).collation).collect();
        let set = [
            (part::PARTRELID, table.into()),
            (part::PARTSTRAT, strategy.into()),
            (part::PARTNATTS, (key.len() as i16).into()),
            (part::PARTDEFID, Oid::INVALID.into()),
            (part::PARTATTRS, vector(pg_type::INT2OID, key)),
            (part::PARTCLASS, vector(pg_type::OIDOID, &classes)),
            (part::PARTCOLLATION, vector(pg_type::OIDOID, &collations)),
        ];
        let row = Memory::blank(part::NATTS_PG_PARTITIONED_TABLE, &set);
        self.memory.push(part::PARTITIONED_RELATION_ID, row);
    }

    /// Makes a table with these columns a partition of another with these bounds.
    pub fn partition(
        &mut self,
        parent: Oid,
        name: &str,
        columns: &[(&str, Oid)],
        spec: PartitionBoundSpec,
    ) -> Oid {
        let table = self.table(name, columns, &[]);
        self.attach(parent, table, spec);
        table
    }

    /// Makes a table that is there a partition of another.
    pub fn attach(&mut self, parent: Oid, table: Oid, spec: PartitionBoundSpec) {
        let is_default = spec.is_default;
        let text = to_text(&Node::PartitionBoundSpec(Box::new(spec)));
        self.memory.change(pg_class::RELATION_RELATION_ID, |row| {
            (row.oid(pg_class::OID) == Ok(table)).then(|| {
                row.with(pg_class::RELISPARTITION, Some(true.into()))
                    .with(pg_class::RELPARTBOUND, Some(text.as_str().into()))
            })
        });
        if is_default {
            self.memory.change(part::PARTITIONED_RELATION_ID, |row: &Row| {
                (row.oid(part::PARTRELID) == Ok(parent))
                    .then(|| row.with(part::PARTDEFID, Some(table.into())))
            });
        }
        let set = [
            (pg_inherits::INHRELID, table.into()),
            (pg_inherits::INHPARENT, parent.into()),
            (pg_inherits::INHSEQNO, 1i32.into()),
            (pg_inherits::INHDETACHPENDING, false.into()),
        ];
        let row = Memory::blank(pg_inherits::NATTS_PG_INHERITS, &set);
        self.memory.push(pg_inherits::INHERITS_RELATION_ID, row);
    }
}
