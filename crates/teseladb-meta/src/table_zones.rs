//! The zones of the tables (039, D-265): which zone the replicas of a table, of an index or of a partition go to. They are
//! Group 0 settings, so that one `SetSettings` entry changes them together with the checks of what it read:
//!
//! - `zone.rule.<database><relation>`: the rule, with the zone as its value. It names the relation and not its keys, so it
//!   goes on when the table is emptied, rewritten or renamed;
//! - `zone.span.<first key>` ([`ZoneSpan`]): the keys that the rules stand for now, without two that share a key. The
//!   nodes work them out again from the catalogs when the storage of a table or its partitions change.
//!
//! A node is in the zone that its tag [`ZONE_TAG`] says (`--tags zone=eu`).

use std::collections::{BTreeMap, BTreeSet};

use teseladb_types::{DecodeError, Decoder, Encoder, NodeId};

use crate::balancer::{FACTOR_SETTING, factor, target};
use crate::command::SettingChange;

/// The tag of a node with its zone.
pub const ZONE_TAG: &str = "zone";
/// Prefix of the rule of a relation.
pub const RULE_PREFIX: &[u8] = b"zone.rule.";
/// Prefix of the keys that go to a zone.
pub const SPAN_PREFIX: &[u8] = b"zone.span.";

type Settings = BTreeMap<Vec<u8>, Vec<u8>>;

/// A relation of a database.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ruled {
    /// The database.
    pub database: u32,
    /// The table, the index or the partition.
    pub relation: u32,
}

impl Ruled {
    /// The key of its rule.
    pub fn key(self) -> Vec<u8> {
        [RULE_PREFIX, &self.database.to_be_bytes(), &self.relation.to_be_bytes()].concat()
    }

    fn of(key: &[u8]) -> Option<Ruled> {
        let (database, relation) = key.strip_prefix(RULE_PREFIX)?.split_at_checked(4)?;
        let word = |b: &[u8]| b.try_into().ok().map(u32::from_be_bytes);
        Some(Ruled { database: word(database)?, relation: word(relation)? })
    }
}

/// Keys whose replicas go to a zone.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ZoneSpan {
    /// The first key.
    pub start: Vec<u8>,
    /// The first key out.
    pub end: Vec<u8>,
    /// The zone.
    pub zone: String,
}

impl ZoneSpan {
    fn key(&self) -> Vec<u8> {
        [SPAN_PREFIX, &self.start].concat()
    }

    fn value(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        e.bytes(&self.end).str(&self.zone);
        e.finish()
    }

    fn decode(start: &[u8], value: &[u8]) -> Result<ZoneSpan, DecodeError> {
        let mut d = Decoder::new(value);
        let (end, zone) = (d.bytes()?.to_vec(), d.str()?.to_owned());
        d.finish()?;
        Ok(ZoneSpan { start: start.to_vec(), end, zone })
    }
}

fn under<'a>(
    settings: &'a Settings,
    prefix: &'static [u8],
) -> impl Iterator<Item = (&'a Vec<u8>, &'a Vec<u8>)> {
    settings.range(prefix.to_vec()..).take_while(move |(key, _)| key.starts_with(prefix))
}

/// The rules, by relation. What does not read as one is left out.
pub fn rules(settings: &Settings) -> BTreeMap<Ruled, String> {
    let read = |(key, zone): (&Vec<u8>, &Vec<u8>)| {
        Some((Ruled::of(key)?, String::from_utf8(zone.clone()).ok()?))
    };
    under(settings, RULE_PREFIX).filter_map(read).collect()
}

/// The keys that go to a zone, in order.
pub fn spans(settings: &Settings) -> Vec<ZoneSpan> {
    let read = |(key, value): (&Vec<u8>, &Vec<u8>)| {
        ZoneSpan::decode(&key[SPAN_PREFIX.len()..], value).ok()
    };
    under(settings, SPAN_PREFIX).filter_map(read).collect()
}

