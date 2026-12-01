//! Numbers as text and text as numbers (025 FR-012, research R19).
//!
//! The kernels that convert and display arrays wrote and read numbers with crates of other authors. This gives the
//! same texts and the same answers with the node's code: an integer in decimal, a float with the fewest digits that
//! read back as the same value, and the two readers.

mod read;
mod shortest;
mod tables;

/// The most bytes an integer of 64 bits takes as text: twenty digits, or nineteen and a sign.
pub const INTEGER_LEN: usize = 20;

/// The room the text of a float is written in. The longest text takes 24 bytes: a sign, seventeen digits, a point
/// and `e-324`. The rest is for the writer, which moves and fills sixteen bytes at a time whatever the length.
pub const FLOAT_LEN: usize = 40;

/// Every pair of decimal digits, to write two digits for each division.
const PAIRS: &[u8; 200] = b"0001020304050607080910111213141516171819\
2021222324252627282930313233343536373839\
4041424344454647484950515253545556575859\
6061626364656667686970717273747576777879\
8081828384858687888990919293949596979899";

/// A whole number of the machine that is written and read in decimal.
pub trait Integer: Copy {
    /// The value in decimal, with a `-` when it is negative, in the end of `out`.
    fn write(self, out: &mut [u8; INTEGER_LEN]) -> &str;

    /// The value a text starts with and how many of its bytes are of it: an optional sign and the digits that
    /// follow. No digit gives zero. A value that does not fit gives `None`, and its digits still count.
    fn read(text: &[u8]) -> (Option<Self>, usize);
}

/// The two digits of a number under a hundred, at `at`.
///
/// # Safety
/// `value` is under a hundred, and `at` may be written for two bytes.
#[inline(always)]
unsafe fn pair(at: *mut u8, value: u32) {
    debug_assert!(value < 100);
    // SAFETY: the caller answers for the value, whose two digits are then inside the two hundred of the table,
    // and for the two bytes at `at`.
    unsafe { std::ptr::copy_nonoverlapping(PAIRS.as_ptr().add(value as usize * 2), at, 2) }
}

/// The decimal digits of `magnitude`, the last of them in the byte before `end`.
///
/// # Safety
/// The bytes before `end` may be written for as many digits as `magnitude` has.
#[inline(always)]
unsafe fn write_digits(mut magnitude: u64, end: *mut u8) {
    let mut at = end;
    // SAFETY: each step writes the digits it takes off the number in the bytes before the ones already written,
    // and the caller answers for the room of all of them. Every value given to `pair` is a remainder of a
    // division by a hundred, or a number found to be under a hundred.
    unsafe {
        // Eight digits for each division of 64 bits, and divisions of 32 bits as soon as the rest fits in them.
        while magnitude > u64::from(u32::MAX) {
            let rest = (magnitude % 100_000_000) as u32;
            magnitude /= 100_000_000;
            let (high, low) = (rest / 10_000, rest % 10_000);
            at = at.sub(8);
            pair(at, high / 100);
            pair(at.add(2), high % 100);
            pair(at.add(4), low / 100);
            pair(at.add(6), low % 100);
        }
        let mut small = magnitude as u32;
        while small >= 10_000 {
            let rest = small % 10_000;
            small /= 10_000;
            at = at.sub(4);
            pair(at, rest / 100);
            pair(at.add(2), rest % 100);
        }
        if small >= 100 {
            let rest = small % 100;
            small /= 100;
            at = at.sub(2);
            pair(at, rest);
        }
        if small >= 10 {
            pair(at.sub(2), small);
        } else {
            at.sub(1).write(b'0' + small as u8);
        }
    }
}

