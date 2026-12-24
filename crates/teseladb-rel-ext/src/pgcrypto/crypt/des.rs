//! Passwords by DES, whose salt changes the cipher. Translated from contrib/pgcrypto/crypt-des.c of the reference (see
//! NOTICE).

use teseladb_rel_core::{Session, SqlResult};

use super::{DIGITS, invalid_salt};

const INITIAL: [u8; 64] = [
    58, 50, 42, 34, 26, 18, 10, 2, 60, 52, 44, 36, 28, 20, 12, 4, 62, 54, 46, 38, 30, 22, 14, 6,
    64, 56, 48, 40, 32, 24, 16, 8, 57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11, 3, 61,
    53, 45, 37, 29, 21, 13, 5, 63, 55, 47, 39, 31, 23, 15, 7,
];
const KEY: [u8; 56] = [
    57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35, 27, 19, 11, 3, 60,
    52, 44, 36, 63, 55, 47, 39, 31, 23, 15, 7, 62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37, 29,
    21, 13, 5, 28, 20, 12, 4,
];
const SHIFTS: [u8; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];
const COMPRESS: [u8; 48] = [
    14, 17, 11, 24, 1, 5, 3, 28, 15, 6, 21, 10, 23, 19, 12, 4, 26, 8, 16, 7, 27, 20, 13, 2, 41, 52,
    31, 37, 47, 55, 30, 40, 51, 45, 33, 48, 44, 49, 39, 56, 34, 53, 46, 42, 50, 36, 29, 32,
];
const MIX: [u8; 32] = [
    16, 7, 20, 21, 29, 12, 28, 17, 1, 15, 23, 26, 5, 18, 31, 10, 2, 8, 24, 14, 32, 27, 3, 9, 19,
    13, 30, 6, 22, 11, 4, 25,
];
const BOXES: [[u8; 64]; 8] = [
    [
        14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7, 0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12,
        11, 9, 5, 3, 8, 4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0, 15, 12, 8, 2, 4, 9,
        1, 7, 5, 11, 3, 14, 10, 0, 6, 13,
    ],
    [
        15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10, 3, 13, 4, 7, 15, 2, 8, 14, 12, 0, 1,
        10, 6, 9, 11, 5, 0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15, 13, 8, 10, 1, 3, 15,
        4, 2, 11, 6, 7, 12, 0, 5, 14, 9,
    ],
    [
        10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8, 13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5,
        14, 12, 11, 15, 1, 13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7, 1, 10, 13, 0, 6,
        9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12,
    ],
    [
        7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15, 13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2,
        12, 1, 10, 14, 9, 10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4, 3, 15, 0, 6, 10, 1,
        13, 8, 9, 4, 5, 11, 12, 7, 2, 14,
    ],
    [
        2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9, 14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15,
        10, 3, 9, 8, 6, 4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14, 11, 8, 12, 7, 1, 14,
        2, 13, 6, 15, 0, 9, 10, 4, 5, 3,
    ],
    [
        12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11, 10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13,
        14, 0, 11, 3, 8, 9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6, 4, 3, 2, 12, 9, 5,
        15, 10, 11, 14, 1, 7, 6, 0, 8, 13,
    ],
    [
        4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1, 13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5,
        12, 2, 15, 8, 6, 1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2, 6, 11, 13, 8, 1, 4,
        10, 7, 9, 5, 0, 15, 14, 2, 3, 12,
    ],
    [
        13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7, 1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6,
        11, 0, 14, 9, 2, 7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8, 2, 1, 14, 7, 4, 10,
        8, 13, 15, 12, 9, 0, 3, 5, 6, 11,
    ],
];

/// Takes the bits of a number of some width in the order of a table, which counts from 1 and from the highest.
fn permute(value: u64, width: u32, table: &[u8]) -> u64 {
    table.iter().fold(0, |out, at| out << 1 | (value >> (width - u32::from(*at)) & 1))
}

/// What each group of six bits gives after the boxes and the mix of their output.
fn boxes() -> [[u32; 64]; 8] {
    std::array::from_fn(|b| {
        std::array::from_fn(|i| {
            let at = (i & 0x20) | (i & 1) << 4 | (i >> 1 & 0xf);
            let four = u64::from(BOXES[b][at]) << (28 - 4 * b);
            permute(four, 32, &MIX) as u32
        })
    })
}

/// The cipher with a key: the halves of each subkey.
struct Des {
    boxes: [[u32; 64]; 8],
    subkeys: [[u32; 2]; 16],
}

/// The halves of 24 bits of a number of 48.
fn halves(value: u64) -> [u32; 2] {
    [(value >> 24) as u32, (value & 0xff_ffff) as u32]
}

