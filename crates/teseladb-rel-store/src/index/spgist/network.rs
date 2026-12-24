//! Translated from utils/adt/network_spgist.c of the reference (see NOTICE): the network addresses by the bits they
//! share. The prefix of a tuple is a network. Its four nodes have what is in it, by the next bit of the address and by
//! whether the mask is longer than that of the network; a tuple without a prefix has a node for each version.

use teseladb_rel_core::ids::pg_type::{CIDROID, VOIDOID};
use teseladb_rel_core::index_support::{
    SpgAction, SpgChoose, SpgConfig, SpgInnerConsistent, SpgLeafConsistent, SpgPickSplit, SpgVisit,
    context,
};
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult};
use teseladb_rel_types::inet::Inet;
use teseladb_rel_types::support::Arg;

use crate::index::network::{meets, order, strategy as by};
use crate::key::corrupted;

type Result = SqlResult<Option<Datum>>;

/// The nodes of the values with the mask of the prefix.
const SHORT: u8 = 0b0011;
/// Those of the values with a longer one.
const LONG: u8 = 0b1100;
/// Those of the values whose next bit is 0.
const LOW: u8 = 0b0101;
/// Those of the values whose next bit is 1.
const HIGH: u8 = 0b1010;

fn config(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgConfig>(c)?;
    let mut call = call.set();
    (call.prefix, call.label, call.can_return_data) = (CIDROID, VOIDOID, true);
    Ok(None)
}

/// The bit of an address after some of them.
fn next_bit(value: &Inet, bits: u8) -> bool {
    let at = usize::from(bits);
    value.address.get(at / 8).is_some_and(|byte| byte & (0x80 >> (at % 8)) != 0)
}

/// `inet_spg_node_number`.
fn node(value: &Inet, common: u8) -> usize {
    let high = common < value.max_bits() && next_bit(value, common);
    usize::from(high) | usize::from(common < value.bits) << 1
}

/// The network of the first bits of an address.
fn network(value: &Inet, bits: u8) -> Datum {
    Inet { bits, ..*value }.network().into()
}

fn choose(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgChoose>(c)?;
    let mut call = call.set();
    let value = Inet::read(&call.datum)?;
    let go = |node: usize| SpgAction::Match { node, level_add: 0, rest: value.into() };
    let Some(prefix) = &call.inner.prefix else {
        call.action = Some(go(value.is_v6.into()));
        return Ok(None);
    };
    let prefix = Inet::read(prefix)?;
    let action = if value.is_v6 != prefix.is_v6 {
        SpgAction::Split {
            prefix: None,
            labels: vec![None; 2],
            child: prefix.is_v6.into(),
            postfix: Some(prefix.into()),
        }
    } else if !prefix.contains(&value) {
        let common = prefix.common_bits(&value, prefix.bits.min(value.bits));
        SpgAction::Split {
            prefix: Some(network(&value, common)),
            labels: vec![None; 4],
            child: node(&prefix, common),
            postfix: Some(prefix.into()),
        }
    } else {
        go(node(&value, prefix.bits))
    };
    call.action = Some(action);
    Ok(None)
}

fn pick_split(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgPickSplit>(c)?;
    let mut call = call.set();
    let values = call.datums.iter().map(Inet::read).collect::<SqlResult<Vec<_>>>()?;
    let first = values.first().ok_or_else(|| corrupted("a tree of an index"))?;
    if values.iter().any(|v| v.is_v6 != first.is_v6) {
        (call.prefix, call.nodes) = (None, 2);
        call.map = values.iter().map(|v| v.is_v6.into()).collect();
    } else {
        let shared = |bits: u8, v: &Inet| first.common_bits(v, bits.min(v.bits));
        let common = values.iter().fold(first.bits, shared);
        (call.prefix, call.nodes) = (Some(network(first, common)), 4);
        call.map = values.iter().map(|v| node(v, common)).collect();
    }
    call.leaves = call.datums.clone();
    Ok(None)
}

fn argument(key: &ScanKey) -> SqlResult<Inet> {
    let value = key.argument.as_ref();
    Inet::read(value.ok_or_else(|| SqlError::internal("a condition without a value"))?)
}

/// The nodes, of the two of the versions, that can meet the conditions.
fn versions(keys: &[ScanKey]) -> SqlResult<u8> {
    let mut which = 0b11;
    for key in keys {
        let of = if argument(key)?.is_v6 { 0b10 } else { 0b01 };
        which &= match key.strategy {
            by::LESS | by::LESS_EQUAL => of | 0b01,
            by::GREATER | by::GREATER_EQUAL => of | 0b10,
            by::NOT_EQUAL => 0b11,
            _ => of,
        };
    }
    Ok(which)
}