/// The eight digits of a number under a hundred million, zeros at the front included, at `at`.
#[inline(always)]
fn write_eight(out: &mut [u8; INTEGER_LEN], at: usize, value: u32) {
    assert!(at + 8 <= INTEGER_LEN && value < 100_000_000);
    let (high, low) = (value / 10_000, value % 10_000);
    // SAFETY: the eight bytes from `at` are inside `out`, as checked above, and each of the four values is a
    // quotient or a remainder by a hundred of a number under ten thousand.
    unsafe {
        let at = out.as_mut_ptr().add(at);
        pair(at, high / 100);
        pair(at.add(2), high % 100);
        pair(at.add(4), low / 100);
        pair(at.add(6), low % 100);
    }
}

/// The decimal digits of `magnitude` in the end of `out`, after a `-` if `negative`.
#[inline]
fn write_magnitude(magnitude: u64, negative: bool, out: &mut [u8; INTEGER_LEN]) -> &str {
    // Every place of the twenty is written, zeros included, and the text starts where the digits do: no step
    // depends on how long the number is but the two that leave out the high places of a short one.
    let low = (magnitude % 100_000_000) as u32;
    write_eight(out, 12, low);
    if magnitude >= 100_000_000 {
        let rest = magnitude / 100_000_000;
        write_eight(out, 4, (rest % 100_000_000) as u32);
        if rest >= 100_000_000 {
            // What is left of a number of 64 bits after sixteen digits is under ten thousand.
            let top = (rest / 100_000_000) as u32;
            // SAFETY: the four bytes are the first of the twenty of `out`, and each value is a quotient or a
            // remainder by a hundred of a number under ten thousand.
            unsafe {
                pair(out.as_mut_ptr(), top / 100);
                pair(out.as_mut_ptr().add(2), top % 100);
            }
        }
    }
    let mut start = INTEGER_LEN - digits_of(magnitude).max(1);
    if negative {
        start -= 1;
        out[start] = b'-';
    }
    // SAFETY: every byte from `start` was written above with an ASCII digit or the sign.
    unsafe { std::str::from_utf8_unchecked(&out[start..]) }
}

/// How many decimal digits a number has; none for zero.
#[inline]
fn digits_of(value: u64) -> usize {
    const TENS: [u64; 20] = [
        1,
        10,
        100,
        1_000,
        10_000,
        100_000,
        1_000_000,
        10_000_000,
        100_000_000,
        1_000_000_000,
        10_000_000_000,
        100_000_000_000,
        1_000_000_000_000,
        10_000_000_000_000,
        100_000_000_000_000,
        1_000_000_000_000_000,
        10_000_000_000_000_000,
        100_000_000_000_000_000,
        1_000_000_000_000_000_000,
        10_000_000_000_000_000_000,
    ];
    // The digits of a number follow from its bits, give or take one: 1233/4096 is the logarithm of two.
    let guess = (((64 - value.leading_zeros()) * 1233) >> 12) as usize;
    guess + usize::from(value >= TENS[guess])
}

macro_rules! integer {
    ($($native:ty => $negative:expr, $magnitude:expr;)+) => {
        $(impl Integer for $native {
            #[inline]
            fn write(self, out: &mut [u8; INTEGER_LEN]) -> &str {
                write_magnitude($magnitude(self), $negative(self), out)
            }

            #[inline]
            fn read(text: &[u8]) -> (Option<Self>, usize) {
                let (negative, mut read) = match text.first() {
                    Some(b'-') => (true, 1),
                    Some(b'+') => (false, 1),
                    _ => (false, 0),
                };
                let mut value: Option<Self> = Some(0);
                while let Some(digit) = text.get(read).filter(|byte| byte.is_ascii_digit()) {
                    let digit = (digit - b'0') as Self;
                    value = value.and_then(|value| value.checked_mul(10)).and_then(|value| {
                        if negative { value.checked_sub(digit) } else { value.checked_add(digit) }
                    });
                    read += 1;
                }
                (value, read)
            }
        })+
    };
}

