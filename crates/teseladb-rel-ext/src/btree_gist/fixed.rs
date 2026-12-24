//! The types whose values take a number of bytes: a key is the least value of a page and the greatest one. Translated from
//! contrib/btree_gist/btree_utils_num.c and from the file of each type of the reference (see NOTICE).

use std::cmp::Ordering;

use teseladb_rel_core::index_support::{
    GistConsistent, GistEntry, GistPenalty, GistSame, GistSplit, GistUnion, PLACEHOLDER, context,
};
use teseladb_rel_core::{Datum, FnCall, FnState, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_data::support::sort::try_sort;
use teseladb_rel_types::datetime::Interval;
use teseladb_rel_types::inet::Inet;
use teseladb_rel_types::macaddr::Mac;
use teseladb_rel_types::support::Arg;
use teseladb_rel_types::time::TimeTz;
use teseladb_rel_types::{float, timestamp};

use super::distance::{between_dates, seconds};
use super::strategy;

/// A type of the index, as its keys have it.
pub(super) trait Fixed: Copy + 'static {
    /// The bytes of a value.
    const SIZE: usize;
    /// The bytes of a key, those of the type it is declared with.
    const KEY: usize;
    /// Whether the keys say less than the values, so that the row has to be looked at.
    const INEXACT: bool = false;

    /// What the key keeps of a value.
    fn read(value: &Datum) -> SqlResult<Self>;
    /// The value again.
    fn value(self) -> Datum;
    fn put(self, out: &mut Vec<u8>);
    fn get(bytes: &[u8]) -> Self;
    fn order(self, s: &mut Session, other: Self) -> SqlResult<Ordering>;
    /// How far a value is from another.
    fn distance(self, _: Self) -> SqlResult<f64> {
        Err(SqlError::internal("KNN search is not supported for this btree_gist type"))
    }
    /// How much worse a page is with a key.
    fn penalty(page: Bounds<Self>, new: Bounds<Self>) -> SqlResult<f32>;
}

/// The least value of a page and the greatest one.
#[derive(Clone, Copy)]
pub(super) struct Bounds<T> {
    lower: T,
    upper: T,
}

impl<T: Fixed> Bounds<T> {
    fn read(key: &Datum) -> SqlResult<Bounds<T>> {
        let bytes = key.as_bytes()?;
        if bytes.len() != T::KEY {
            let message = "a key of an index does not have its size";
            return Err(SqlError::new(states::DATA_CORRUPTED, message));
        }
        Ok(Bounds { lower: T::get(&bytes[..T::SIZE]), upper: T::get(&bytes[T::SIZE..][..T::SIZE]) })
    }

    fn to_datum(self) -> Datum {
        let mut out = Vec::with_capacity(T::KEY);
        self.lower.put(&mut out);
        self.upper.put(&mut out);
        out.resize(T::KEY, 0);
        Datum::bytes(out)
    }

    fn join(self, s: &mut Session, other: Self) -> SqlResult<Self> {
        let lower =
            if self.lower.order(s, other.lower)?.is_gt() { other.lower } else { self.lower };
        let upper =
            if self.upper.order(s, other.upper)?.is_lt() { other.upper } else { self.upper };
        Ok(Bounds { lower, upper })
    }
}

type Answer = SqlResult<Option<Datum>>;

pub(super) fn compress<T: Fixed>(_: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let support = context::<GistEntry>(c)?;
    let mut entry = support.set();
    if entry.leaf {
        let value = T::read(&entry.key)?;
        entry.key = Bounds { lower: value, upper: value }.to_datum();
    }
    Ok(Some(PLACEHOLDER))
}

pub(super) fn fetch<T: Fixed>(_: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let support = context::<GistEntry>(c)?;
    let mut entry = support.set();
    entry.key = Bounds::<T>::read(&entry.key)?.lower.value();
    Ok(Some(PLACEHOLDER))
}

