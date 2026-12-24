//! Numbers written in salts and in options.

/// Reads a number as the C library does: spaces, a sign and digits; its low 32 bits are the number.
pub(super) fn read_number(text: &[u8]) -> (i32, &[u8]) {
    let blank = |b: &u8| b.is_ascii_whitespace() || *b == 0x0b;
    let start = text.iter().take_while(|b| blank(b)).count();
    let sign = text.get(start).filter(|b| matches!(b, b'-' | b'+'));
    let start = start + usize::from(sign.is_some());
    let digits = text[start..].iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return (0, text);
    }
    let negative = sign == Some(&b'-');
    let number = text[start..start + digits].iter().fold(0i64, |n, b| {
        let digit = i64::from(b - b'0');
        let digit = if negative { -digit } else { digit };
        n.saturating_mul(10).saturating_add(digit)
    });
    (number as i32, &text[start + digits..])
}

#[cfg(test)]
mod tests {
    use super::read_number;

    #[test]
    fn a_number_is_read_as_the_c_library_does() {
        assert_eq!(read_number(b"1400$x"), (1400, &b"$x"[..]));
        assert_eq!(read_number(b" \t-12$"), (-12, &b"$"[..]));
        assert_eq!(read_number(b"+$"), (0, &b"+$"[..]));
        assert_eq!(read_number(b"99999999999999999999$"), (-1, &b"$"[..]));
        assert_eq!(read_number(b"-99999999999999999999$"), (0, &b"$"[..]));
        assert_eq!(read_number(b"4294967297$"), (1, &b"$"[..]));
    }
}
