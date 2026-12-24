//! What a node reads or changes. Translated from commands/explain.c of the reference (see NOTICE).

use teseladb_rel_catalog::lsyscache::{
    get_func_name, get_func_namespace, get_namespace_name_or_temp, get_rel_name, get_rel_namespace,
};
use teseladb_rel_core::quote::quote_identifier;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{
    FunctionScan, JoinType, Node, RangeTblEntry, ScanDirection, SetOpCmd, TableFuncType,
};

use super::node::{Spot, Writer};

/// The name of an index: `explain_get_index_name`.
fn index_name(s: &mut Session, index: Oid) -> SqlResult<String> {
    get_rel_name(s, index)?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for index {}", index.0)))
}

fn join_name(of: JoinType) -> &'static str {
    match of {
        JoinType::JoinInner => "Inner",
        JoinType::JoinLeft => "Left",
        JoinType::JoinFull => "Full",
        JoinType::JoinRight => "Right",
        JoinType::JoinSemi => "Semi",
        JoinType::JoinAnti => "Anti",
        JoinType::JoinRightSemi => "Right Semi",
        JoinType::JoinRightAnti => "Right Anti",
        JoinType::JoinUniqueOuter | JoinType::JoinUniqueInner => "???",
    }
}

fn set_operation(of: SetOpCmd) -> &'static str {
    match of {
        SetOpCmd::SetopcmdIntersect => "Intersect",
        SetOpCmd::SetopcmdIntersectAll => "Intersect All",
        SetOpCmd::SetopcmdExcept => "Except",
        SetOpCmd::SetopcmdExceptAll => "Except All",
    }
}

/// The object a node reads, with its schema and what kind of name it has.
#[derive(Default)]
struct Object {
    name: Option<String>,
    schema: Option<String>,
    kind: Option<&'static str>,
}