integer! {
    i8 => |value: i8| value < 0, |value: i8| u64::from(value.unsigned_abs());
    i16 => |value: i16| value < 0, |value: i16| u64::from(value.unsigned_abs());
    i32 => |value: i32| value < 0, |value: i32| u64::from(value.unsigned_abs());
    i64 => |value: i64| value < 0, |value: i64| value.unsigned_abs();
    u8 => |_| false, |value: u8| u64::from(value);
    u16 => |_| false, |value: u16| u64::from(value);
    u32 => |_| false, |value: u32| u64::from(value);
    u64 => |_| false, |value: u64| value;
}

/// A floating-point number that is written with its shortest digits and read from text.
pub trait Float: Copy + std::str::FromStr + read::Binary {
    /// The most places before the decimal point that are written plain; past them the text has an exponent.
    const PLAIN_PLACES: i32;
    /// The place of the decimal point, counted back from the digits, from which the text has an exponent.
    const PLAIN_ZEROS: i32;

    /// Whether the value is negative, with its fewest digits; or the text of a value that has none.
    fn shortest(self) -> Result<(bool, shortest::Decimal), &'static str>;
}

impl Float for f64 {
    const PLAIN_PLACES: i32 = 16;
    const PLAIN_ZEROS: i32 = -5;

    #[inline]
    fn shortest(self) -> Result<(bool, shortest::Decimal), &'static str> {
        let bits = self.to_bits();
        let negative = bits >> 63 == 1;
        let magnitude = bits & (u64::MAX >> 1);
        match magnitude {
            0 => Err(if negative { "-0.0" } else { "0.0" }),
            0x7ff0_0000_0000_0000 => Err(if negative { "-inf" } else { "inf" }),
            _ if magnitude > 0x7ff0_0000_0000_0000 => Err("NaN"),
            _ => Ok((negative, shortest::of_double(magnitude))),
        }
    }
}

impl Float for f32 {
    const PLAIN_PLACES: i32 = 13;
    const PLAIN_ZEROS: i32 = -6;

    #[inline]
    fn shortest(self) -> Result<(bool, shortest::Decimal), &'static str> {
        let bits = self.to_bits();
        let negative = bits >> 31 == 1;
        let magnitude = bits & (u32::MAX >> 1);
        match magnitude {
            0 => Err(if negative { "-0.0" } else { "0.0" }),
            0x7f80_0000 => Err(if negative { "-inf" } else { "inf" }),
            _ if magnitude > 0x7f80_0000 => Err("NaN"),
            _ => Ok((negative, shortest::of_single(magnitude))),
        }
    }
}

/// Room for the text of one float. Nothing is in it until a float is written: making one costs nothing.
pub struct FloatText {
    bytes: std::mem::MaybeUninit<[u8; FLOAT_LEN]>,
}

impl Default for FloatText {
    fn default() -> Self {
        Self::new()
    }
}

impl FloatText {
    /// Room with nothing in it.
    #[inline]
    pub const fn new() -> Self {
        Self { bytes: std::mem::MaybeUninit::uninit() }
    }

    /// The text of a float: its fewest digits, plain while the decimal point falls from five places before
    /// them to sixteen after their start (six and thirteen for 32 bits), as `0.00001` and
    /// `1000000000000000.0`, and with an exponent outside that, as `1e16` and `1.5e-7`.
    #[inline]
    pub fn write<T: Float>(&mut self, value: T) -> &str {
        let (negative, decimal) = match value.shortest() {
            Ok(found) => found,
            Err(name) => return name,
        };
        let start = self.bytes.as_mut_ptr().cast::<u8>();
        // SAFETY: `start` is the first of the `FLOAT_LEN` bytes this value owns, which may all be written, and
        // `laid_out` says how many of them it wrote, all with ASCII.
        unsafe {
            let len = laid_out::<T>(start, negative, decimal);
            std::str::from_utf8_unchecked(std::slice::from_raw_parts(start, len))
        }
    }
}

