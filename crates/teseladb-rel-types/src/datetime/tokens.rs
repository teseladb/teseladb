//! The words of dates and intervals.

use super::abbreviations::MAX_TOKEN;
use super::field;

/// The part of a date or of an interval that a word names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    /// `us`.
    Microsecond,
    /// `ms`.
    Millisecond,
    /// `s`.
    Second,
    /// `m`, `min` or `mm`.
    Minute,
    /// `h`.
    Hour,
    /// `d`.
    Day,
    /// `w`.
    Week,
    /// `mon`.
    Month,
    /// `qtr`.
    Quarter,
    /// `y`.
    Year,
    /// `dec`.
    Decade,
    /// `c`.
    Century,
    /// `mil`.
    Millennium,
    /// `j`, a day counted from 4714 BC.
    Julian,
    /// `dow`.
    Weekday,
    /// `doy`.
    YearDay,
    /// `timezone`.
    Zone,
    /// `timezone_h`.
    ZoneHour,
    /// `timezone_m`.
    ZoneMinute,
    /// `isoyear`.
    IsoYear,
    /// `isodow`.
    IsoWeekday,
}

/// A word that is a whole value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Special {
    /// `now`.
    Now,
    /// `yesterday`.
    Yesterday,
    /// `today`.
    Today,
    /// `tomorrow`.
    Tomorrow,
    /// `allballs`, midnight in UTC.
    Zulu,
    /// `epoch`.
    Epoch,
    /// `infinity`.
    Late,
    /// `-infinity`.
    Early,
}

/// What a word means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    /// A whole value.
    Reserved(Special),
    /// A month.
    Month(i32),
    /// A day of the week.
    Weekday(i32),
    /// A part.
    Unit(Unit),
    /// `am` or, if it is true, `pm`.
    Meridian(bool),
    /// `ad` or, if it is true, `bc`.
    Era(bool),
    /// `at` and `on`.
    Ignored,
    /// `t`, before an hour.
    Time,
    /// `dst`, and its seconds.
    Dst(i32),
    /// `ago`.
    Ago,
}

impl Token {
    /// The bit of the kind of the word.
    pub fn mask(self) -> u32 {
        match self {
            Token::Reserved(_) => field::RESERVED,
            Token::Month(_) => field::MONTH,
            Token::Weekday(_) => field::WEEKDAY,
            Token::Meridian(_) => field::MERIDIAN,
            Token::Era(_) => field::ERA,
            Token::Dst(_) => field::DST_WORD | field::DST_ZONE,
            Token::Unit(_) | Token::Ignored | Token::Time | Token::Ago => 0,
        }
    }
}

/// The words of dates, in order.
const DATES: &[(&str, Token)] = &[
    ("+infinity", Token::Reserved(Special::Late)),
    ("-infinity", Token::Reserved(Special::Early)),
    ("ad", Token::Era(false)),
    ("allballs", Token::Reserved(Special::Zulu)),
    ("am", Token::Meridian(false)),
    ("apr", Token::Month(4)),
    ("april", Token::Month(4)),
    ("at", Token::Ignored),
    ("aug", Token::Month(8)),
    ("august", Token::Month(8)),
    ("bc", Token::Era(true)),
    ("d", Token::Unit(Unit::Day)),
    ("dec", Token::Month(12)),
    ("december", Token::Month(12)),
    ("dow", Token::Unit(Unit::Weekday)),
    ("doy", Token::Unit(Unit::YearDay)),
    ("dst", Token::Dst(3600)),
    ("epoch", Token::Reserved(Special::Epoch)),
    ("feb", Token::Month(2)),
    ("february", Token::Month(2)),
    ("fri", Token::Weekday(5)),
    ("friday", Token::Weekday(5)),
    ("h", Token::Unit(Unit::Hour)),
    ("infinity", Token::Reserved(Special::Late)),
    ("isodow", Token::Unit(Unit::IsoWeekday)),
    ("isoyear", Token::Unit(Unit::IsoYear)),
    ("j", Token::Unit(Unit::Julian)),
    ("jan", Token::Month(1)),
    ("january", Token::Month(1)),
    ("jd", Token::Unit(Unit::Julian)),
    ("jul", Token::Month(7)),
    ("julian", Token::Unit(Unit::Julian)),
    ("july", Token::Month(7)),
    ("jun", Token::Month(6)),
    ("june", Token::Month(6)),
    ("m", Token::Unit(Unit::Month)),
    ("mar", Token::Month(3)),
    ("march", Token::Month(3)),
    ("may", Token::Month(5)),
    ("mm", Token::Unit(Unit::Minute)),
    ("mon", Token::Weekday(1)),
    ("monday", Token::Weekday(1)),
    ("nov", Token::Month(11)),
    ("november", Token::Month(11)),
    ("now", Token::Reserved(Special::Now)),
    ("oct", Token::Month(10)),
    ("october", Token::Month(10)),
    ("on", Token::Ignored),
    ("pm", Token::Meridian(true)),
    ("s", Token::Unit(Unit::Second)),
    ("sat", Token::Weekday(6)),
    ("saturday", Token::Weekday(6)),
    ("sep", Token::Month(9)),
    ("sept", Token::Month(9)),
    ("september", Token::Month(9)),
    ("sun", Token::Weekday(0)),
    ("sunday", Token::Weekday(0)),
    ("t", Token::Time),
    ("thu", Token::Weekday(4)),
    ("thur", Token::Weekday(4)),
    ("thurs", Token::Weekday(4)),
    ("thursday", Token::Weekday(4)),
    ("today", Token::Reserved(Special::Today)),
    ("tomorrow", Token::Reserved(Special::Tomorrow)),
    ("tue", Token::Weekday(2)),
    ("tues", Token::Weekday(2)),
    ("tuesday", Token::Weekday(2)),
    ("wed", Token::Weekday(3)),
    ("wednesday", Token::Weekday(3)),
    ("weds", Token::Weekday(3)),
    ("y", Token::Unit(Unit::Year)),
    ("yesterday", Token::Reserved(Special::Yesterday)),
];

