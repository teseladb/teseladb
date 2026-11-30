//! The dates and times of the columns (025 research R17).
//!
//! The code brought with the columns converts the values of a date, a time or a timestamp column through a date
//! library, and returns its types. These are those types, under the names that code calls them by, over the node's
//! own calendar (`teseladb_tz::civil`) and zones. Only the operations that code calls are here.
//!
//! A date goes from the year -262143 to the year 262142, the bounds of the original, so a value out of them is
//! absent here as it is there. An instant has the resolution of a nanosecond.

mod clock;
mod date;
mod datetime;
mod delta;
pub mod format;
mod instant;
pub mod prelude;
mod text;
mod zone;

pub use clock::{NaiveTime, Timelike};
pub use date::{Datelike, IsoWeek, NaiveDate, Weekday};
pub use datetime::NaiveDateTime;
pub use delta::{Days, Duration, Months, TimeDelta};
pub use format::{ParseError, SecondsFormat};
pub use instant::DateTime;
pub use zone::{FixedOffset, LocalResult, Offset, TimeZone, Utc};

/// The seconds of a day and the nanoseconds of a second, as the arithmetic of this module counts them.
pub(crate) const SECONDS_OF_DAY: i64 = 86_400;
pub(crate) const NANOS_OF_SECOND: i32 = 1_000_000_000;
