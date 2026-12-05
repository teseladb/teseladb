//! Extended grapheme clusters of UAX #29 (Unicode 17.0.0), the unit the precompiled normalizer maps as a whole.
//!
//! The rules are those of the annex, read forward from a boundary: every context a rule looks back at (the jamo
//! before, the run of regional indicators, the pictograph before a ZWJ, the conjunct before a consonant) lies in the
//! cluster being read, so a few flags carry it and nothing is allocated.

use super::tables::{
    GCB_CONTROL, GCB_CR, GCB_EXTEND, GCB_L, GCB_LF, GCB_LV, GCB_LVT, GCB_PREPEND,
    GCB_REGIONALINDICATOR, GCB_SPACINGMARK, GCB_T, GCB_V, GCB_ZWJ, GRAPHEME_PICTOGRAPHIC,
    INCB_CONSONANT, INCB_EXTEND, INCB_LINKER, INCB_SHIFT,
};
use super::unicode::grapheme_record;

/// Mask of the Grapheme_Cluster_Break code in a record.
const GCB_MASK: u8 = 0x0F;
/// Mask of the Indic_Conjunct_Break code once shifted.
const INCB_MASK: u8 = 0x03;

/// What the rules need to know of the cluster read so far.
#[derive(Debug, Clone, Copy)]
struct Context {
    /// Grapheme_Cluster_Break of the last character.
    previous: u8,
    /// Regional indicators that end the cluster so far, one after another.
    regional_run: usize,
    /// The cluster ends in an Extended_Pictographic followed by Extend only (GB11).
    pictograph: bool,
    /// The cluster ends in such a pictograph and a ZWJ (GB11).
    pictograph_zwj: bool,
    /// The cluster ends in an InCB=Consonant followed by InCB=Extend or InCB=Linker only (GB9c).
    consonant: bool,
    /// Among those, at least one InCB=Linker (GB9c).
    linked: bool,
}

fn gcb(record: u8) -> u8 {
    record & GCB_MASK
}

fn incb(record: u8) -> u8 {
    (record >> INCB_SHIFT) & INCB_MASK
}

impl Context {
    fn start(record: u8) -> Self {
        let empty = Self {
            previous: 0,
            regional_run: 0,
            pictograph: false,
            pictograph_zwj: false,
            consonant: false,
            linked: false,
        };
        empty.after(record)
    }

    /// Whether there is a boundary between the cluster so far and a character of `record`.
    fn breaks_before(&self, record: u8) -> bool {
        let (prev, next) = (self.previous, gcb(record));
        let controls = [GCB_CONTROL, GCB_CR, GCB_LF];
        if prev == GCB_CR && next == GCB_LF {
            return false; // GB3
        }
        if controls.contains(&prev) || controls.contains(&next) {
            return true; // GB4, GB5
        }
        let hangul = match prev {
            p if p == GCB_L => [GCB_L, GCB_V, GCB_LV, GCB_LVT].contains(&next), // GB6
            p if p == GCB_LV || p == GCB_V => next == GCB_V || next == GCB_T,   // GB7
            p if p == GCB_LVT || p == GCB_T => next == GCB_T,                   // GB8
            _ => false,
        };
        if hangul
            || next == GCB_EXTEND
            || next == GCB_ZWJ
            || next == GCB_SPACINGMARK
            || prev == GCB_PREPEND
        {
            return false; // GB6 to GB9b
        }
        if incb(record) == INCB_CONSONANT && self.consonant && self.linked {
            return false; // GB9c
        }
        if record & GRAPHEME_PICTOGRAPHIC != 0 && self.pictograph_zwj {
            return false; // GB11
        }
        if prev == GCB_REGIONALINDICATOR
            && next == GCB_REGIONALINDICATOR
            && self.regional_run % 2 == 1
        {
            return false; // GB12, GB13
        }
        true // GB999
    }

    /// The context once a character of `record` joins the cluster.
    fn after(self, record: u8) -> Self {
        let code = gcb(record);
        let pictograph =
            record & GRAPHEME_PICTOGRAPHIC != 0 || (code == GCB_EXTEND && self.pictograph);
        let (consonant, linked) = match incb(record) {
            v if v == INCB_CONSONANT => (true, false),
            v if v == INCB_LINKER && self.consonant => (true, true),
            v if v == INCB_EXTEND && self.consonant => (true, self.linked),
            _ => (false, false),
        };
        Self {
            previous: code,
            regional_run: if code == GCB_REGIONALINDICATOR { self.regional_run + 1 } else { 0 },
            pictograph,
            pictograph_zwj: code == GCB_ZWJ && self.pictograph,
            consonant,
            linked,
        }
    }
}

/// A grapheme cluster read one character at a time, for a reader that cannot look at the whole text at once.
#[derive(Debug, Clone, Copy)]
pub struct Cluster(Context);

impl Cluster {
    /// The cluster that starts with `c`.
    pub fn start(c: char) -> Self {
        Self(Context::start(grapheme_record(c)))
    }

    /// Whether `c` starts a new cluster after this one.
    pub fn breaks_before(&self, c: char) -> bool {
        self.0.breaks_before(grapheme_record(c))
    }

    /// The cluster once `c`, which does not break it, joins it.
    pub fn after(self, c: char) -> Self {
        Self(self.0.after(grapheme_record(c)))
    }
}

/// The end of the grapheme cluster that starts at byte `start` of `text`, which must be a cluster boundary (the
/// start of the text or the end of the cluster before); `start` itself at the end of the text.
pub fn next_boundary(text: &str, start: usize) -> usize {
    let mut chars = text[start..].char_indices();
    let Some((_, first)) = chars.next() else {
        return start;
    };
    let mut context = Context::start(grapheme_record(first));
    for (offset, c) in chars {
        let record = grapheme_record(c);
        if context.breaks_before(record) {
            return start + offset;
        }
        context = context.after(record);
    }
    text.len()
}
