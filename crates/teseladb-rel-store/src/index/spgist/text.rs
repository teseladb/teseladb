//! Translated from access/spgist/spgtextproc.c of the reference (see NOTICE): the texts by their bytes, each inner tuple
//! with the ones they share and a node for the byte that comes next.

use std::cmp::Ordering;

use teseladb_rel_core::functions::{F_BTTEXTCMP, F_STARTS_WITH};
use teseladb_rel_core::ids::pg_type::{INT2OID, TEXTOID};
use teseladb_rel_core::index_support::{
    SpgAction, SpgChoose, SpgConfig, SpgInnerConsistent, SpgLeafConsistent, SpgPickSplit, SpgVisit,
    context,
};
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult};

use crate::key::resolve::orders_by_bytes;

type Result = SqlResult<Option<Datum>>;

/// The most bytes of a prefix, which are those the reference has room for (`SPGIST_MAX_PREFIX_LENGTH`).
const LONGEST_PREFIX: usize = 8192 - 258 * 16 - 100;
/// The label of the texts that end there.
const END: i16 = -1;
/// The label of the only node of a tuple put above another that takes no more nodes.
const ABOVE: i16 = -2;

/// The strategies of the operators by bytes, which are those of the B-tree.
mod by {
    pub const LESS: u16 = 1;
    pub const LESS_EQUAL: u16 = 2;
    pub const EQUAL: u16 = 3;
    pub const GREATER_EQUAL: u16 = 4;
    pub const GREATER: u16 = 5;
    /// `RTPrefixStrategyNumber`.
    pub const PREFIX: u16 = 28;
    /// `SPG_STRATEGY_ADDITION`: what those that follow the collation add.
    pub const COLLATED: u16 = 10;
}

fn collated(strategy: u16) -> bool {
    strategy > by::COLLATED && strategy != by::PREFIX
}

fn config(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgConfig>(c)?;
    let mut call = call.set();
    (call.prefix, call.label) = (TEXTOID, INT2OID);
    (call.can_return_data, call.long_values_ok) = (true, true);
    Ok(None)
}

fn common(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).take_while(|(a, b)| a == b).count()
}

/// The label of what is left of a text.
fn label(rest: &[u8]) -> i16 {
    rest.first().map_or(END, |b| i16::from(*b))
}

/// A prefix, if there is one.
fn some(bytes: &[u8]) -> Option<Datum> {
    (!bytes.is_empty()).then(|| Datum::bytes(bytes))
}

fn choose(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgChoose>(c)?;
    let mut call = call.set();
    let datum = call.datum.clone();
    let text = datum.as_bytes()?.get(call.level as usize..).unwrap_or_default();
    let prefix = call.inner.prefix.clone().unwrap_or_else(|| Datum::bytes([]));
    let prefix = prefix.as_bytes()?;
    let shared = common(text, prefix);
    if shared < prefix.len() {
        // The text does not have the whole prefix.
        call.action = Some(SpgAction::Split {
            prefix: some(&prefix[..shared]),
            labels: vec![Some(label(&prefix[shared..]).into())],
            child: 0,
            postfix: some(&prefix[shared + 1..]),
        });
        return Ok(None);
    }
    let label = label(&text[shared..]);
    let mut labels = Vec::with_capacity(call.inner.labels.len());
    for label in call.inner.labels.iter().flatten() {
        labels.push(label.as_i16()?);
    }
    call.action = Some(match labels.binary_search(&label) {
        Ok(node) => {
            let used = shared + usize::from(label >= 0);
            SpgAction::Match { node, level_add: used as i32, rest: Datum::bytes(&text[used..]) }
        }
        // No node can be added, so another tuple goes above, with the prefix and a node for this one.
        Err(_) if call.inner.all_the_same => SpgAction::Split {
            prefix: call.inner.prefix.clone(),
            labels: vec![Some(ABOVE.into())],
            child: 0,
            postfix: None,
        },
        Err(node) => SpgAction::Add { label: Some(label.into()), node },
    });
    Ok(None)
}

fn pick_split(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgPickSplit>(c)?;
    let mut call = call.set();
    let datums = call.datums.clone();
    let texts = datums.iter().map(Datum::as_bytes).collect::<SqlResult<Vec<_>>>()?;
    let first = texts.first().copied().unwrap_or_default();
    let shared = texts.iter().map(|t| common(first, t)).min().unwrap_or(0).min(LONGEST_PREFIX);
    call.prefix = some(&first[..shared]);
    let mut labels: Vec<i16> = texts.iter().map(|t| label(&t[shared..])).collect();
    let each = labels.clone();
    // In order, for them to be searched.
    labels.sort_unstable();
    labels.dedup();
    call.nodes = labels.len();
    call.map = each.iter().map(|l| labels.partition_point(|other| other < l)).collect();
    call.labels = labels.into_iter().map(|l| Some(l.into())).collect();
    let rest = |t: &&[u8]| Datum::bytes(t.get(shared + 1..).unwrap_or_default());
    call.leaves = texts.iter().map(rest).collect();
    Ok(None)
}