/// The change that leaves `value` in a setting; `None` when it has it.
fn change(settings: &Settings, key: Vec<u8>, value: Option<Vec<u8>>) -> Option<SettingChange> {
    let expect = settings.get(&key).cloned();
    (expect != value).then_some(SettingChange { key, expect, value })
}

/// The change that gives a relation the rule of a zone, or that leaves it without one; `None` when there is nothing to
/// change.
pub fn rule_change(settings: &Settings, of: Ruled, zone: Option<&str>) -> Option<SettingChange> {
    change(settings, of.key(), zone.map(|z| z.as_bytes().to_vec()))
}

/// The changes that leave these spans as the only ones.
pub fn span_changes(settings: &Settings, wanted: &[ZoneSpan]) -> Vec<SettingChange> {
    let kept: BTreeSet<Vec<u8>> = wanted.iter().map(ZoneSpan::key).collect();
    let gone = under(settings, SPAN_PREFIX).filter(|(key, _)| !kept.contains(*key));
    let gone = gone.filter_map(|(key, _)| change(settings, key.clone(), None));
    let new = wanted.iter().filter_map(|span| change(settings, span.key(), Some(span.value())));
    gone.chain(new).collect()
}

/// Puts spans in order without two that share a key: where a table and one of its indexes ask for different zones, the
/// keys of the index go to its own. `inner` is the spans of the indexes with a rule, `outer` those of the tables. The spans
/// of a list do not share keys among them. Two that touch and go to the same zone become one.
pub fn flat(mut outer: Vec<ZoneSpan>, mut inner: Vec<ZoneSpan>) -> Vec<ZoneSpan> {
    outer.sort();
    inner.sort();
    let mut all = inner.clone();
    for span in outer {
        let mut from = span.start.clone();
        let first = inner.partition_point(|i| i.end <= span.start);
        for hole in inner[first..].iter().take_while(|i| i.start < span.end) {
            if from < hole.start {
                all.push(ZoneSpan { start: from, end: hole.start.clone(), ..span.clone() });
            }
            from = hole.end.clone();
        }
        if from < span.end {
            all.push(ZoneSpan { start: from, ..span });
        }
    }
    all.sort();
    let mut joined: Vec<ZoneSpan> = Vec::with_capacity(all.len());
    for span in all {
        match joined.last_mut() {
            Some(last) if last.end == span.start && last.zone == span.zone => last.end = span.end,
            _ => joined.push(span),
        }
    }
    joined
}

/// How many nodes a zone has for the replicas of a range, and how many the cluster asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Room {
    /// The nodes of the zone.
    pub has: usize,
    /// The replicas of a range.
    pub wants: usize,
}

impl Room {
    /// Whether every replica fits in the zone.
    pub fn is_enough(self) -> bool {
        self.has >= self.wants
    }
}

/// The room of a zone among `nodes`, those that are in use and vote, with their tags.
pub fn room<'a>(
    settings: &Settings,
    nodes: impl Iterator<Item = &'a [(String, String)]>,
    zone: &str,
) -> Room {
    let (mut all, mut has) = (0, 0);
    for tags in nodes {
        all += 1;
        has += usize::from(zone_of(tags) == Some(zone));
    }
    Room { has, wants: target(factor(settings.get(FACTOR_SETTING).map(Vec::as_slice)), all) }
}

/// The zone that the tags of a node say.
pub fn zone_of(tags: &[(String, String)]) -> Option<&str> {
    tags.iter().find(|(name, _)| name == ZONE_TAG).map(|(_, zone)| zone.as_str())
}

/// The nodes of each zone.
pub fn nodes_by_zone<'a>(
    nodes: impl Iterator<Item = (NodeId, &'a [(String, String)])>,
) -> BTreeMap<String, BTreeSet<NodeId>> {
    let mut zones: BTreeMap<String, BTreeSet<NodeId>> = BTreeMap::new();
    for (node, tags) in nodes {
        if let Some(zone) = zone_of(tags) {
            zones.entry(zone.to_owned()).or_default().insert(node);
        }
    }
    zones
}
