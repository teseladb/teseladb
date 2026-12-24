//! The conditions an index answers, from those of the plan. Translated from ExecIndexBuildScanKeys of
//! executor/nodeIndexscan.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{Datum, Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{CompareType, INDEX_VAR, Node, NullTestType, RowCompareExpr};

use crate::expr::{Context, Env, Program};
use crate::lookup::strategy_in;
use crate::state::EState;
use crate::typing::need;

/// The right side of a condition.
enum Argument {
    /// `IS NULL` and `IS NOT NULL` have none.
    Without,
    Value(Option<Datum>),
    /// It is worked out each time the scan starts.
    Run(Program),
}

struct Key {
    key: ScanKey,
    argument: Argument,
}

/// The conditions of an index, or the operators it gives an order by.
#[derive(Default)]
pub(super) struct IndexKeys {
    keys: Vec<Key>,
    /// Whether the index gives rows that do not meet the condition: it knows the first column of a comparison of rows only.
    pub loose: bool,
}

fn without_label(node: &Node) -> SqlResult<&Node> {
    match node {
        Node::RelabelType(label) => need(label.arg.as_ref()),
        node => Ok(node),
    }
}

fn oid_at(list: &[Node], at: usize) -> Oid {
    match list.get(at) {
        Some(Node::OidItem(oid)) => *oid,
        _ => Oid::INVALID,
    }
}

/// The column of the index a condition is about.
fn column_of(node: &Node, missing: &str) -> SqlResult<i16> {
    match without_label(node)? {
        Node::Var(var) if var.varno == INDEX_VAR => Ok(var.varattno),
        _ => Err(SqlError::internal(missing)),
    }
}

const NO_KEY: &str = "indexqual doesn't have key on left side";

struct Builder<'a> {
    env: Env<'a>,
    index: &'a Relation,
    ordering: bool,
}

impl Builder<'_> {
    /// The strategy and the type of the right side of an operator in the family of a column.
    fn place(
        &self,
        s: &mut Session,
        column: i16,
        operator: Oid,
        bogus: &str,
    ) -> SqlResult<(i16, Oid)> {
        let info = self.index.index.as_ref();
        let class = info.and_then(|i| {
            let at = usize::try_from(column).ok()?.checked_sub(1)?;
            i.classes.get(at).filter(|_| at < i.key_columns).copied()
        });
        let class = class.ok_or_else(|| SqlError::internal(bogus))?;
        strategy_in(s, operator, class, self.ordering)
    }

    fn argument(&self, s: &mut Session, node: &Node) -> SqlResult<Argument> {
        Ok(match (node, without_label(node)?) {
            (Node::RelabelType(label), Node::Const(c)) => {
                let value = c.constvalue.clone();
                Argument::Value(value.map(|v| s.relabel(v, label.resulttype)).transpose()?)
            }
            (_, Node::Const(c)) => Argument::Value(c.constvalue.clone()),
            (node, _) => Argument::Run(Program::new(s, &self.env, node)?),
        })
    }

    fn operator(
        &self,
        s: &mut Session,
        args: &[Node],
        operator: Oid,
        function: Oid,
        collation: Oid,
        any_of: bool,
    ) -> SqlResult<Key> {
        let [left, right] = args else { return Err(SqlError::internal(NO_KEY)) };
        let column = column_of(left, NO_KEY)?;
        let (strategy, subtype) = self.place(s, column, operator, "bogus index qualification")?;
        let strategy = strategy as u16;
        Ok(Key {
            key: ScanKey { column, strategy, subtype, collation, function, argument: None, any_of },
            argument: self.argument(s, right)?,
        })
    }

    /// A comparison of rows, as one of their first columns: every row that meets it meets this one.
    fn rows(&self, s: &mut Session, n: &RowCompareExpr) -> SqlResult<Key> {
        let mut first = None;
        for (i, (left, right)) in n.largs.iter().zip(&n.rargs).enumerate() {
            let column = column_of(left, NO_KEY)?;
            let operator = oid_at(&n.opnos, i);
            let bogus = "bogus RowCompare index qualification";
            let (strategy, subtype) = self.place(s, column, operator, bogus)?;
            if i32::from(strategy) != n.cmptype as i32 {
                let text = "RowCompare index qualification contains wrong operator";
                return Err(SqlError::internal(text));
            }
            if first.is_some() {
                continue;
            }
            let strategy = match n.cmptype {
                CompareType::CompareLt => CompareType::CompareLe,
                CompareType::CompareGt => CompareType::CompareGe,
                other => other,
            } as u16;
            let function = crate::lookup::operator_function(s, operator)?;
            let collation = oid_at(&n.inputcollids, i);
            let (argument, any_of) = (None, false);
            let key = ScanKey { column, strategy, subtype, collation, function, argument, any_of };
            first = Some(Key { key, argument: self.argument(s, right)? });
        }
        first.ok_or_else(|| SqlError::internal(NO_KEY))
    }

    fn key(&self, s: &mut Session, qual: &Node) -> SqlResult<Key> {
        match qual {
            Node::OpExpr(n) => self.operator(s, &n.args, n.opno, n.opfuncid, n.inputcollid, false),
            Node::ScalarArrayOpExpr(n) => {
                self.operator(s, &n.args, n.opno, n.opfuncid, n.inputcollid, true)
            }
            Node::RowCompareExpr(n) => self.rows(s, n),
            Node::NullTest(n) => {
                let column = column_of(need(n.arg.as_ref())?, "NullTest indexqual has wrong key")?;
                let strategy = u16::from(n.nulltesttype == NullTestType::IsNotNull);
                let (subtype, collation) = (Oid::INVALID, Oid::INVALID);
                let (function, argument, any_of) = (Oid::INVALID, None, false);
                let key =
                    ScanKey { column, strategy, subtype, collation, function, argument, any_of };
                Ok(Key { key, argument: Argument::Without })
            }
            other => {
                Err(SqlError::internal(format!("unsupported indexqual type: {}", other.tag())))
            }
        }
    }
}