/// The words of intervals, in order.
const INTERVALS: &[(&str, Token)] = &[
    ("@", Token::Ignored),
    ("ago", Token::Ago),
    ("c", Token::Unit(Unit::Century)),
    ("cent", Token::Unit(Unit::Century)),
    ("centuries", Token::Unit(Unit::Century)),
    ("century", Token::Unit(Unit::Century)),
    ("d", Token::Unit(Unit::Day)),
    ("day", Token::Unit(Unit::Day)),
    ("days", Token::Unit(Unit::Day)),
    ("dec", Token::Unit(Unit::Decade)),
    ("decade", Token::Unit(Unit::Decade)),
    ("decades", Token::Unit(Unit::Decade)),
    ("decs", Token::Unit(Unit::Decade)),
    ("h", Token::Unit(Unit::Hour)),
    ("hour", Token::Unit(Unit::Hour)),
    ("hours", Token::Unit(Unit::Hour)),
    ("hr", Token::Unit(Unit::Hour)),
    ("hrs", Token::Unit(Unit::Hour)),
    ("m", Token::Unit(Unit::Minute)),
    ("microsecon", Token::Unit(Unit::Microsecond)),
    ("mil", Token::Unit(Unit::Millennium)),
    ("millennia", Token::Unit(Unit::Millennium)),
    ("millennium", Token::Unit(Unit::Millennium)),
    ("millisecon", Token::Unit(Unit::Millisecond)),
    ("mils", Token::Unit(Unit::Millennium)),
    ("min", Token::Unit(Unit::Minute)),
    ("mins", Token::Unit(Unit::Minute)),
    ("minute", Token::Unit(Unit::Minute)),
    ("minutes", Token::Unit(Unit::Minute)),
    ("mon", Token::Unit(Unit::Month)),
    ("mons", Token::Unit(Unit::Month)),
    ("month", Token::Unit(Unit::Month)),
    ("months", Token::Unit(Unit::Month)),
    ("ms", Token::Unit(Unit::Millisecond)),
    ("msec", Token::Unit(Unit::Millisecond)),
    ("msecond", Token::Unit(Unit::Millisecond)),
    ("mseconds", Token::Unit(Unit::Millisecond)),
    ("msecs", Token::Unit(Unit::Millisecond)),
    ("qtr", Token::Unit(Unit::Quarter)),
    ("quarter", Token::Unit(Unit::Quarter)),
    ("s", Token::Unit(Unit::Second)),
    ("sec", Token::Unit(Unit::Second)),
    ("second", Token::Unit(Unit::Second)),
    ("seconds", Token::Unit(Unit::Second)),
    ("secs", Token::Unit(Unit::Second)),
    ("timezone", Token::Unit(Unit::Zone)),
    ("timezone_h", Token::Unit(Unit::ZoneHour)),
    ("timezone_m", Token::Unit(Unit::ZoneMinute)),
    ("us", Token::Unit(Unit::Microsecond)),
    ("usec", Token::Unit(Unit::Microsecond)),
    ("usecond", Token::Unit(Unit::Microsecond)),
    ("useconds", Token::Unit(Unit::Microsecond)),
    ("usecs", Token::Unit(Unit::Microsecond)),
    ("w", Token::Unit(Unit::Week)),
    ("week", Token::Unit(Unit::Week)),
    ("weeks", Token::Unit(Unit::Week)),
    ("y", Token::Unit(Unit::Year)),
    ("year", Token::Unit(Unit::Year)),
    ("years", Token::Unit(Unit::Year)),
    ("yr", Token::Unit(Unit::Year)),
    ("yrs", Token::Unit(Unit::Year)),
];

fn find(table: &[(&str, Token)], word: &str) -> Option<Token> {
    let word = &word.as_bytes()[..word.len().min(MAX_TOKEN)];
    let at = table.binary_search_by(|e| e.0.as_bytes().cmp(word)).ok()?;
    Some(table[at].1)
}

/// What a word means in a date.
pub fn date_token(word: &str) -> Option<Token> {
    find(DATES, word)
}

/// What a word means in an interval.
pub fn interval_token(word: &str) -> Option<Token> {
    find(INTERVALS, word)
}

/// What the name of a part means, as the functions that take one look for it.
pub fn unit_token(word: &str) -> Option<Token> {
    interval_token(word).or_else(|| date_token(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_are_in_order_and_no_longer_than_what_is_compared() {
        for table in [DATES, INTERVALS] {
            assert!(table.windows(2).all(|two| two[0].0 < two[1].0));
            assert!(table.iter().all(|e| e.0.len() <= MAX_TOKEN));
        }
    }
}
