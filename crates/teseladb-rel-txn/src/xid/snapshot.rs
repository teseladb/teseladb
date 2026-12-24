//! Translated from src/backend/utils/adt/xid8funcs.c of the reference (see NOTICE).
//!
//! The type `pg_snapshot`: which transactions are seen, by number.

use teseladb_rel_core::error::{SqlError, SqlResult};
use teseladb_rel_core::states;

/// The numbers a snapshot takes at most: those that fit in the largest value of the reference.
const MAX_XIP: usize = (0x3fff_ffff - 24) / 8;
/// The bytes of a number.
const NUMBER: usize = 8;

/// Which transactions are seen: those below `xmin` ended, those from `xmax` on had not begun, and those in `xip` were
/// running.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PgSnapshot {
    /// The first that was running.
    pub xmin: u64,
    /// The first that had not begun.
    pub xmax: u64,
    /// Those that were running, in order and once each.
    pub xip: Vec<u64>,
}

/// Reads a number as `strtoull` in base 10 does: spaces, a sign and digits. Without digits it is 0 and nothing is read.
fn number(text: &[u8]) -> (u64, &[u8]) {
    let blank = |b: &u8| matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r');
    let start = text.iter().position(|b| !blank(b)).unwrap_or(text.len());
    let (negative, digits) = match &text[start..] {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        rest => (false, rest),
    };
    let n = digits.iter().take_while(|b| b.is_ascii_digit()).count();
    if n == 0 {
        return (0, text);
    }
    let value = digits[..n]
        .iter()
        .try_fold(0u64, |v, b| v.checked_mul(10)?.checked_add(u64::from(b - b'0')));
    let value = match value {
        Some(v) if negative => v.wrapping_neg(),
        Some(v) => v,
        None => u64::MAX,
    };
    (value, &digits[n..])
}

/// Whether two numbers are the limits of a snapshot. One is valid by its low half, which is what the reference looks at.
fn sane(xmin: u64, xmax: u64) -> bool {
    xmin as u32 != 0 && xmax as u32 != 0 && xmin <= xmax
}

impl PgSnapshot {
    /// Reads `xmin:xmax:xip,…`; `None` when it is not one.
    fn read(text: &str) -> Option<PgSnapshot> {
        let (xmin, rest) = number(text.as_bytes());
        let (xmax, rest) = number(rest.strip_prefix(b":")?);
        let mut rest = rest.strip_prefix(b":")?;
        if !sane(xmin, xmax) {
            return None;
        }
        let mut snapshot = PgSnapshot { xmin, xmax, xip: Vec::new() };
        let mut last = 0;
        while !rest.is_empty() {
            let (value, after) = number(rest);
            if value < xmin || value >= xmax || value < last {
                return None;
            }
            if value != last {
                snapshot.xip.push(value);
            }
            last = value;
            rest = match after {
                [b',', after @ ..] => after,
                [] => after,
                _ => return None,
            };
        }
        Some(snapshot)
    }

    /// The snapshot a text says.
    ///
    /// # Errors
    ///
    /// The text is not of one.
    pub fn parse(text: &str) -> SqlResult<PgSnapshot> {
        PgSnapshot::read(text).ok_or_else(|| {
            SqlError::new(
                states::INVALID_TEXT_REPRESENTATION,
                format!("invalid input syntax for type pg_snapshot: \"{text}\""),
            )
        })
    }

    /// Whether what a transaction did is seen.
    pub fn sees(&self, xid: u64) -> bool {
        xid < self.xmin || (xid < self.xmax && self.xip.binary_search(&xid).is_err())
    }

    /// The bytes of the value, which are also those that travel: how many numbers, `xmin`, `xmax` and the numbers.
    pub fn encode(&self) -> Vec<u8> {
        let count = u32::try_from(self.xip.len()).unwrap_or(u32::MAX).to_be_bytes();
        let numbers = [self.xmin, self.xmax].into_iter().chain(self.xip.iter().copied());
        count.into_iter().chain(numbers.flat_map(u64::to_be_bytes)).collect()
    }

    /// The snapshot some bytes have.
    ///
    /// # Errors
    ///
    /// They are not of one.
    pub fn decode(bytes: &[u8]) -> SqlResult<PgSnapshot> {
        let short =
            || SqlError::new(states::PROTOCOL_VIOLATION, "insufficient data left in message");
        let bad = || {
            SqlError::new(
                states::INVALID_BINARY_REPRESENTATION,
                "invalid external pg_snapshot data",
            )
        };
        let (count, rest) = bytes.split_first_chunk().ok_or_else(short)?;
        let count = usize::try_from(i32::from_be_bytes(*count)).map_err(|_| bad())?;
        if count > MAX_XIP {
            return Err(bad());
        }
        let mut numbers =
            rest.chunks(NUMBER).map(|c| c.try_into().map(u64::from_be_bytes).map_err(|_| short()));
        let mut next = || numbers.next().unwrap_or_else(|| Err(short()));
        let (xmin, xmax) = (next()?, next()?);
        if !sane(xmin, xmax) {
            return Err(bad());
        }
        let mut snapshot = PgSnapshot { xmin, xmax, xip: Vec::new() };
        let mut last = 0;
        for _ in 0..count {
            let value = next()?;
            if value < last || value < xmin || xmax < value {
                return Err(bad());
            }
            if value != last {
                snapshot.xip.push(value);
            }
            last = value;
        }
        if numbers.next().is_some() {
            return Err(SqlError::new(states::PROTOCOL_VIOLATION, "invalid message format"));
        }
        Ok(snapshot)
    }
}

impl std::fmt::Display for PgSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}:", self.xmin, self.xmax)?;
        for (i, xid) in self.xip.iter().enumerate() {
            write!(f, "{}{xid}", if i > 0 { "," } else { "" })?;
        }
        Ok(())
    }
}
