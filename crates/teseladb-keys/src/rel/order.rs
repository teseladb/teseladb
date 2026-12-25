//! Encodings whose bytes sort as their values, each of which says where it ends. A descending column has its bytes
//! turned around with [`invert`].

/// What a column of a key starts with. A null that sorts first is below every value and one that sorts last above.
pub const NULL_FIRST: u8 = 1;
/// Before a value.
pub const VALUE: u8 = 2;
/// A null that sorts last.
pub const NULL_LAST: u8 = 3;
/// The end of a list of values, below all of them.
pub const END: u8 = 0;

/// Turns the order of what was appended from `from` on.
pub fn invert(out: &mut [u8], from: usize) {
    out.iter_mut().skip(from).for_each(|b| *b = !*b);
}

/// A signed number: a byte with its sign and how many bytes follow, and those bytes.
pub fn put_int(n: i64, out: &mut Vec<u8>) {
    let magnitude = if n < 0 { !n } else { n } as u64;
    let length = 8 - magnitude.leading_zeros() as usize / 8;
    let bytes = &magnitude.to_be_bytes()[8 - length..];
    if n < 0 {
        out.push(0x7F - length as u8);
        out.extend(bytes.iter().map(|b| !b));
    } else {
        out.push(0x80 + length as u8);
        out.extend_from_slice(bytes);
    }
}

/// Reads a number of [`put_int`].
pub fn take_int(bytes: &mut &[u8]) -> Option<i64> {
    let (&first, rest) = bytes.split_first()?;
    let negative = first < 0x80;
    let length = usize::from(if negative { 0x7F - first } else { first - 0x80 });
    if length > 8 {
        return None;
    }
    let (digits, rest) = rest.split_at_checked(length)?;
    let turn = if negative { 0xFF } else { 0 };
    let n = digits.iter().fold(0u64, |n, b| n << 8 | u64::from(b ^ turn));
    *bytes = rest;
    let n = i64::try_from(n).ok()?;
    Some(if negative { !n } else { n })
}

/// A number without sign.
pub fn put_uint(n: u64, out: &mut Vec<u8>) {
    let length = 8 - n.leading_zeros() as usize / 8;
    out.push(length as u8);
    out.extend_from_slice(&n.to_be_bytes()[8 - length..]);
}

/// Reads a number of [`put_uint`].
pub fn take_uint(bytes: &mut &[u8]) -> Option<u64> {
    let (&first, rest) = bytes.split_first()?;
    let (digits, rest) = rest.split_at_checked(usize::from(first)).filter(|_| first <= 8)?;
    *bytes = rest;
    Some(digits.iter().fold(0, |n, b| n << 8 | u64::from(*b)))
}

/// A float: 0 and -0 are one value, and NaN is one value above all the others.
pub fn put_float(n: f64, out: &mut Vec<u8>) {
    let bits = if n.is_nan() {
        u64::MAX
    } else {
        let bits = (n + 0.0).to_bits();
        if bits >> 63 == 1 { !bits } else { bits | 1 << 63 }
    };
    out.extend_from_slice(&bits.to_be_bytes());
}

/// Reads a float of [`put_float`].
pub fn take_float(bytes: &mut &[u8]) -> Option<f64> {
    let (digits, rest) = bytes.split_first_chunk::<8>()?;
    *bytes = rest;
    Some(match u64::from_be_bytes(*digits) {
        u64::MAX => f64::NAN,
        bits if bits >> 63 == 1 => f64::from_bits(bits & !(1 << 63)),
        bits => f64::from_bits(!bits),
    })
}

/// Bytes of any length: a zero is written `00 FF` and they end in `00 01`.
pub fn put_bytes(bytes: &[u8], out: &mut Vec<u8>) {
    out.reserve(bytes.len() + 2);
    for part in bytes.split_inclusive(|b| *b == 0) {
        out.extend_from_slice(part);
        if part.last() == Some(&0) {
            out.push(0xFF);
        }
    }
    out.extend_from_slice(&[0, 1]);
}

/// Reads the bytes of [`put_bytes`].
pub fn take_bytes(bytes: &mut &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let zero = bytes.iter().position(|b| *b == 0)?;
        out.extend_from_slice(&bytes[..zero]);
        let mark = *bytes.get(zero + 1)?;
        *bytes = &bytes[zero + 2..];
        match mark {
            0xFF => out.push(0),
            1 => return Some(out),
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted<T: Copy + std::fmt::Debug>(values: &[T], put: impl Fn(T, &mut Vec<u8>)) {
        let keys: Vec<Vec<u8>> = values
            .iter()
            .map(|v| {
                let mut out = Vec::new();
                put(*v, &mut out);
                out
            })
            .collect();
        for (i, pair) in keys.windows(2).enumerate() {
            assert!(pair[0] < pair[1], "{:?} and {:?}", values[i], values[i + 1]);
            // An encoding that is the start of another would not say where it ends.
            assert!(!pair[1].starts_with(&pair[0]));
        }
    }

    #[test]
    fn integers_sort_and_come_back() {
        let values = [
            i64::MIN,
            i64::MIN + 1,
            -65537,
            -65536,
            -257,
            -256,
            -255,
            -2,
            -1,
            0,
            1,
            255,
            256,
            65535,
            i64::MAX,
        ];
        sorted(&values, put_int);
        for v in values {
            let mut out = Vec::new();
            put_int(v, &mut out);
            assert_eq!(take_int(&mut out.as_slice()), Some(v));
        }
        assert_eq!(take_int(&mut &[0x89u8, 1, 1, 1, 1, 1, 1, 1, 1, 1][..]), None);
        assert_eq!(take_int(&mut &[0x82u8, 1][..]), None);
        sorted(&[0, 1, 255, 256, u64::MAX], put_uint);
        let mut out = Vec::new();
        put_uint(u64::MAX, &mut out);
        assert_eq!(take_uint(&mut out.as_slice()), Some(u64::MAX));
        assert_eq!(take_uint(&mut &[9u8; 12][..]), None);
    }

    #[test]
    fn floats_sort_with_one_zero_and_one_nan() {
        sorted(
            &[
                f64::NEG_INFINITY,
                -1.5,
                -f64::MIN_POSITIVE,
                0.0,
                1e-300,
                1.5,
                f64::INFINITY,
                f64::NAN,
            ],
            put_float,
        );
        let key = |v| {
            let mut out = Vec::new();
            put_float(v, &mut out);
            out
        };
        assert_eq!(key(0.0), key(-0.0));
        assert_eq!(key(f64::NAN), key(-f64::NAN));
    }

    #[test]
    fn bytes_sort_with_their_zeros() {
        let values: [&[u8]; 7] = [b"", b"\0", b"\0\0", b"\0a", b"a", b"a\0b", b"ab"];
        sorted(&values, put_bytes);
        for v in values {
            let mut out = Vec::new();
            put_bytes(v, &mut out);
            out.push(9);
            let mut rest = out.as_slice();
            assert_eq!((take_bytes(&mut rest).as_deref(), rest), (Some(v), &[9u8][..]));
        }
        assert_eq!(take_bytes(&mut &b"ab"[..]), None);
        assert_eq!(take_bytes(&mut &b"a\0\x07"[..]), None);
    }

    #[test]
    fn a_descending_value_is_turned() {
        let key = |v: &[u8]| {
            let mut out = vec![VALUE];
            put_bytes(v, &mut out);
            invert(&mut out, 1);
            out
        };
        assert!(key(b"b") < key(b"ab") && key(b"ab") < key(b"a"));
    }
}