pub(super) fn consistent<T: Fixed>(s: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let support = context::<GistConsistent>(c)?;
    let mut data = support.set();
    data.recheck = T::INEXACT;
    // Two values with the same inexact key can have any order, so that the key of a row says no more than that of a page. The
    // reference takes it as exact and leaves rows out.
    let leaf = data.leaf && !T::INEXACT;
    let (key, query) = (Bounds::<T>::read(&data.key)?, T::read(c.arg(1)?)?);
    let mut lower = || query.order(s, key.lower);
    let possible = match c.arg_i16(2)? {
        strategy::LESS if leaf => lower()?.is_gt(),
        strategy::LESS | strategy::LESS_EQUAL => lower()?.is_ge(),
        strategy::EQUAL if leaf => lower()?.is_eq(),
        strategy::EQUAL => lower()?.is_ge() && query.order(s, key.upper)?.is_le(),
        strategy::GREATER if leaf => query.order(s, key.upper)?.is_lt(),
        strategy::GREATER | strategy::GREATER_EQUAL => query.order(s, key.upper)?.is_le(),
        strategy::NOT_EQUAL if T::INEXACT => true,
        strategy::NOT_EQUAL if leaf => lower()?.is_ne(),
        // A page with one value alone that is the one asked for has none of the others.
        strategy::NOT_EQUAL => lower()?.is_ne() || query.order(s, key.upper)?.is_ne(),
        _ => false,
    };
    Ok(Some(possible.into()))
}

pub(super) fn distance<T: Fixed>(s: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let support = context::<GistConsistent>(c)?;
    let mut data = support.set();
    data.recheck = false;
    let (key, query) = (Bounds::<T>::read(&data.key)?, T::read(c.arg(1)?)?);
    let distance = if query.order(s, key.lower)?.is_le() {
        query.distance(key.lower)?
    } else if query.order(s, key.upper)?.is_ge() {
        query.distance(key.upper)?
    } else {
        0.0
    };
    Ok(Some(distance.into()))
}

fn join_all<T: Fixed>(
    s: &mut Session,
    keys: impl IntoIterator<Item = SqlResult<Bounds<T>>>,
) -> SqlResult<Datum> {
    let mut keys = keys.into_iter();
    let first = keys.next().ok_or_else(|| SqlError::internal("a page without keys"))??;
    keys.try_fold(first, |all, key| all.join(s, key?)).map(Bounds::to_datum)
}

pub(super) fn union<T: Fixed>(s: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let support = context::<GistUnion>(c)?;
    let data = support.get();
    join_all(s, data.entries.iter().map(Bounds::<T>::read)).map(Some)
}

pub(super) fn same<T: Fixed>(s: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let (a, b) = (Bounds::<T>::read(c.arg(0)?)?, Bounds::<T>::read(c.arg(1)?)?);
    let same = a.lower.order(s, b.lower)?.is_eq() && a.upper.order(s, b.upper)?.is_eq();
    context::<GistSame>(c)?.set().same = same;
    Ok(Some(PLACEHOLDER))
}

pub(super) fn penalty<T: Fixed>(_: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let support = context::<GistPenalty>(c)?;
    let mut data = support.set();
    data.penalty = T::penalty(Bounds::read(&data.original)?, Bounds::read(&data.new)?)?;
    Ok(Some(PLACEHOLDER))
}

/// Puts the lower half in a page and the upper one in the other.
pub(super) fn picksplit<T: Fixed>(s: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let support = context::<GistSplit>(c)?;
    let mut data = support.set();
    let keys: Vec<Bounds<T>> = data.entries.iter().map(Bounds::read).collect::<SqlResult<_>>()?;
    let sorted = try_sort((0..keys.len()).collect(), |a: &usize, b: &usize| {
        let (a, b) = (keys[*a], keys[*b]);
        Ok(a.lower.order(s, b.lower)?.then(a.upper.order(s, b.upper)?))
    })?;
    let (left, right) = sorted.split_at(sorted.len() / 2);
    data.left_key = Some(join_all(s, left.iter().map(|i| Ok(keys[*i])))?);
    data.right_key = Some(join_all(s, right.iter().map(|i| Ok(keys[*i])))?);
    (data.left, data.right) = (left.to_vec(), right.to_vec());
    Ok(Some(PLACEHOLDER))
}

/// The penalty of a page that grows some amount, by the size it has. The reference divides it by the columns of the index,
/// which is the same for all the pages that are compared.
pub(super) fn grown(by: f64, size: f64) -> f32 {
    if by > 0.0 { (f32::MIN_POSITIVE + (by / (by + size)) as f32) * (f32::MAX / 2.0) } else { 0.0 }
}

/// That of numbers that are not infinite.
fn plain(page: [f64; 2], new: [f64; 2]) -> f32 {
    let by = (new[1] - page[1]).max(0.0) + (page[0] - new[0]).max(0.0);
    grown(by, page[1] - page[0])
}