impl Des {
    fn new(key: [u8; 8]) -> Des {
        let mut des = Des { boxes: boxes(), subkeys: [[0; 2]; 16] };
        des.set_key(key);
        des
    }

    fn set_key(&mut self, key: [u8; 8]) {
        const HALF: u64 = 0xfff_ffff;
        let key = permute(u64::from_be_bytes(key), 64, &KEY);
        let turn = |half: u64, by: u32| (half << by | half >> (28 - by)) & HALF;
        let mut by = 0;
        for (subkey, shift) in self.subkeys.iter_mut().zip(SHIFTS) {
            by += u32::from(shift);
            let turned = turn(key >> 28, by) << 28 | turn(key & HALF, by);
            *subkey = halves(permute(turned, 56, &COMPRESS));
        }
    }

    /// Encrypts a block some times.
    fn encrypt(&self, s: &mut Session, block: u64, salt: u32, times: u32) -> SqlResult<u64> {
        // The first bit of the salt changes the first of each half.
        let salt = salt.reverse_bits() >> 8;
        let start = permute(block, 64, &INITIAL);
        let (mut l, mut r) = ((start >> 32) as u32, start as u32);
        for _ in 0..times {
            s.check()?;
            for [left, right] in self.subkeys {
                let mut high = (r & 1) << 23
                    | (r & 0xf800_0000) >> 9
                    | (r & 0x1f80_0000) >> 11
                    | (r & 0x01f8_0000) >> 13
                    | (r & 0x001f_8000) >> 15;
                let mut low = (r & 0x0001_f800) << 7
                    | (r & 0x0000_1f80) << 5
                    | (r & 0x0000_01f8) << 3
                    | (r & 0x0000_001f) << 1
                    | r >> 31;
                let swapped = (high ^ low) & salt;
                high ^= swapped ^ left;
                low ^= swapped ^ right;
                let mut mixed = 0;
                for i in 0..4 {
                    let shift = 18 - 6 * i as u32;
                    mixed |= self.boxes[i][(high >> shift & 0x3f) as usize];
                    mixed |= self.boxes[i + 4][(low >> shift & 0x3f) as usize];
                }
                (l, r) = (r, mixed ^ l);
            }
            (l, r) = (r, l);
        }
        let end = u64::from(l) << 32 | u64::from(r);
        // The last order undoes the first one.
        Ok(INITIAL
            .iter()
            .enumerate()
            .fold(0, |out, (i, at)| out | (end >> (63 - i) & 1) << (64 - u32::from(*at))))
    }
}

/// The value of a digit; any other byte is worth nothing.
fn digit(b: u8) -> u32 {
    match b {
        b'a'..=b'z' => u32::from(b - b'a') + 38,
        b'A'..=b'Z' => u32::from(b - b'A') + 12,
        b'.'..=b'9' => u32::from(b - b'.'),
        _ => 0,
    }
}

fn number(digits: &[u8]) -> u32 {
    digits.iter().rev().fold(0, |n, b| n << 6 | digit(*b))
}

/// The password with a salt, or with one that starts by a line, which says the rounds and uses the whole password. `None`
/// for one of no rounds.
pub(super) fn crypt(
    s: &mut Session,
    password: &[u8],
    setting: &[u8],
) -> SqlResult<Option<Vec<u8>>> {
    let (first, rest) = password.split_at(password.len().min(8));
    let mut key = [0; 8];
    key.iter_mut().zip(first).for_each(|(k, b)| *k = b << 1);
    let mut des = Des::new(key);
    let (mut out, salt, times) = if setting.first() == Some(&b'_') {
        let start = setting.get(..9).ok_or_else(invalid_salt)?;
        for eight in rest.chunks(8) {
            key = des.encrypt(s, u64::from_be_bytes(key), 0, 1)?.to_be_bytes();
            key.iter_mut().zip(eight).for_each(|(k, b)| *k ^= b << 1);
            des.set_key(key);
        }
        (start.to_vec(), number(&start[5..]), number(&start[1..5]))
    } else {
        let start = setting.get(..2).ok_or_else(invalid_salt)?;
        (start.to_vec(), number(start), 25)
    };
    if times == 0 {
        return Ok(None);
    }
    let made = des.encrypt(s, 0, salt, times)?;
    // Eleven digits, the highest first, with two bits of nothing after the last.
    let digits = (0..11).rev().map(|i| (u128::from(made) << 2 >> (6 * i) & 0x3f) as usize);
    out.extend(digits.map(|i| DIGITS[i]));
    Ok(Some(out))
}
