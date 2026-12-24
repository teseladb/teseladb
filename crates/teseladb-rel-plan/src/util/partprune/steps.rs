//! The steps that say which partitions can have rows some conditions accept: `gen_partprune_steps` and what it uses.

use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::partition::{
    PARTITION_STRATEGY_HASH, PARTITION_STRATEGY_LIST, PARTITION_STRATEGY_RANGE,
};
use teseladb_rel_nodes::{
    Bitmapset, BoolExprType, Node, PartitionPruneCombineOp, PartitionPruneStep,
    PartitionPruneStepCombine, PartitionPruneStepOp,
};

use super::super::make::args_of;
use super::super::opfamily::{EQUAL, GREATER, GREATER_EQUAL, LESS, LESS_EQUAL, strategy_in};
use super::super::predtest::refuted_by;
use super::key::{Match, match_clause};
use crate::info::rel::PartInfo;

/// `HTEqualStrategyNumber`.
const HASH_EQUAL: i16 = 1;

/// Who runs the steps: `PartClauseTarget`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target {
    /// The planner, with constants.
    Planner,
    /// The executor, before it starts.
    Initial,
    /// The executor, each time a parameter changes.
    Exec,
}

/// A condition over a column of the key: `PartClauseInfo`.
#[derive(Clone, Debug)]
pub(super) struct KeyClause {
    pub keyno: usize,
    pub opno: Oid,
    pub is_ne: bool,
    pub expr: Node,
    pub cmpfn: Oid,
    /// 0 when it was not looked for yet.
    pub strategy: i16,
}

/// The steps found: `GeneratePruningStepsContext`.
pub(super) struct Generator<'a> {
    pub s: &'a mut Session,
    pub part: &'a PartInfo,
    pub target: Target,
    steps: Vec<Node>,
    pub mutable: bool,
    pub exec_param: bool,
}

/// What `gen_partprune_steps` leaves.
pub(super) struct Found {
    pub steps: Vec<Node>,
    /// Whether there is something the planner could not use and the executor can before it starts.
    pub mutable: bool,
    pub exec_param: bool,
    pub contradictory: bool,
}

/// `gen_partprune_steps`.
pub(super) fn generate(
    s: &mut Session,
    part: &PartInfo,
    clauses: &[Node],
    target: Target,
) -> SqlResult<Found> {
    let mut clauses = clauses.to_vec();
    // The default partition can be left out by what the table is of its own parent.
    if has_default(part) {
        clauses.extend(part.qual.iter().cloned());
    }
    let mut of =
        Generator { s, part, target, steps: Vec::new(), mutable: false, exec_param: false };
    let contradictory = of.conditions(&clauses)?.is_none();
    Ok(Found { steps: of.steps, mutable: of.mutable, exec_param: of.exec_param, contradictory })
}

fn has_default(part: &PartInfo) -> bool {
    part.desc.bounds.as_ref().is_some_and(|b| b.default_index.is_some())
}

