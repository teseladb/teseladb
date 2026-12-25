//! Translated from optimizer/prep/prepagg.c of the reference (see NOTICE): the aggregates of a query, which of them are the
//! same or share their state, and what they cost.

use std::rc::Rc;

use teseladb_rel_catalog::coercion::{enforce_generic_type_consistency, is_polymorphic};
use teseladb_rel_core::functions::{self, F_ARRAY_APPEND};
use teseladb_rel_core::ids::{CacheId, pg_aggregate as agg, pg_type};
use teseladb_rel_core::{Oid, Row, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{AggSplit, Aggref, Node};

use crate::info::rel::{AggInfo, AggTransInfo};
use crate::info::target::entry;
use crate::info::{Planner, RootId};
use crate::util::clauses::contain_volatile_functions;
use crate::util::cost::{QualCost, cost_qual_eval, function_cost};
use crate::util::expr::{expr_type, expr_typmod};
use crate::util::walk::{Mutate, mutate_children, mutate_list};
use crate::util::width::type_average_width;

/// The memory a state of the server's own has at first, and the one an array that grows has.
const DEFAULT_STATE: i32 = 8192;
const ARRAY_STATE: i32 = 1024;
/// `MAXIMUM_ALIGNOF`.
const ALIGN: i32 = 8;

/// `AggClauseCosts`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[allow(missing_docs)]
pub struct AggCosts {
    pub transition: QualCost,
    pub last: QualCost,
    /// The bytes of the states of a group.
    pub space: u64,
}

struct Mark<'a, 'p>(&'a mut Planner<'p>, RootId);

impl Mutate for Mark<'_, '_> {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        match node {
            // Its arguments have no other aggregate of this level.
            Node::Aggref(aggref) if aggref.agglevelsup == 0 => mark(self.0, self.1, aggref),
            _ => mutate_children(node, self),
        }
    }
}

/// `preprocess_aggrefs`: gives each aggregate its number and that of its state.
pub fn preprocess_aggrefs(p: &mut Planner<'_>, root: RootId, nodes: &mut [Node]) -> SqlResult<()> {
    mutate_list(nodes, &mut Mark(p, root))
}

/// `resolve_aggregate_transtype`: the type of the state, when it is that of an argument.
fn transition_type(p: &mut Planner<'_>, aggref: &Aggref, declared: Oid) -> SqlResult<Oid> {
    if !is_polymorphic(declared) {
        return Ok(declared);
    }
    let mut types = p.s.function(aggref.aggfnoid)?.arg_types.clone();
    let actual = aggref.aggargtypes.iter().filter_map(|node| match node {
        Node::OidItem(oid) => Some(*oid),
        _ => None,
    });
    let actual: Vec<_> = actual.collect();
    enforce_generic_type_consistency(p.s, &actual, &mut types, declared, false)
}

/// `preprocess_aggref`.
fn mark(p: &mut Planner<'_>, root: RootId, aggref: &mut Aggref) -> SqlResult<()> {
    let function = aggref.aggfnoid;
    let row = p.s.lookup(CacheId::Aggfnoid, &[function.into()])?.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for aggregate {function}"))
    })?;
    aggref.aggtranstype = transition_type(p, aggref, row.oid(agg::AGGTRANSTYPE)?)?;
    let shareable = row.char(agg::AGGFINALMODIFY)? != agg::AGGMODIFY_READ_WRITE;
    let (same, states) = match compatible(p, root, aggref)? {
        Ok(number) => (Some(number), Vec::new()),
        Err(states) => (None, states),
    };
    if let Some(number) = same {
        aggref.aggno = number as i32;
        aggref.aggtransno = p.st[root].agginfos[number].transno as i32;
        let known = Node::from(aggref.clone());
        p.st[root].agginfos[number].aggrefs.push(known);
        return Ok(());
    }
    if !aggref.aggorder.is_empty() || !aggref.aggdistinct.is_empty() {
        p.st[root].num_ordered_aggs += 1;
        p.st[root].has_non_partial_aggs = true;
    }
    let state = new_state(p, aggref, &row)?;
    let shared = states.into_iter().filter(|_| shareable).find(|n| {
        let known = &p.st[root].aggtransinfos[*n];
        known.transfn_oid == state.transfn_oid
            && known.aggtranstype == state.aggtranstype
            && known.serialfn_oid == state.serialfn_oid
            && known.deserialfn_oid == state.deserialfn_oid
            && known.combinefn_oid == state.combinefn_oid
            && known.init_value == state.init_value
    });
    let transno = match shared {
        Some(number) => number,
        None => {
            note_partial(p, root, &state)?;
            p.st[root].aggtransinfos.push(state);
            p.st[root].aggtransinfos.len() - 1
        }
    };
    aggref.aggno = p.st[root].agginfos.len() as i32;
    aggref.aggtransno = transno as i32;
    let finalfn_oid = row.oid(agg::AGGFINALFN)?;
    let aggrefs = vec![aggref.clone().into()];
    p.st[root].agginfos.push(AggInfo { aggrefs, transno, shareable, finalfn_oid });
    Ok(())
}

