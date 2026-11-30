//! Base64 with the standard alphabet and hexadecimal, as `encode()` and `decode()` write and read them: the original
//! took both from libraries.
//!
//! Base64 is written with or without its padding and read with it or without it. Reading refuses a byte outside
//! the alphabet, padding before the end or in a wrong amount, a length that leaves one symbol alone and a last
//! symbol whose unused bits are not zero.

use std::fmt;

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const PAD: u8 = b'=';
/// The value of each byte as a symbol of the alphabet, or `INVALID`.
const INVALID: u8 = 0xFF;
const DECODE: [u8; 256] = {
    let mut table = [INVALID; 256];
    let mut i = 0;
    while i < 64 {
        table[ALPHABET[i] as usize] = i as u8;
        i += 1;
    }
    table
};

/// Why a text is not base64 or hexadecimal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// A byte that is not a symbol, at its offset.
    InvalidByte(usize, u8),
    /// A length that leaves one symbol alone.
    InvalidLength(usize),
    /// A last symbol whose unused bits are not zero, at its offset.
    InvalidLastSymbol(usize, u8),
    /// Padding where there should be none, or a wrong amount of it.
    InvalidPadding,
    /// The output was too small for what was decoded.
    OutputSliceTooSmall,
    /// An odd number of hexadecimal digits.
    OddLength,
    /// A character that is not a hexadecimal digit, at its position.
    InvalidHexCharacter(char, usize),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidByte(offset, byte) => write!(f, "Invalid symbol {byte}, offset {offset}."),
            Self::InvalidLength(length) => write!(f, "Invalid input length: {length}."),
            Self::InvalidLastSymbol(offset, byte) => {
                write!(f, "Invalid last symbol {byte}, offset {offset}.")
            }
            Self::InvalidPadding => write!(f, "Invalid padding"),
            Self::OutputSliceTooSmall => write!(f, "Output slice too small"),
            Self::OddLength => write!(f, "Odd number of digits"),
            Self::InvalidHexCharacter(c, index) => {
                write!(f, "Invalid character {c:?} at position {index}")
            }
        }
    }
}

/// The base64 text of `bytes`, with padding when `pad`.
pub fn base64_encode(bytes: &[u8], pad: bool) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        let symbols = chunk.len() + 1;
        for i in 0..4 {
            if i < symbols {
                out.push(char::from(ALPHABET[((n >> (18 - 6 * i)) & 0x3F) as usize]));
            } else if pad {
                out.push(char::from(PAD));
            }
        }
    }
    out
}

/// The most bytes a base64 text of `length` bytes decodes to.
pub fn base64_decoded_len_estimate(length: usize) -> usize {
    length.div_ceil(4) * 3
}

/// The bytes of the base64 text `input`, padded or not.
pub fn base64_decode(input: &[u8]) -> Result<Vec<u8>, DecodeError> {
    let mut out = vec![0; base64_decoded_len_estimate(input.len())];
    let written = base64_decode_slice(input, &mut out)?;
    out.truncate(written);
    Ok(out)
}

/// Decodes the base64 text `input` into `out`: how many bytes were written.
pub fn base64_decode_slice(input: &[u8], out: &mut [u8]) -> Result<usize, DecodeError> {
    let symbols = input.iter().rposition(|&byte| byte != PAD).map_or(0, |last| last + 1);
    let padding = input.len() - symbols;
    if padding > 0 && (padding > 2 || !input.len().is_multiple_of(4)) {
        return Err(DecodeError::InvalidPadding);
    }
    if symbols % 4 == 1 {
        return Err(DecodeError::InvalidLength(symbols));
    }
    let needed = symbols / 4 * 3 + (symbols % 4).saturating_sub(1);
    if out.len() < needed {
        return Err(DecodeError::OutputSliceTooSmall);
    }
    let mut written = 0;
    for (index, chunk) in input[..symbols].chunks(4).enumerate() {
        let mut n = 0u32;
        for (i, &byte) in chunk.iter().enumerate() {
            let value = DECODE[usize::from(byte)];
            if value == INVALID {
                return Err(DecodeError::InvalidByte(index * 4 + i, byte));
            }
            n |= u32::from(value) << (18 - 6 * i);
        }
        let bytes = chunk.len() - 1;
        let unused = n & (0x00FF_FFFF >> (8 * bytes));
        if chunk.len() < 4 && unused != 0 {
            let last = index * 4 + chunk.len() - 1;
            return Err(DecodeError::InvalidLastSymbol(last, chunk[chunk.len() - 1]));
        }
        for i in 0..bytes {
            out[written] = (n >> (16 - 8 * i)) as u8;
            written += 1;
        }
    }
    Ok(written)
}

/// The value of a hexadecimal digit.
fn hex_digit(byte: u8, index: usize) -> Result<u8, DecodeError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(DecodeError::InvalidHexCharacter(char::from(byte), index)),
    }
}

/// The bytes of the hexadecimal text `input`.
pub fn hex_decode(input: &[u8]) -> Result<Vec<u8>, DecodeError> {
    let mut out = vec![0; input.len() / 2];
    hex_decode_to_slice(input, &mut out)?;
    Ok(out)
}

/// Decodes the hexadecimal text `input` into `out`, which must be half its length.
pub fn hex_decode_to_slice(input: &[u8], out: &mut [u8]) -> Result<(), DecodeError> {
    if !input.len().is_multiple_of(2) {
        return Err(DecodeError::OddLength);
    }
    if out.len() != input.len() / 2 {
        return Err(DecodeError::OutputSliceTooSmall);
    }
    for (index, (pair, byte)) in input.as_chunks::<2>().0.iter().zip(out.iter_mut()).enumerate() {
        *byte = (hex_digit(pair[0], 2 * index)? << 4) | hex_digit(pair[1], 2 * index + 1)?;
    }
    Ok(())
}