/// The text of a float in `out`, as [`FloatText::write`] gives it.
pub fn write_float<T: Float>(value: T, out: &mut [u8; FLOAT_LEN]) -> &str {
    let (negative, decimal) = match value.shortest() {
        Ok(found) => found,
        Err(name) => return name,
    };
    // SAFETY: `out` is `FLOAT_LEN` bytes that may all be written, and `laid_out` says how many of them it
    // wrote, all with ASCII.
    unsafe {
        let len = laid_out::<T>(out.as_mut_ptr(), negative, decimal);
        std::str::from_utf8_unchecked(&out[..len])
    }
}

/// Writes the sign and the digits of a float from `start` and returns how many bytes the text takes.
///
/// # Safety
/// The `FLOAT_LEN` bytes from `start` may be written. They need not hold anything: this writes every byte of the
/// text, and moves the bytes past it without looking at them.
#[inline(always)]
unsafe fn laid_out<T: Float>(start: *mut u8, negative: bool, decimal: shortest::Decimal) -> usize {
    let count = digits_of(decimal.digits);
    // Where the decimal point is, counted from the start of the digits.
    let point = count as i32 + decimal.exponent;
    let sign = usize::from(negative);
    // SAFETY: the longest text is a sign, seventeen digits, a point and an exponent of five bytes, 24 in all. The
    // plain layouts have at most a sign and `PLAIN_PLACES` places, sixteen, before the point: the fills and
    // the moves of sixteen bytes they make start at byte 18 or before and end at byte 34 or before. All of it
    // is inside the `FLOAT_LEN` bytes, forty, the caller answers for. Each call of `write_digits` ends where
    // the `count` digits of the number end.
    unsafe {
        start.write(b'-');
        let at = start.add(sign);
        if decimal.exponent >= 0 && point <= T::PLAIN_PLACES {
            // 1234e2 is 123400.0: sixteen zeros are written whatever the number needs
            let zeros = decimal.exponent as usize;
            let after = at.add(count);
            write_digits(decimal.digits, after);
            std::ptr::write_bytes(after, b'0', 16);
            after.add(zeros).write(b'.');
            after.add(zeros + 1).write(b'0');
            sign + count + zeros + 2
        } else if 0 < point && point <= T::PLAIN_PLACES {
            // 1234e-2 is 12.34: the digits are written one place on and those before the point move back. A
            // move of sixteen bytes covers them whatever their number; it also moves the digits after the
            // point, which are put back from a copy taken before.
            let point = point as usize;
            write_digits(decimal.digits, at.add(1 + count));
            let mut kept = std::mem::MaybeUninit::<[u8; 16]>::uninit();
            std::ptr::copy_nonoverlapping(at.add(1 + point), kept.as_mut_ptr().cast::<u8>(), 16);
            std::ptr::copy(at.add(1), at, 16);
            at.add(point).write(b'.');
            std::ptr::copy_nonoverlapping(kept.as_ptr().cast::<u8>(), at.add(point + 1), 16);
            sign + 1 + count
        } else if T::PLAIN_ZEROS < point && point <= 0 {
            // 1234e-6 is 0.001234: at most five zeros after the point, so eight bytes of them cover it
            let zeros = (-point) as usize;
            std::ptr::write_bytes(at, b'0', 8);
            at.add(1).write(b'.');
            write_digits(decimal.digits, at.add(2 + zeros + count));
            sign + 2 + zeros + count
        } else {
            // 1234e30 is 1.234e33, and 1e30 has no point
            write_digits(decimal.digits, at.add(1 + count));
            at.write(at.add(1).read());
            let mut end = at.add(1);
            if count > 1 {
                end.write(b'.');
                end = end.add(count);
            }
            end.write(b'e');
            let exponent = point - 1;
            if exponent < 0 {
                end = end.add(1);
                end.write(b'-');
            }
            let magnitude = u64::from(exponent.unsigned_abs());
            let places = digits_of(magnitude);
            write_digits(magnitude, end.add(1 + places));
            end.add(1 + places).offset_from(start) as usize
        }
    }
}