impl Generator<'_> {
    /// `gen_partprune_steps_internal`: the steps of conditions that hold together, by their number; the last one is of all of
    /// them. `None` when they never hold.
    pub(super) fn conditions(&mut self, clauses: &[Node]) -> SqlResult<Option<Vec<i32>>> {
        self.s.check_stack()?;
        let part = self.part;
        if has_default(part) && refuted_by(self.s, &part.qual, clauses, false)? {
            return Ok(None);
        }
        let natts = part.exprs.len();
        let strategy = part.key.strategy;
        let mut by_key: Vec<Vec<KeyClause>> = vec![Vec::new(); natts];
        let (mut null, mut not_null) = (Bitmapset::new(), Bitmapset::new());
        let mut result = Vec::new();
        for clause in clauses {
            if let Node::Const(c) = clause
                && !c.constvalue.as_ref().map_or(Ok(false), |v| v.as_bool())?
            {
                return Ok(None);
            }
            if let Some(args) = args_of(clause, BoolExprType::OrExpr) {
                let Some(step) = self.any_of(args)? else { return Ok(None) };
                result.push(step);
                continue;
            }
            if let Some(args) = args_of(clause, BoolExprType::AndExpr) {
                let Some(steps) = self.conditions(args)? else { return Ok(None) };
                result.extend(steps.last());
                continue;
            }
            for (i, of_key) in by_key.iter_mut().enumerate() {
                match match_clause(self, clause, i)? {
                    Match::No => continue,
                    Match::Unsupported => {}
                    Match::Contradiction => return Ok(None),
                    Match::Steps(steps) => result.extend(steps),
                    Match::Clause(_) if null.contains(i) => return Ok(None),
                    Match::Clause(found) => of_key.push(found),
                    Match::IsNull if not_null.contains(i) || !of_key.is_empty() => {
                        return Ok(None);
                    }
                    Match::IsNull => {
                        null.insert(i);
                    }
                    Match::IsNotNull if null.contains(i) => return Ok(None),
                    Match::IsNotNull => {
                        not_null.insert(i);
                    }
                }
                break;
            }
        }
        if !null.is_empty() && (strategy != PARTITION_STRATEGY_HASH || null.len() == natts) {
            result.push(self.step(0, false, (Vec::new(), Vec::new()), &null));
        } else if by_key.iter().any(|c| !c.is_empty()) {
            result.extend(self.comparisons(by_key, &null)?);
        } else if not_null.len() == natts {
            // Every partition but the one of the nulls.
            result.push(self.step(0, false, (Vec::new(), Vec::new()), &Bitmapset::new()));
        }
        if result.len() > 1 {
            let last = self.combine(&result, PartitionPruneCombineOp::PartpruneCombineIntersect);
            result.push(last);
        }
        Ok(Some(result))
    }

    /// The step of conditions of which one has to hold; `None` when none can.
    fn any_of(&mut self, args: &[Node]) -> SqlResult<Option<i32>> {
        let union = PartitionPruneCombineOp::PartpruneCombineUnion;
        let mut arms = Vec::new();
        for arg in args {
            let Some(steps) = self.conditions(std::slice::from_ref(arg))? else { continue };
            arms.push(match steps.last() {
                Some(last) => *last,
                // It says nothing of the key, so every partition is needed.
                None => self.combine(&[], union),
            });
        }
        Ok((!arms.is_empty()).then(|| self.combine(&arms, union)))
    }

    /// `gen_prune_step_op`.
    fn step(
        &mut self,
        strategy: i16,
        is_ne: bool,
        (exprs, cmpfns): (Vec<Node>, Vec<Oid>),
        nullkeys: &Bitmapset,
    ) -> i32 {
        let step_id = self.steps.len() as i32;
        let step = PartitionPruneStepOp {
            step: PartitionPruneStep { step_id },
            opstrategy: if is_ne { 0 } else { strategy as u16 },
            exprs,
            cmpfns: cmpfns.into_iter().map(Node::OidItem).collect(),
            nullkeys: nullkeys.clone(),
        };
        self.steps.push(step.into());
        step_id
    }

    /// `gen_prune_step_combine`.
    fn combine(&mut self, sources: &[i32], combine_op: PartitionPruneCombineOp) -> i32 {
        let step_id = self.steps.len() as i32;
        let step = PartitionPruneStepCombine {
            step: PartitionPruneStep { step_id },
            combine_op,
            source_stepids: sources.iter().copied().map(Node::IntItem).collect(),
        };
        self.steps.push(step.into());
        step_id
    }

    /// `gen_prune_steps_from_opexps`: the steps of the comparisons with the columns of the key.
    fn comparisons(
        &mut self,
        by_key: Vec<Vec<KeyClause>>,
        null: &Bitmapset,
    ) -> SqlResult<Vec<i32>> {
        let kind = self.part.key.strategy;
        let hashed = kind == PARTITION_STRATEGY_HASH;
        // Those of each strategy, in the order of the columns.
        let mut by_strategy: [Vec<KeyClause>; GREATER as usize + 1] = Default::default();
        for (i, clauses) in by_key.into_iter().enumerate() {
            // A range is known only by its first columns, and a hash only by all of them.
            if kind == PARTITION_STRATEGY_RANGE && clauses.is_empty() {
                break;
            }
            if hashed && clauses.is_empty() && !null.contains(i) {
                return Ok(Vec::new());
            }
            let mut goes_on = true;
            for mut clause in clauses {
                if clause.strategy == 0 {
                    let family = self.part.key.columns[i].family;
                    clause.strategy = strategy_in(self.s, clause.opno, family)?;
                }
                if hashed && clause.strategy != HASH_EQUAL {
                    return Err(SqlError::internal("invalid clause for hash partitioning"));
                }
                goes_on &= hashed || !matches!(clause.strategy, LESS | GREATER);
                by_strategy[clause.strategy as usize].push(clause);
            }
            if !goes_on {
                break;
            }
        }
        let mut made = Vec::new();
        if hashed {
            let all = &by_strategy[HASH_EQUAL as usize];
            let Some(last) = all.last().map(|c| c.keyno) else { return Ok(made) };
            let prefix: Vec<_> = (0..last).map(|k| of_key(all, k)).collect();
            let prefix: Vec<_> = prefix.into_iter().filter(|c| !c.is_empty()).collect();
            for clause in all.iter().filter(|c| c.keyno == last) {
                made.extend(self.with_prefix(clause, null, &prefix));
            }
            return Ok(made);
        }
        debug_assert!(matches!(kind, PARTITION_STRATEGY_LIST | PARTITION_STRATEGY_RANGE));
        for strategy in LESS..=GREATER {
            'clauses: for clause in &by_strategy[strategy as usize] {
                let mut prefix = Vec::with_capacity(clause.keyno);
                for keyno in 0..clause.keyno {
                    let mut before = of_key(&by_strategy[EQUAL as usize], keyno);
                    if matches!(strategy, LESS | LESS_EQUAL) {
                        before.extend(of_key(&by_strategy[LESS_EQUAL as usize], keyno));
                    }
                    if matches!(strategy, GREATER | GREATER_EQUAL) {
                        before.extend(of_key(&by_strategy[GREATER_EQUAL as usize], keyno));
                    }
                    if before.is_empty() {
                        break 'clauses;
                    }
                    prefix.push(before);
                }
                made.extend(self.with_prefix(clause, &Bitmapset::new(), &prefix));
            }
        }
        Ok(made)
    }

    /// `get_steps_using_prefix`: a step for each way to take one condition of every column before that of `last`.
    fn with_prefix(
        &mut self,
        last: &KeyClause,
        null: &Bitmapset,
        prefix: &[Vec<&KeyClause>],
    ) -> Vec<i32> {
        let mut ways: Vec<Vec<&KeyClause>> = vec![Vec::new()];
        for column in prefix {
            let with = |way: &Vec<_>| -> Vec<Vec<_>> {
                column.iter().map(|c| way.iter().copied().chain([*c]).collect()).collect()
            };
            ways = ways.iter().flat_map(with).collect();
        }
        let mut made = Vec::with_capacity(ways.len());
        for mut way in ways {
            way.push(last);
            let sides = way.iter().map(|c| (c.expr.clone(), c.cmpfn)).unzip();
            made.push(self.step(last.strategy, last.is_ne, sides, null));
        }
        made
    }
}

/// The conditions over a column of the key.
fn of_key(clauses: &[KeyClause], keyno: usize) -> Vec<&KeyClause> {
    clauses.iter().filter(|c| c.keyno == keyno).collect()
}