/// How much greater a number is than another, up to the greatest `real`. `NaN` is after all the others.
fn excess(greater: f64, other: f64) -> f64 {
    let apart = greater - other;
    if apart.is_nan() {
        return if greater.is_nan() == other.is_nan() { 0.0 } else { f32::MAX.into() };
    }
    apart.min(f32::MAX.into())
}

/// That of numbers that can be infinite.
fn floating(page: [f64; 2], new: [f64; 2]) -> f32 {
    let over = |a, b| if float::compare_f64(a, b).is_gt() { excess(a, b) } else { 0.0 };
    grown(over(new[1], page[1]) + over(page[0], new[0]), excess(page[1], page[0]))
}

fn both<T: Fixed>(bounds: Bounds<T>, number: impl Fn(T) -> f64) -> [f64; 2] {
    [number(bounds.lower), number(bounds.upper)]
}

/// The parts that do not change of a type whose value is a number.
macro_rules! number {
    ($number:ty, $key:literal) => {
        const SIZE: usize = size_of::<$number>();
        const KEY: usize = $key;

        fn put(self, out: &mut Vec<u8>) {
            out.extend_from_slice(&self.0.to_le_bytes());
        }

        fn get(bytes: &[u8]) -> Self {
            let mut own = [0; size_of::<$number>()];
            own.copy_from_slice(bytes);
            Self(<$number>::from_le_bytes(own))
        }
    };
}

/// That of the ones that are read and given as they are.
macro_rules! as_is {
    ($number:ty) => {
        fn read(value: &Datum) -> SqlResult<Self> {
            <$number>::read(value).map(Self)
        }

        fn value(self) -> Datum {
            self.0.into()
        }
    };
}

macro_rules! ordered {
    () => {
        fn order(self, _: &mut Session, other: Self) -> SqlResult<Ordering> {
            Ok(self.0.cmp(&other.0))
        }
    };
}

/// The integers and the money.
macro_rules! integer {
    ($name:ident, $number:ty, $key:literal) => {
        #[derive(Clone, Copy)]
        pub(super) struct $name($number);

        impl Fixed for $name {
            number!($number, $key);
            as_is!($number);
            ordered!();

            fn distance(self, other: Self) -> SqlResult<f64> {
                Ok((self.0 as f64 - other.0 as f64).abs())
            }

            fn penalty(page: Bounds<Self>, new: Bounds<Self>) -> SqlResult<f32> {
                let number = |v: Self| v.0 as f64;
                Ok(plain(both(page, number), both(new, number)))
            }
        }
    };
}

integer!(Int2, i16, 4);
integer!(Int4, i32, 8);
integer!(Int8, i64, 16);

macro_rules! real {
    ($name:ident, $number:ty, $key:literal, $order:path) => {
        #[derive(Clone, Copy)]
        pub(super) struct $name($number);

        impl Fixed for $name {
            number!($number, $key);
            as_is!($number);

            fn order(self, _: &mut Session, other: Self) -> SqlResult<Ordering> {
                Ok($order(self.0, other.0))
            }

            fn distance(self, other: Self) -> SqlResult<f64> {
                super::distance::between_f64(self.0.into(), other.0.into())
            }

            fn penalty(page: Bounds<Self>, new: Bounds<Self>) -> SqlResult<f32> {
                let number = |v: Self| v.0.into();
                Ok(floating(both(page, number), both(new, number)))
            }
        }
    };
}

real!(Float4, f32, 8, float::compare_f32);
real!(Float8, f64, 16, float::compare_f64);

/// `boolean`.
#[derive(Clone, Copy)]
pub(super) struct Bool(bool);

impl Fixed for Bool {
    const SIZE: usize = 1;
    const KEY: usize = 2;
    as_is!(bool);
    ordered!();

    fn put(self, out: &mut Vec<u8>) {
        out.push(self.0.into());
    }

    fn get(bytes: &[u8]) -> Self {
        Bool(bytes != [0])
    }

    fn penalty(page: Bounds<Self>, new: Bounds<Self>) -> SqlResult<f32> {
        let number = |v: Self| f64::from(u8::from(v.0));
        Ok(plain(both(page, number), both(new, number)))
    }
}

fn oid_penalty<T: Fixed>(page: Bounds<T>, new: Bounds<T>, number: fn(T) -> u32) -> f32 {
    let number = |v| f64::from(number(v));
    plain(both(page, number), both(new, number))
}

/// `oid`.
#[derive(Clone, Copy)]
pub(super) struct Object(u32);

