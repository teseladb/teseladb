//! Base64 with the standard alphabet and padding (RFC 4648, section 4), for the column schema a file keeps in
//! its key-value metadata.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const INVALID: u8 = 0xFF;
const PAD: u8 = b'=';

/// The value of each byte of the alphabet, `INVALID` for every other byte.
const VALUES: [u8; 256] = {
    let mut values = [INVALID; 256];
    let mut i = 0;
    while i < ALPHABET.len() {
        values[ALPHABET[i] as usize] = i as u8;
        i += 1;
    }
    values
};

/// Why a text is not base64.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// The length is not a multiple of four.
    Length(usize),
    /// A byte outside the alphabet, or padding before the end, at this offset.
    Byte(usize),
    /// The last symbol carries bits that the padding says are not there.
    TrailingBits,
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::Length(len) => {
                write!(f, "a base64 text of {len} bytes is not a multiple of four")
            }
            DecodeError::Byte(at) => write!(f, "byte {at} is not base64"),
            DecodeError::TrailingBits => {
                write!(f, "the last base64 symbol has bits beyond the data")
            }
        }
    }
}

/// The text of `data`.
pub fn encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let symbols = chunk.len() + 1;
        for i in 0..4 {
            if i < symbols {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 0x3F) as usize] as char);
            } else {
                out.push(PAD as char);
            }
        }
    }
    out
}

/// The bytes of `text`, which must be padded and use only the standard alphabet.
pub fn decode(text: &str) -> Result<Vec<u8>, DecodeError> {
    let text = text.as_bytes();
    if !text.len().is_multiple_of(4) {
        return Err(DecodeError::Length(text.len()));
    }
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let quads = text.len() / 4;
    for (q, quad) in text.as_chunks::<4>().0.iter().enumerate() {
        let last = q + 1 == quads;
        let pads = if last { quad.iter().rev().take_while(|&&b| b == PAD).count() } else { 0 };
        if pads > 2 {
            return Err(DecodeError::Byte(q * 4 + 1));
        }
        let mut n = 0u32;
        for (i, &byte) in quad[..4 - pads].iter().enumerate() {
            let value = VALUES[byte as usize];
            if value == INVALID {
                return Err(DecodeError::Byte(q * 4 + i));
            }
            n |= u32::from(value) << (18 - 6 * i);
        }
        let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        let kept = 3 - pads;
        if bytes[kept..].iter().any(|&b| b != 0) {
            return Err(DecodeError::TrailingBits);
        }
        out.extend_from_slice(&bytes[..kept]);
    }
    Ok(out)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_test_vectors_of_the_rfc_encode_and_decode() {
        let vectors = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (plain, text) in vectors {
            assert_eq!(encode(plain.as_bytes()), text);
            assert_eq!(decode(text).unwrap(), plain.as_bytes());
        }
    }

    #[test]
    fn every_byte_value_goes_and_comes_back() {
        let data: Vec<u8> = (0..=255).chain((0..=255).rev()).collect();
        for len in 0..data.len() {
            assert_eq!(decode(&encode(&data[..len])).unwrap(), &data[..len]);
        }
    }

    #[test]
    fn a_text_that_is_not_base64_is_refused() {
        assert_eq!(decode("Zg="), Err(DecodeError::Length(3)));
        assert_eq!(decode("Z!=="), Err(DecodeError::Byte(1)));
        assert_eq!(decode("Zg==Zg=="), Err(DecodeError::Byte(2)));
        assert_eq!(decode("Z==="), Err(DecodeError::Byte(1)));
        assert_eq!(decode("Zh=="), Err(DecodeError::TrailingBits));
    }
}