/// Whether the aggregates can be worked out by parts.
fn note_partial(p: &mut Planner<'_>, root: RootId, state: &AggTransInfo) -> SqlResult<()> {
    if p.st[root].has_non_partial_aggs {
        return Ok(());
    }
    if !state.combinefn_oid.is_valid() {
        p.st[root].has_non_partial_aggs = true;
    } else if state.aggtranstype == pg_type::INTERNALOID {
        let sent = state.serialfn_oid.is_valid() && state.deserialfn_oid.is_valid();
        // The elements of the array go between processes in the binary form of their type.
        let elements = state.serialfn_oid == functions::F_ARRAY_AGG_SERIALIZE
            || state.deserialfn_oid == functions::F_ARRAY_AGG_DESERIALIZE;
        if !sent || elements && !can_send(p.s, &state.args)? {
            p.st[root].has_non_serial_aggs = true;
        }
    }
    Ok(())
}

/// `agg_args_support_sendreceive`: whether the arguments of an aggregate can be sent and read again. An anonymous record
/// cannot: who reads it does not know its columns.
fn can_send(s: &mut Session, args: &[Node]) -> SqlResult<bool> {
    for arg in args {
        let Some(expr) = entry(arg).and_then(|e| e.expr.as_ref()) else { continue };
        let of = expr_type(s, expr)?;
        if of == pg_type::RECORDOID {
            return Ok(false);
        }
        let row = s.need(CacheId::Typeoid, &[of.into()])?;
        if !row.bool(pg_type::TYPBYVAL)?
            && !(row.oid(pg_type::TYPSEND)?.is_valid() && row.oid(pg_type::TYPRECEIVE)?.is_valid())
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `AggTransInfo` of a new aggregate.
fn new_state(p: &mut Planner<'_>, aggref: &Aggref, row: &Rc<Row>) -> SqlResult<AggTransInfo> {
    let aggtranstype = aggref.aggtranstype;
    let mut aggtranstypmod = -1;
    if let Some(first) = aggref.args.first().and_then(entry).and_then(|e| e.expr.as_ref())
        && expr_type(p.s, first)? == aggtranstype
    {
        aggtranstypmod = expr_typmod(p.s, first)?;
    }
    let info = p.s.type_info(aggtranstype)?;
    Ok(AggTransInfo {
        args: aggref.args.clone(),
        aggfilter: aggref.aggfilter.clone(),
        transfn_oid: row.oid(agg::AGGTRANSFN)?,
        serialfn_oid: row.oid(agg::AGGSERIALFN)?,
        deserialfn_oid: row.oid(agg::AGGDESERIALFN)?,
        combinefn_oid: row.oid(agg::AGGCOMBINEFN)?,
        aggtranstype,
        aggtranstypmod,
        transtype_len: info.layout.length,
        transtype_by_val: info.row.bool(pg_type::TYPBYVAL)?,
        aggtransspace: row.need(agg::AGGTRANSSPACE)?.as_i32()?,
        // The text is enough to know whether two states start alike.
        init_value: row.get(agg::AGGINITVAL).cloned(),
    })
}

/// `find_compatible_agg`: the aggregate that is the same, or the states another one with the same arguments could share.
fn compatible(
    p: &mut Planner<'_>,
    root: RootId,
    new: &Aggref,
) -> SqlResult<Result<usize, Vec<usize>>> {
    let mut states = Vec::new();
    if contain_volatile_functions(p.s, &new.clone().into())? {
        return Ok(Err(states));
    }
    for (number, info) in p.st[root].agginfos.iter().enumerate() {
        let Some(Node::Aggref(old)) = info.aggrefs.first() else { continue };
        let alike = new.inputcollid == old.inputcollid
            && new.aggtranstype == old.aggtranstype
            && new.aggstar == old.aggstar
            && new.aggvariadic == old.aggvariadic
            && new.aggkind == old.aggkind
            && new.args == old.args
            && new.aggorder == old.aggorder
            && new.aggdistinct == old.aggdistinct
            && new.aggfilter == old.aggfilter;
        if !alike {
            continue;
        }
        if new.aggfnoid == old.aggfnoid
            && new.aggtype == old.aggtype
            && new.aggcollid == old.aggcollid
            && new.aggdirectargs == old.aggdirectargs
        {
            return Ok(Ok(number));
        }
        if info.shareable {
            states.push(info.transno);
        }
    }
    Ok(Err(states))
}

/// `get_agg_clause_costs`, for aggregates that are worked out at once.
pub fn agg_costs(p: &mut Planner<'_>, root: RootId) -> SqlResult<AggCosts> {
    agg_costs_of(p, root, AggSplit::AggsplitSimple)
}

/// The same of one of the phases of the groups, or of the only one.
pub fn agg_costs_of(p: &mut Planner<'_>, root: RootId, split: AggSplit) -> SqlResult<AggCosts> {
    let mut costs = AggCosts::default();
    for state in p.st[root].aggtransinfos.clone() {
        // It reads the states of the first phase, or the rows.
        let combines = split == AggSplit::AggsplitFinalDeserial;
        let step = if combines { state.combinefn_oid } else { state.transfn_oid };
        costs.transition += function_cost(p.s, step, None)?;
        if combines && state.deserialfn_oid.is_valid() {
            costs.transition += function_cost(p.s, state.deserialfn_oid, None)?;
        }
        if split == AggSplit::AggsplitInitialSerial && state.serialfn_oid.is_valid() {
            costs.last += function_cost(p.s, state.serialfn_oid, None)?;
        }
        if !combines {
            let given = state.args.iter().chain(&state.aggfilter);
            costs.transition += cost_qual_eval(p.s, Some(&mut p.st.view(root)), given)?;
        }
        costs.space += space(p, &state)?;
    }
    for info in p.st[root].agginfos.clone() {
        if split != AggSplit::AggsplitInitialSerial && info.finalfn_oid.is_valid() {
            costs.last += function_cost(p.s, info.finalfn_oid, None)?;
        }
        if let Some(Node::Aggref(aggref)) = info.aggrefs.first() {
            let given = &aggref.aggdirectargs;
            costs.last += cost_qual_eval(p.s, Some(&mut p.st.view(root)), given)?;
        }
    }
    Ok(costs)
}

/// The bytes of a state besides those of its group.
fn space(p: &mut Planner<'_>, state: &AggTransInfo) -> SqlResult<u64> {
    if state.transtype_by_val {
        // What the server keeps for itself is behind a pointer.
        let own = if state.aggtransspace > 0 { state.aggtransspace } else { DEFAULT_STATE };
        return Ok(if state.aggtranstype == pg_type::INTERNALOID { own as u64 } else { 0 });
    }
    let width = if state.aggtransspace > 0 {
        state.aggtransspace
    } else if state.transfn_oid == F_ARRAY_APPEND {
        ARRAY_STATE
    } else {
        type_average_width(p.s, state.aggtranstype, state.aggtranstypmod)?
    };
    // With the two pointers of its place in the memory of the group.
    Ok(((width + ALIGN - 1) / ALIGN * ALIGN + 16) as u64)
}