fn unrecognized(strategy: u16) -> SqlError {
    SqlError::internal(format!("unrecognized strategy number: {strategy}"))
}

/// Whether a text that starts with some bytes can meet a condition.
fn starts(strategy: u16, start: &[u8], query: &[u8]) -> SqlResult<bool> {
    let length = start.len().min(query.len());
    let order = start[..length].cmp(&query[..length]);
    Ok(match strategy {
        by::LESS | by::LESS_EQUAL => order.is_le(),
        by::EQUAL => order.is_eq() && query.len() >= start.len(),
        by::GREATER_EQUAL | by::GREATER => order.is_ge(),
        by::PREFIX => order.is_eq(),
        _ => return Err(unrecognized(strategy)),
    })
}

fn inner_consistent(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let bytes = orders_by_bytes(c.collation);
    let call = context::<SpgInnerConsistent>(c)?;
    let mut call = call.set();
    let mut start = Vec::new();
    for part in [&call.path.reconstructed, &call.inner.prefix].into_iter().flatten() {
        start.extend_from_slice(part.as_bytes()?);
    }
    let level = call.path.level as usize;
    let mut visit = Vec::new();
    for (node, label) in call.inner.labels.iter().enumerate() {
        let label = label.as_ref().map_or(Ok(END), Datum::as_i16)?;
        let mut text = start.clone();
        // A zero byte is in no text.
        text.extend(u8::try_from(label).ok().filter(|b| *b != 0));
        let mut met = true;
        for key in call.keys.iter() {
            let strategy = match key.strategy {
                // The start of a text says nothing of its place in another order.
                strategy if collated(strategy) && !bytes => continue,
                strategy if collated(strategy) => strategy - by::COLLATED,
                strategy => strategy,
            };
            let Some(query) = &key.argument else { continue };
            met = starts(strategy, &text, query.as_bytes()?)?;
            if !met {
                break;
            }
        }
        if met {
            visit.push(SpgVisit {
                node,
                level_add: (text.len() - level) as i32,
                reconstructed: Some(Datum::bytes(text)),
                ..SpgVisit::default()
            });
        }
    }
    call.visit = visit;
    Ok(None)
}

fn leaf_consistent(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let collation = c.collation;
    let call = context::<SpgLeafConsistent>(c)?;
    let (keys, level) = (call.get().keys.clone(), call.get().path.level as usize);
    let mut text = Vec::new();
    for part in [&call.get().path.reconstructed, &call.get().leaf].into_iter().flatten() {
        text.extend_from_slice(part.as_bytes()?);
    }
    let value = Datum::bytes(&text);
    {
        let mut call = call.set();
        call.recheck = false;
        call.value = Some(value.clone());
    }
    for key in keys.iter() {
        let Some(query) = &key.argument else { continue };
        let bytes = query.as_bytes()?;
        let args = [Some(value.clone()), Some(query.clone())];
        if key.strategy == by::PREFIX {
            // With the bytes of the query already gone down, it starts with them.
            let met = level >= bytes.len()
                || s.call(F_STARTS_WITH, collation, &args)?.map_or(Ok(false), |r| r.as_bool())?;
            if !met {
                return Ok(Some(false.into()));
            }
            continue;
        }
        let (strategy, order) = if collated(key.strategy) {
            let order = s.call(F_BTTEXTCMP, collation, &args)?.map_or(Ok(0), |r| r.as_i32())?;
            (key.strategy - by::COLLATED, order.cmp(&0))
        } else {
            (key.strategy, text.as_slice().cmp(bytes))
        };
        let met = match strategy {
            by::LESS => order.is_lt(),
            by::LESS_EQUAL => order.is_le(),
            by::EQUAL => order == Ordering::Equal,
            by::GREATER_EQUAL => order.is_ge(),
            by::GREATER => order.is_gt(),
            _ => return Err(unrecognized(key.strategy)),
        };
        if !met {
            return Ok(Some(false.into()));
        }
    }
    Ok(Some(true.into()))
}

/// Registers the functions.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("spg_text_config", config),
        ("spg_text_choose", choose),
        ("spg_text_picksplit", pick_split),
        ("spg_text_inner_consistent", inner_consistent),
        ("spg_text_leaf_consistent", leaf_consistent),
    ]);
}