/// The float a text is, or `None` when the whole of it is not one: a sign, digits with or without a point, an
/// exponent, and the names `inf`, `infinity` and `nan` in any case. No space and no separator of thousands.
pub fn read_float<T: Float>(text: &[u8]) -> Option<T> {
    if let Some(value) = read::scan(text).and_then(read::float) {
        return Some(value);
    }
    // What is left is a name, a text that is no number, or one of the few numbers the method above leaves. The
    // check of UTF-8 is one pass over the text, as the check of ASCII it replaces was; the standard reader refuses
    // any byte past ASCII by itself.
    std::str::from_utf8(text).ok()?.parse().ok()
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn integer<T: Integer>(value: T) -> String {
        value.write(&mut [0; INTEGER_LEN]).to_string()
    }

    fn display<T: Float>(value: T) -> String {
        FloatText::new().write(value).to_string()
    }

    #[test]
    fn an_integer_is_written_in_decimal_with_its_sign() {
        assert_eq!(integer(0_i64), "0");
        assert_eq!(integer(7_u8), "7");
        assert_eq!(integer(10_i32), "10");
        assert_eq!(integer(-1_i8), "-1");
        assert_eq!(integer(12_345_i16), "12345");
        assert_eq!(integer(-128_i8), "-128");
        assert_eq!(integer(u8::MAX), "255");
    }

    #[test]
    fn the_ends_of_every_width_are_written_whole() {
        assert_eq!(integer(i64::MAX), "9223372036854775807");
        assert_eq!(integer(i64::MIN), "-9223372036854775808");
        assert_eq!(integer(u64::MAX), "18446744073709551615");
        assert_eq!(integer(i32::MIN), "-2147483648");
        assert_eq!(integer(u32::MAX), "4294967295");
        assert_eq!(integer(i16::MIN), "-32768");
        assert_eq!(integer(u16::MAX), "65535");
    }

    #[test]
    fn every_integer_of_sixteen_bits_reads_back_as_itself() {
        // Interpreted, one value in 97; the ends of every width have their own test.
        for value in (i16::MIN..=i16::MAX).step_by(if cfg!(miri) { 97 } else { 1 }) {
            let text = integer(value);

            assert_eq!(text, value.to_string());
            assert_eq!(i16::read(text.as_bytes()), (Some(value), text.len()));
        }
    }

    #[test]
    fn an_integer_is_read_from_the_start_of_a_text_and_says_how_much_of_it() {
        assert_eq!(i64::read(b"1"), (Some(1), 1));
        assert_eq!(i64::read(b"+1"), (Some(1), 2));
        assert_eq!(i64::read(b"-1"), (Some(-1), 2));
        assert_eq!(i64::read(b"12a"), (Some(12), 2));
        assert_eq!(i64::read(b"12 "), (Some(12), 2));
        assert_eq!(i64::read(b"0012"), (Some(12), 4));
        assert_eq!(i64::read(b"1_0"), (Some(1), 1));
    }

    #[test]
    fn a_text_without_digits_is_zero() {
        assert_eq!(i64::read(b""), (Some(0), 0));
        assert_eq!(i64::read(b"-"), (Some(0), 1));
        assert_eq!(u8::read(b"-"), (Some(0), 1));
        assert_eq!(i64::read(b"+"), (Some(0), 1));
        assert_eq!(i64::read(b"a12"), (Some(0), 0));
        assert_eq!(i64::read(b" 12"), (Some(0), 0));
    }

    #[test]
    fn an_integer_that_does_not_fit_is_none_and_its_digits_still_count() {
        assert_eq!(i8::read(b"127"), (Some(127), 3));
        assert_eq!(i8::read(b"128"), (None, 3));
        assert_eq!(i8::read(b"-128"), (Some(-128), 4));
        assert_eq!(i8::read(b"-129"), (None, 4));
        assert_eq!(u8::read(b"-1"), (None, 2));
        assert_eq!(i64::read(b"9223372036854775807"), (Some(i64::MAX), 19));
        assert_eq!(i64::read(b"9223372036854775808"), (None, 19));
        assert_eq!(i64::read(b"-9223372036854775808"), (Some(i64::MIN), 20));
        assert_eq!(i64::read(b"-9223372036854775809"), (None, 20));
        assert_eq!(i8::read(b"99999999999"), (None, 11));
    }

    #[test]
    fn a_double_is_written_plain_between_its_two_limits() {
        assert_eq!(display(0.0), "0.0");
        assert_eq!(display(-0.0), "-0.0");
        assert_eq!(display(1.0), "1.0");
        assert_eq!(display(1.5), "1.5");
        assert_eq!(display(0.1), "0.1");
        assert_eq!(display(123_456.789), "123456.789");
        assert_eq!(display(123_456_789.0), "123456789.0");
        assert_eq!(display(1e15), "1000000000000000.0");
        assert_eq!(display(9_007_199_254_740_993.0), "9007199254740992.0");
        assert_eq!(display(1e-5), "0.00001");
        assert_eq!(display(0.300_000_000_000_000_04), "0.30000000000000004");
        assert_eq!(display(-12_345_678.9), "-12345678.9");
    }

    #[test]
    fn a_double_has_an_exponent_outside_them() {
        assert_eq!(display(1e16), "1e16");
        assert_eq!(display(1e22), "1e22");
        assert_eq!(display(1.5e300), "1.5e300");
        assert_eq!(display(1e-6), "1e-6");
        assert_eq!(display(1.5e-7), "1.5e-7");
        assert_eq!(display(5e-324), "5e-324");
        assert_eq!(display(f64::MAX), "1.7976931348623157e308");
        assert_eq!(display(f64::MIN_POSITIVE), "2.2250738585072014e-308");
        assert_eq!(display(-f64::MAX), "-1.7976931348623157e308");
    }

    #[test]
    fn a_float_of_32_bits_has_its_own_limits() {
        assert_eq!(display(123_456_789.0_f32), "123456790.0");
        assert_eq!(display(1e10_f32), "10000000000.0");
        assert_eq!(display(1e15_f32), "1e15");
        assert_eq!(display(9.007_199e15_f32), "9.007199e15");
        assert_eq!(display(1e-6_f32), "0.000001");
        assert_eq!(display(1e-7_f32), "1e-7");
        assert_eq!(display(0.3_f32), "0.3");
        assert_eq!(display(123_456.79_f32), "123456.79");
        assert_eq!(display(f32::MAX), "3.4028235e38");
        assert_eq!(display(f32::MIN_POSITIVE), "1.1754944e-38");
        assert_eq!(display(f32::from_bits(1)), "1e-45");
    }

    #[test]
    fn a_whole_number_is_written_as_it_is() {
        assert_eq!(display(1_f32), "1.0");
        assert_eq!(display(120_f32), "120.0");
        assert_eq!(display(16_777_215_f32), "16777215.0");
        assert_eq!(display(16_777_216_f32), "16777216.0");
        assert_eq!(display(-4_096_f32), "-4096.0");
        assert_eq!(display(9_007_199_254_740_991_f64), "9007199254740991.0");
        assert_eq!(display(1_000_000_f64), "1000000.0");
        // Every whole number a float of 32 bits holds exactly, one in 1,009 when interpreted.
        for whole in (1..=1_u32 << 24).step_by(if cfg!(miri) { 1_009 * 64 } else { 1_009 }) {
            assert_eq!(display(whole as f32), format!("{whole}.0"));
        }
    }

    #[test]
    fn room_that_holds_bytes_already_takes_the_same_text() {
        for value in
            [0.0, -1.5, 123_456.789, 1e15, 1e-5, 1.5e-7, f64::MAX, f64::NAN, f64::NEG_INFINITY]
        {
            // Bytes that are no digits, to see that none of them is left in the text.
            let mut room = [0xff; FLOAT_LEN];

            let text = write_float(value, &mut room).to_string();

            assert_eq!(text, display(value));
            assert_eq!(write_float(value as f32, &mut room), display(value as f32));
        }
    }

    #[test]
    fn of_two_candidates_as_near_the_even_one_is_written() {
        assert_eq!(display(f32::from_bits(0x4898_d324)), "312985.12");
        assert_eq!(display(f32::from_bits(0x49c2_bd72)), "1595310.2");
        // Two doubles that end in a quarter, halfway between two texts of one decimal.
        assert_eq!(display(6_632_827_120_354_249_f64 / 4.0), "1658206780088562.2");
        assert_eq!(display(-3_772_954_498_594_765_f64 / 4.0), "-943238624648691.2");
    }

    #[test]
    fn what_is_not_a_number_and_the_infinities_have_their_names() {
        assert_eq!(display(f64::NAN), "NaN");
        assert_eq!(display(-f64::NAN), "NaN");
        assert_eq!(display(f64::INFINITY), "inf");
        assert_eq!(display(f64::NEG_INFINITY), "-inf");
        assert_eq!(display(f32::NAN), "NaN");
        assert_eq!(display(f32::INFINITY), "inf");
        assert_eq!(display(f32::NEG_INFINITY), "-inf");
    }

    #[test]
    fn a_written_float_reads_back_as_the_same_bits_and_no_shorter_text_does() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        for _ in 0..if cfg!(miri) { 200 } else { 200_000 } {
            // A step of a generator of 64 bits: every pattern of bits is a float to try.
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let double = f64::from_bits(state);
            let text = display(double);
            let back: f64 = read_float(text.as_bytes()).expect("a float");
            assert!(back.to_bits() == double.to_bits() || double.is_nan(), "{text}");
            // The standard library also writes the fewest digits: the two texts have as many.
            let digits = |text: &str| {
                text.bytes().take_while(|b| *b != b'e').filter(u8::is_ascii_digit).count()
            };
            if double.is_finite() && double != 0.0 {
                let theirs = format!("{double:e}");
                let ours = format!("{:e}", text.parse::<f64>().expect("a float"));
                assert_eq!(digits(&ours), digits(&theirs), "{text}");
            }

            let single = f32::from_bits(state as u32);
            let text = display(single);
            let back: f32 = read_float(text.as_bytes()).expect("a float");
            assert!(back.to_bits() == single.to_bits() || single.is_nan(), "{text}");
        }
    }

    #[test]
    fn a_text_with_bytes_past_ascii_is_no_float() {
        assert_eq!(read_float::<f64>("１".as_bytes()), None);
        assert_eq!(read_float::<f64>("inf\u{e9}".as_bytes()), None);
        assert_eq!(read_float::<f64>(b"in\xfff"), None);
        assert_eq!(read_float::<f32>(b"\xc3"), None);
        assert_eq!(read_float::<f64>(b"INFINITY"), Some(f64::INFINITY));
    }

    #[test]
    fn a_float_is_read_with_its_sign_its_point_and_its_exponent() {
        assert_eq!(read_float::<f64>(b"1"), Some(1.0));
        assert_eq!(read_float::<f64>(b"+1"), Some(1.0));
        assert_eq!(read_float::<f64>(b"1."), Some(1.0));
        assert_eq!(read_float::<f64>(b".5"), Some(0.5));
        assert_eq!(read_float::<f64>(b"-.5e1"), Some(-5.0));
        assert_eq!(read_float::<f64>(b"1E5"), Some(100_000.0));
        assert_eq!(read_float::<f64>(b"1e+5"), Some(100_000.0));
        assert_eq!(read_float::<f64>(b"00012"), Some(12.0));
        assert_eq!(read_float::<f32>(b"3.5e38"), Some(f32::INFINITY));
        assert_eq!(read_float::<f64>(b"1e-400"), Some(0.0));
        assert_eq!(read_float::<f64>(b"4.9e-324"), Some(5e-324));
    }

    #[test]
    fn a_float_is_read_as_the_standard_library_reads_it() {
        fn same<T: Float + PartialEq + std::fmt::Debug>(text: &str, nan: fn(T) -> bool) {
            let ours = read_float::<T>(text.as_bytes());
            let theirs = text.parse::<T>().ok();
            let both_nan = ours.is_some_and(nan) && theirs.is_some_and(nan);
            assert!(ours == theirs || both_nan, "{text:?}: {ours:?} and {theirs:?}");
        }
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for round in 0..if cfg!(miri) { 300 } else { 2_000_000 } {
            let bits = next();
            let mut text = match round % 5 {
                // The shortest text of any double, and of any float of 32 bits.
                0 => display(f64::from_bits(bits)),
                1 => display(f32::from_bits(bits as u32)),
                // Digits of any length with a point anywhere and a small exponent: halfway cases and long tails.
                2 => {
                    let digits = format!("{}{}", bits >> (bits % 60), next() >> (bits % 64));
                    let point = (next() as usize) % (digits.len() + 1);
                    format!(
                        "{}.{}e{}",
                        &digits[..point],
                        &digits[point..],
                        (next() % 80) as i64 - 40
                    )
                }
                // A whole number with an exponent near the ends of the range.
                3 => format!("{}e{}", bits >> (bits % 64), (next() % 700) as i64 - 350),
                // A double written with more digits than it needs.
                _ => format!("{:.*e}", (next() % 30) as usize, f64::from_bits(bits)),
            };
            if round % 7 == 0 {
                text.insert(0, if round % 2 == 0 { '+' } else { '-' });
            }
            same::<f64>(&text, f64::is_nan);
            same::<f32>(&text, f32::is_nan);
        }
        for text in [
            "0",
            "-0",
            "0.0",
            "-0.0e5",
            "1e23",
            "9007199254740993",
            "9007199254740993.0",
            "4.9406564584124654e-324",
            "2.4703282292062328e-324",
            "2.4703282292062327e-324",
            "1.7976931348623158e308",
            "1.7976931348623159e308",
            "17976931348623158079372897140530341507993413271003782693617377898044496829276475094664901797758720709633028641669288791094655554785194040263065748867150582068190890200070838367627385484581771153176447573027006985557136695962284291481986083893647529271907416844436551070434271155969950809304288017790417449779",
            "3.4028235677973366e38",
            "1.401298464324817e-45",
            "7.006492321624085e-46",
            "7.006492321624086e-46",
            "123456789012345678901234567890",
            "0.000000000000000000000000000001234567890123456789012345",
            "1e-400",
            "1e400",
            "1e99999999999",
            "1e-99999999999",
            "00000000000000000000000000000000000001",
            "0.30000000000000004",
            "8.5",
            "1.5e22",
            "1e22",
            "1e-22",
            "9007199254740992e22",
            "5e-324",
            "1.",
        ] {
            same::<f64>(text, f64::is_nan);
            same::<f32>(text, f32::is_nan);
        }
    }

    #[test]
    fn the_names_of_the_special_values_are_read_in_any_case() {
        assert_eq!(read_float::<f64>(b"inf"), Some(f64::INFINITY));
        assert_eq!(read_float::<f64>(b"INF"), Some(f64::INFINITY));
        assert_eq!(read_float::<f64>(b"Infinity"), Some(f64::INFINITY));
        assert_eq!(read_float::<f64>(b"-inf"), Some(f64::NEG_INFINITY));
        assert!(read_float::<f64>(b"NaN").is_some_and(f64::is_nan));
        assert!(read_float::<f32>(b"nan").is_some_and(f32::is_nan));
    }

    #[test]
    fn a_text_that_is_not_a_float_from_end_to_end_is_none() {
        for text in [
            "", " 1", "1 ", "1_000", "0x10", "1e", "1e+", "e5", ".", "1.5.5", "1,5", "1f", "+",
            "-", "1e5.0",
        ] {
            assert_eq!(read_float::<f64>(text.as_bytes()), None, "{text:?}");
        }
        assert_eq!(read_float::<f64>(&[0xff, b'1']), None);
    }
}
