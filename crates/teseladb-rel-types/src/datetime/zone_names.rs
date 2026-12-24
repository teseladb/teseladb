//! The names, the abbreviations and the distances that say a zone.

use std::rc::Rc;

use teseladb_rel_core::{Session, SqlError, SqlResult, states};

use super::abbreviations::{MAX_TOKEN, Meaning};
use super::fields::{Read, small_number};
use super::{Fault, Settings, Tz, fixed_zone, named_zone, settings};

/// The farthest a zone can be from UTC, in hours.
const MAX_DISPLACEMENT: i32 = 15;

/// What an abbreviation of a zone means.
pub(super) enum Zone {
    /// Seconds east of UTC, and whether it is daylight saving time.
    Fixed(i32, bool),
    /// It depends on the moment.
    Dynamic(Rc<Tz>),
}

/// The seconds west of UTC of `+hh`, `+hhmm`, `+hh:mm` or `+hh:mm:ss`.
pub fn displacement(text: &str) -> Read<i32> {
    let is_negative = text.starts_with('-');
    let digits = text.strip_prefix(['+', '-']).ok_or(Fault::Format)?;
    let (mut hours, mut rest) = small_number(digits, Fault::Displacement)?;
    let (mut minutes, mut seconds) = (0, 0);
    if let Some(more) = rest.strip_prefix(':') {
        (minutes, rest) = small_number(more, Fault::Displacement)?;
        if let Some(more) = rest.strip_prefix(':') {
            (seconds, rest) = small_number(more, Fault::Displacement)?;
        }
    } else if rest.is_empty() && text.len() > 3 {
        (hours, minutes) = (hours / 100, hours % 100);
    }
    let is_good = (0..=MAX_DISPLACEMENT).contains(&hours)
        && (0..60).contains(&minutes)
        && (0..60).contains(&seconds);
    if !is_good {
        return Err(Fault::Displacement);
    }
    if !rest.is_empty() {
        return Err(Fault::Format);
    }
    let distance = (hours * 60 + minutes) * 60 + seconds;
    Ok(if is_negative { distance } else { -distance })
}

/// What a word in lower case is as an abbreviation: first of the zone of the session, then of the set.
pub(super) fn zone_abbreviation(s: &mut Session, set: &Settings, word: &str) -> Read<Option<Zone>> {
    match set.zone.known(&word.to_ascii_uppercase()) {
        Some(Some((east, is_dst))) => return Ok(Some(Zone::Fixed(east, is_dst))),
        Some(None) => return Ok(Some(Zone::Dynamic(set.zone.clone()))),
        None => {}
    }
    match set.abbreviations.get(word) {
        Some(Meaning::Fixed(east, is_dst)) => Ok(Some(Zone::Fixed(east, is_dst))),
        Some(Meaning::In(name)) => match named_zone(s, name) {
            Some(zone) => Ok(Some(Zone::Dynamic(zone))),
            None => Err(Fault::Abbreviation(name.into(), word.into())),
        },
        None => Ok(None),
    }
}

/// What the name of a zone is.
#[derive(Debug)]
pub enum ZoneName {
    /// An abbreviation that is always some seconds east of UTC.
    Fixed(i32),
    /// An abbreviation whose meaning changes in this zone.
    Dynamic(Rc<Tz>),
    /// A zone.
    Zone(Rc<Tz>),
}

/// What the name of a zone is, which can be an abbreviation.
pub fn decode_zone_name(s: &mut Session, name: &str) -> SqlResult<ZoneName> {
    let set = settings(s)?;
    let word = super::parts::unit_name(name);
    match zone_abbreviation(s, &set, &word).map_err(|f| f.error("", ""))? {
        Some(Zone::Fixed(east, _)) => return Ok(ZoneName::Fixed(east)),
        Some(Zone::Dynamic(zone)) => return Ok(ZoneName::Dynamic(zone)),
        None => {}
    }
    match named_zone(s, name) {
        Some(zone) => Ok(ZoneName::Zone(zone)),
        None => Err(Fault::Zone(name.into()).error("", "")),
    }
}

/// The zone with a name, which can be an abbreviation.
pub fn zone_of_name(s: &mut Session, name: &str) -> SqlResult<Rc<Tz>> {
    match decode_zone_name(s, name)? {
        ZoneName::Fixed(east) => fixed_zone(s, -east).ok_or_else(|| {
            SqlError::new(states::INVALID_PARAMETER_VALUE, "a time zone is too far from UTC")
        }),
        ZoneName::Dynamic(zone) | ZoneName::Zone(zone) => Ok(zone),
    }
}

/// The longest abbreviation at the start of a text: its length and what it is.
pub fn decode_abbreviation_prefix(
    s: &mut Session,
    text: &str,
) -> SqlResult<Option<(usize, ZoneName)>> {
    let set = settings(s)?;
    let letters = text.bytes().take(MAX_TOKEN).take_while(u8::is_ascii_alphabetic).count();
    let word = text[..letters].to_ascii_lowercase();
    for length in (1..=letters).rev() {
        match zone_abbreviation(s, &set, &word[..length]) {
            Ok(Some(Zone::Fixed(east, _))) => return Ok(Some((length, ZoneName::Fixed(east)))),
            Ok(Some(Zone::Dynamic(zone))) => return Ok(Some((length, ZoneName::Dynamic(zone)))),
            Ok(None) | Err(_) => {}
        }
    }
    Ok(None)
}