impl Writer<'_> {
    /// A table of the statement and the name the plan gives it.
    pub(super) fn table(&self, at: u32) -> SqlResult<(&RangeTblEntry, &str)> {
        let i = at.wrapping_sub(1) as usize;
        let Some(Node::RangeTblEntry(entry)) = self.stmt.rtable.get(i) else {
            return Err(SqlError::internal(format!("a statement has no table {at}")));
        };
        let own = entry.eref.as_ref().and_then(|a| a.aliasname.as_deref());
        let name = self.texts.names().get(i).and_then(Option::as_deref).or(own);
        Ok((entry, name.unwrap_or_default()))
    }

    /// What goes after the name of a node.
    pub(super) fn target(&mut self, s: &mut Session, spot: Spot<'_>) -> SqlResult<()> {
        match spot.node {
            Node::SeqScan(n) => self.relation(s, spot.node, n.scan.scanrelid),
            Node::RemoteScan(n) => self.relation(s, spot.node, n.scan.scanrelid),
            Node::SampleScan(n) => self.relation(s, spot.node, n.scan.scanrelid),
            Node::BitmapHeapScan(n) => self.relation(s, spot.node, n.scan.scanrelid),
            Node::TidScan(n) => self.relation(s, spot.node, n.scan.scanrelid),
            Node::TidRangeScan(n) => self.relation(s, spot.node, n.scan.scanrelid),
            Node::SubqueryScan(n) => self.relation(s, spot.node, n.scan.scanrelid),
            Node::FunctionScan(n) => self.relation(s, spot.node, n.scan.scanrelid),
            Node::TableFuncScan(n) => self.relation(s, spot.node, n.scan.scanrelid),
            Node::ValuesScan(n) => self.relation(s, spot.node, n.scan.scanrelid),
            Node::CteScan(n) => self.relation(s, spot.node, n.scan.scanrelid),
            Node::WorkTableScan(n) => self.relation(s, spot.node, n.scan.scanrelid),
            // One over several tables names none, and the part of a plan that runs by columns neither.
            Node::ForeignScan(n) if n.scan.scanrelid > 0 => {
                self.relation(s, spot.node, n.scan.scanrelid)
            }
            Node::IndexScan(n) => {
                self.index(s, n.indexid, n.indexorderdir)?;
                self.relation(s, spot.node, n.scan.scanrelid)
            }
            Node::IndexOnlyScan(n) => {
                self.index(s, n.indexid, n.indexorderdir)?;
                self.relation(s, spot.node, n.scan.scanrelid)
            }
            Node::BitmapIndexScan(n) => {
                let name = index_name(s, n.indexid)?;
                if self.out.is_text() {
                    self.out.push(&format!(" on {}", quote_identifier(s, &name)));
                } else {
                    self.out.string("Index Name", &name);
                }
                Ok(())
            }
            Node::ModifyTable(n) => self.relation(s, spot.node, n.nominal_relation),
            Node::NestLoop(n) => {
                self.join(n.join.jointype, false);
                Ok(())
            }
            Node::LookupJoin(n) => {
                self.join(n.nest.join.jointype, true);
                Ok(())
            }
            Node::MergeJoin(n) => {
                self.join(n.join.jointype, true);
                Ok(())
            }
            Node::HashJoin(n) => {
                self.join(n.join.jointype, true);
                Ok(())
            }
            Node::SetOp(n) => {
                let command = set_operation(n.cmd);
                if self.out.is_text() {
                    self.out.push(&format!(" {command}"));
                } else {
                    self.out.string("Command", command);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn join(&mut self, of: JoinType, says_join: bool) {
        let name = join_name(of);
        if !self.out.is_text() {
            self.out.string("Join Type", name);
        } else if of != JoinType::JoinInner {
            self.out.push(&format!(" {name} Join"));
        } else if says_join {
            self.out.push(" Join");
        }
    }

    /// `ExplainIndexScanDetails`.
    fn index(&mut self, s: &mut Session, index: Oid, direction: ScanDirection) -> SqlResult<()> {
        let name = index_name(s, index)?;
        let backward = direction == ScanDirection::BackwardScanDirection;
        if self.out.is_text() {
            self.out.push(if backward { " Backward" } else { "" });
            self.out.push(&format!(" using {}", quote_identifier(s, &name)));
            return Ok(());
        }
        let direction = match direction {
            ScanDirection::BackwardScanDirection => "Backward",
            ScanDirection::ForwardScanDirection => "Forward",
            ScanDirection::NoMovementScanDirection => "???",
        };
        self.out.string("Scan Direction", direction);
        self.out.string("Index Name", &name);
        Ok(())
    }

    fn function(&self, s: &mut Session, n: &FunctionScan) -> SqlResult<Object> {
        let mut object = Object { kind: Some("Function Name"), ..Object::default() };
        // The planner may have changed the call for something else.
        if let [Node::RangeTblFunction(function)] = &n.functions[..]
            && let Some(Node::FuncExpr(call)) = &function.funcexpr
        {
            object.name = get_func_name(s, call.funcid)?;
            if self.o.verbose {
                let schema = get_func_namespace(s, call.funcid)?;
                object.schema = get_namespace_name_or_temp(s, schema)?;
            }
        }
        Ok(object)
    }

    fn object(&self, s: &mut Session, node: &Node, entry: &RangeTblEntry) -> SqlResult<Object> {
        let named = |name: Option<String>, kind| Object { name, schema: None, kind: Some(kind) };
        Ok(match node {
            Node::FunctionScan(n) => self.function(s, n)?,
            Node::TableFuncScan(n) => {
                let name = match n.tablefunc.as_ref().map(|f| f.functype) {
                    Some(TableFuncType::TftXmltable) => "xmltable",
                    Some(TableFuncType::TftJsonTable) => "json_table",
                    None => return Err(SqlError::internal("a table function has no function")),
                };
                named(Some(name.to_owned()), "Table Function Name")
            }
            Node::ValuesScan(_) | Node::SubqueryScan(_) => Object::default(),
            Node::CteScan(_) | Node::WorkTableScan(_) => named(entry.ctename.clone(), "CTE Name"),
            Node::NamedTuplestoreScan(_) => named(entry.enrname.clone(), "Tuplestore Name"),
            _ => {
                let mut object = named(get_rel_name(s, entry.relid)?, "Relation Name");
                if self.o.verbose {
                    let schema = get_rel_namespace(s, entry.relid)?;
                    object.schema = get_namespace_name_or_temp(s, schema)?;
                }
                object
            }
        })
    }

    /// Names what a node reads or changes: `ExplainTargetRel`.
    pub(super) fn relation(&mut self, s: &mut Session, node: &Node, at: u32) -> SqlResult<()> {
        let (entry, alias) = self.table(at)?;
        let alias = alias.to_owned();
        let Object { name, schema, kind } = self.object(s, node, entry)?;
        if !self.out.is_text() {
            if let (Some(kind), Some(name)) = (kind, &name) {
                self.out.string(kind, name);
            }
            if let Some(schema) = &schema {
                self.out.string("Schema", schema);
            }
            self.out.string("Alias", &alias);
            return Ok(());
        }
        self.out.push(" on");
        if let Some(name) = &name {
            self.out.push(" ");
            if let Some(schema) = &schema {
                self.out.push(&format!("{}.", quote_identifier(s, schema)));
            }
            self.out.push(&quote_identifier(s, name));
        }
        if name.as_deref() != Some(&alias) {
            self.out.push(&format!(" {}", quote_identifier(s, &alias)));
        }
        Ok(())
    }
}