impl Fixed for Object {
    number!(u32, 8);
    ordered!();

    fn read(value: &Datum) -> SqlResult<Self> {
        value.as_oid().map(|oid| Object(oid.0))
    }

    fn value(self) -> Datum {
        Oid(self.0).into()
    }

    fn distance(self, other: Self) -> SqlResult<f64> {
        Ok(self.0.abs_diff(other.0).into())
    }

    fn penalty(page: Bounds<Self>, new: Bounds<Self>) -> SqlResult<f32> {
        Ok(oid_penalty(page, new, |v| v.0))
    }
}

/// An enumerated type, whose values have the order of the catalog.
#[derive(Clone, Copy)]
pub(super) struct Enum(u32);

impl Fixed for Enum {
    number!(u32, 8);

    fn read(value: &Datum) -> SqlResult<Self> {
        value.as_oid().map(|oid| Enum(oid.0))
    }

    fn value(self) -> Datum {
        Oid(self.0).into()
    }

    fn order(self, s: &mut Session, other: Self) -> SqlResult<Ordering> {
        let info = s.function(teseladb_rel_core::functions::F_ENUM_CMP)?;
        let args = [Some(self.value()), Some(other.value())];
        let (collation, state) = (Oid::INVALID, &mut FnState::default());
        let order = s.invoke(&mut FnCall { args: &args, collation, info: &info, state })?;
        Ok(order.map_or(Ok(0), |order| order.as_i32())?.cmp(&0))
    }

    fn penalty(page: Bounds<Self>, new: Bounds<Self>) -> SqlResult<f32> {
        Ok(oid_penalty(page, new, |v| v.0))
    }
}

/// `date`.
#[derive(Clone, Copy)]
pub(super) struct Date(i32);

impl Fixed for Date {
    number!(i32, 8);
    as_is!(i32);
    ordered!();

    fn distance(self, other: Self) -> SqlResult<f64> {
        Ok(between_dates(self.0, other.0)?.wrapping_abs().into())
    }

    fn penalty(page: Bounds<Self>, new: Bounds<Self>) -> SqlResult<f32> {
        let up = between_dates(new.upper.0, page.upper.0)?.max(0);
        let by = up.wrapping_add(between_dates(page.lower.0, new.lower.0)?.max(0));
        if by <= 0 {
            return Ok(0.0);
        }
        Ok(grown(by.into(), between_dates(page.upper.0, page.lower.0)?.into()))
    }
}

/// The microseconds of a time as seconds.
fn time_seconds(micros: i64) -> f64 {
    seconds(Interval { time: micros, days: 0, months: 0 })
}

/// `time`, and what the keys of `timetz` keep: the time in UTC.
macro_rules! time {
    ($name:ident, $inexact:literal, $type:ty, $read:expr) => {
        #[derive(Clone, Copy)]
        pub(super) struct $name(i64);

        impl Fixed for $name {
            const INEXACT: bool = $inexact;
            number!(i64, 16);
            ordered!();

            fn read(value: &Datum) -> SqlResult<Self> {
                <$type>::read(value).map(|value| Self($read(value)))
            }

            fn value(self) -> Datum {
                self.0.into()
            }

            fn distance(self, other: Self) -> SqlResult<f64> {
                Ok(time_seconds(self.0 - other.0).abs())
            }

            fn penalty(page: Bounds<Self>, new: Bounds<Self>) -> SqlResult<f32> {
                let up = time_seconds(new.upper.0 - page.upper.0).max(0.0);
                let by = up + time_seconds(page.lower.0 - new.lower.0).max(0.0);
                Ok(grown(by, time_seconds(page.upper.0 - page.lower.0)))
            }
        }
    };
}

time!(Time, false, i64, |time| time);
time!(ZonedTime, true, TimeTz, |time: TimeTz| time.time + i64::from(time.west) * 1_000_000);

/// `timestamp` and `timestamptz`.
#[derive(Clone, Copy)]
pub(super) struct Stamp(i64);

impl Fixed for Stamp {
    number!(i64, 16);
    as_is!(i64);
    ordered!();

    fn distance(self, other: Self) -> SqlResult<f64> {
        if [self.0, other.0].iter().any(|v| [i64::MIN, i64::MAX].contains(v)) {
            return Ok(f64::INFINITY);
        }
        Ok(seconds(timestamp::subtract(self.0, other.0)?).abs())
    }