impl IndexKeys {
    /// The conditions of a plan on the columns of an index.
    pub fn new(
        s: &mut Session,
        es: &Rc<EState>,
        index: &Relation,
        quals: &[Node],
    ) -> SqlResult<IndexKeys> {
        IndexKeys::build(s, es, index, quals, false)
    }

    /// The operators of a plan the index gives an order by.
    pub fn ordering(
        s: &mut Session,
        es: &Rc<EState>,
        index: &Relation,
        order: &[Node],
    ) -> SqlResult<IndexKeys> {
        IndexKeys::build(s, es, index, order, true)
    }

    fn build(
        s: &mut Session,
        es: &Rc<EState>,
        index: &Relation,
        quals: &[Node],
        ordering: bool,
    ) -> SqlResult<IndexKeys> {
        let builder = Builder { env: Env::new(es), index, ordering };
        let keys = quals.iter().map(|q| builder.key(s, q)).collect::<SqlResult<_>>()?;
        let loose = quals.iter().any(|q| matches!(q, Node::RowCompareExpr(_)));
        Ok(IndexKeys { keys, loose })
    }

    /// Whether some condition changes with the parameters.
    pub fn moves(&self) -> bool {
        self.keys.iter().any(|k| matches!(k.argument, Argument::Run(_)))
    }

    /// The conditions with their values; `None` when no row can meet them, as nothing is equal to a null.
    pub fn values(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<Vec<ScanKey>>> {
        let cx = Context::new(es);
        let mut values = Vec::with_capacity(self.keys.len());
        let mut possible = true;
        for key in &mut self.keys {
            let value = match &mut key.argument {
                Argument::Without => {
                    values.push(key.key.clone());
                    continue;
                }
                Argument::Value(value) => value.clone(),
                Argument::Run(program) => program.eval(s, &cx)?,
            };
            let value = match value {
                Some(value) if key.key.any_of => elements(s, &value, key.key.subtype)?,
                value => value,
            };
            possible &= value.is_some();
            values.push(ScanKey { argument: value, ..key.key.clone() });
        }
        Ok(possible.then_some(values))
    }
}

/// An array without its nulls, which are equal to nothing; `None` without elements.
fn elements(s: &mut Session, value: &Datum, element: Oid) -> SqlResult<Option<Datum>> {
    let layout = s.type_info(element)?.layout;
    let array = Array::from_datum(value, layout)?;
    if array.values.iter().all(Option::is_some) {
        return Ok((!array.values.is_empty()).then(|| value.clone()));
    }
    let left: Vec<_> = array.values.into_iter().filter(Option::is_some).collect();
    if left.is_empty() {
        return Ok(None);
    }
    Array::vector(array.element, left).to_datum(layout).map(Some)
}