/// `inet_spg_consistent_bitmap`: which of the four nodes under a prefix can meet the conditions, a bit for each one. A
/// leaf is a prefix with the first node only.
fn consistent(prefix: &Inet, keys: &[ScanKey], leaf: bool) -> SqlResult<u8> {
    let mut which = if leaf { 0b0001 } else { 0b1111 };
    for key in keys {
        which &= consistent_with(prefix, key.strategy, &argument(key)?, leaf)?;
        if which == 0 {
            break;
        }
    }
    Ok(which)
}

fn consistent_with(prefix: &Inet, strategy: u16, query: &Inet, leaf: bool) -> SqlResult<u8> {
    let compares = (by::EQUAL..=by::GREATER_EQUAL).contains(&strategy);
    let some = |met: bool| if met { 0b1111 } else { 0 };
    if prefix.is_v6 != query.is_v6 {
        let order = prefix.is_v6.cmp(&query.is_v6);
        return Ok(some(compares && meets(strategy, order)?));
    }
    let masks = prefix.bits.cmp(&query.bits);
    let mut which = match strategy {
        by::SUB if masks.is_le() => LONG,
        by::SUB_EQUAL if masks.is_lt() => LONG,
        by::SUPER if masks.is_ge() => 0,
        by::SUPER if prefix.bits + 1 == query.bits => SHORT,
        by::SUPER_EQUAL | by::EQUAL if masks.is_gt() => 0,
        by::SUPER_EQUAL | by::EQUAL if masks.is_eq() => SHORT,
        by::EQUAL => LONG,
        _ => 0b1111,
    };
    let shared = order(prefix, query, prefix.bits.min(query.bits));
    if shared.is_ne() {
        return Ok(which & some(compares && meets(strategy, shared)?));
    }
    // The nodes whose next bit is on the side of the condition.
    let side = |next: bool| match strategy {
        by::LESS | by::LESS_EQUAL if next => 0b1111,
        by::GREATER | by::GREATER_EQUAL if !next => 0b1111,
        by::NOT_EQUAL => 0b1111,
        _ if next => HIGH,
        _ => LOW,
    };
    if masks.is_lt() {
        which &= SHORT | side(next_bit(query, prefix.bits));
    }
    if !compares {
        return Ok(which);
    }
    which &= match strategy {
        by::LESS | by::LESS_EQUAL if masks.is_eq() => SHORT,
        by::LESS | by::LESS_EQUAL if masks.is_gt() => 0,
        by::GREATER | by::GREATER_EQUAL if masks.is_lt() => LONG,
        _ => 0b1111,
    };
    if masks.is_ne() {
        return Ok(which);
    }
    if !leaf && prefix.bits < query.max_bits() {
        which &= LONG | side(next_bit(query, prefix.bits));
    }
    if leaf {
        which &= some(meets(strategy, prefix.address.cmp(&query.address))?);
    }
    Ok(which)
}

fn inner_consistent(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgInnerConsistent>(c)?;
    let mut call = call.set();
    let which = match &call.inner.prefix {
        None => versions(&call.keys)?,
        Some(_) if call.inner.all_the_same => u8::MAX,
        Some(prefix) => consistent(&Inet::read(prefix)?, &call.keys, false)?,
    };
    let all = call.inner.all_the_same;
    let nodes = (0..call.inner.labels.len()).filter(|n| all || which & (1 << n) != 0);
    call.visit = nodes.map(|node| SpgVisit { node, ..SpgVisit::default() }).collect();
    Ok(None)
}

fn leaf_consistent(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgLeafConsistent>(c)?;
    let mut call = call.set();
    let leaf = call.leaf.clone().ok_or_else(|| corrupted("a tree of an index"))?;
    let met = consistent(&Inet::read(&leaf)?, &call.keys, true)? != 0;
    (call.recheck, call.value) = (false, Some(leaf));
    Ok(Some(met.into()))
}

/// Registers the functions.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("inet_spg_config", config),
        ("inet_spg_choose", choose),
        ("inet_spg_picksplit", pick_split),
        ("inet_spg_inner_consistent", inner_consistent),
        ("inet_spg_leaf_consistent", leaf_consistent),
    ]);
}