    fn penalty(page: Bounds<Self>, new: Bounds<Self>) -> SqlResult<f32> {
        let number = |v: Self| v.0 as f64;
        Ok(plain(both(page, number), both(new, number)))
    }
}

/// `interval`.
#[derive(Clone, Copy)]
pub(super) struct Span(Interval);

impl Fixed for Span {
    const SIZE: usize = 16;
    const KEY: usize = 32;

    fn read(value: &Datum) -> SqlResult<Self> {
        Interval::read(value).map(Span)
    }

    fn value(self) -> Datum {
        self.0.into()
    }

    fn put(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0.time.to_le_bytes());
        out.extend_from_slice(&self.0.days.to_le_bytes());
        out.extend_from_slice(&self.0.months.to_le_bytes());
    }

    fn get(bytes: &[u8]) -> Self {
        let part = |at: usize| {
            let mut own = [0; 4];
            own.copy_from_slice(&bytes[at..][..4]);
            i32::from_le_bytes(own)
        };
        let mut time = [0; 8];
        time.copy_from_slice(&bytes[..8]);
        Span(Interval { time: i64::from_le_bytes(time), days: part(8), months: part(12) })
    }

    fn order(self, _: &mut Session, other: Self) -> SqlResult<Ordering> {
        Ok(self.0.span().cmp(&other.0.span()))
    }

    fn distance(self, other: Self) -> SqlResult<f64> {
        Ok((seconds(self.0) - seconds(other.0)).abs())
    }

    fn penalty(page: Bounds<Self>, new: Bounds<Self>) -> SqlResult<f32> {
        Ok(plain(both(page, |v| seconds(v.0)), both(new, |v| seconds(v.0))))
    }
}

/// The types that are some bytes in order.
macro_rules! bytes {
    ($name:ident, $size:literal, $key:literal, $read:expr, $value:expr, $number:expr) => {
        #[derive(Clone, Copy)]
        pub(super) struct $name([u8; $size]);

        impl Fixed for $name {
            const SIZE: usize = $size;
            const KEY: usize = $key;
            ordered!();

            fn read(value: &Datum) -> SqlResult<Self> {
                $read(value).map(Self)
            }

            fn value(self) -> Datum {
                $value(self.0)
            }

            fn put(self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.0);
            }

            fn get(bytes: &[u8]) -> Self {
                let mut own = [0; $size];
                own.copy_from_slice(bytes);
                Self(own)
            }

            fn penalty(page: Bounds<Self>, new: Bounds<Self>) -> SqlResult<f32> {
                let number = |v: Self| $number(&v.0);
                Ok(plain(both(page, number), both(new, number)))
            }
        }
    };
}

/// The number that some bytes are, the first one the highest.
fn big_endian(bytes: &[u8]) -> f64 {
    bytes.iter().fold(0_u64, |all, byte| all << 8 | u64::from(*byte)) as f64
}

fn uuid(value: &Datum) -> SqlResult<[u8; 16]> {
    let wrong = |_| SqlError::new(states::DATA_CORRUPTED, "a uuid does not have its size");
    value.as_bytes()?.try_into().map_err(wrong)
}

bytes!(MacAddress, 6, 16, |v| Mac::<6>::read(v).map(|mac| mac.0), |v| Mac(v).into(), big_endian);
bytes!(MacAddress8, 8, 16, |v| Mac::<8>::read(v).map(|mac| mac.0), |v| Mac(v).into(), big_endian);
// The point is between the two halves, so that the number is never too large.
bytes!(Uuid, 16, 32, uuid, |v: [u8; 16]| Datum::bytes(v), |v: &[u8; 16]| {
    big_endian(&v[..8]) + big_endian(&v[8..]) / 18_446_744_073_709_551_616.0
});

/// What the keys of `inet` and `cidr` keep: a number close to the address.
#[derive(Clone, Copy)]
pub(super) struct Address(f64);

impl Fixed for Address {
    const INEXACT: bool = true;
    number!(f64, 16);

    fn read(value: &Datum) -> SqlResult<Self> {
        Inet::read(value).map(|address| Address(address.to_scalar()))
    }

    fn value(self) -> Datum {
        self.0.into()
    }

    fn order(self, _: &mut Session, other: Self) -> SqlResult<Ordering> {
        Ok(self.0.total_cmp(&other.0))
    }

    fn penalty(page: Bounds<Self>, new: Bounds<Self>) -> SqlResult<f32> {
        Ok(plain(both(page, |v| v.0), both(new, |v| v.0)))
    }
}
