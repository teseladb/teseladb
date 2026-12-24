//! Blowfish, for the ciphers of that name and for the passwords of bcrypt.

use super::blowfish_tables::{BOXES, SUBKEYS};

/// The subkeys: one for each round and two more.
pub(super) type Subkeys = [u32; 18];

/// The state that a key makes.
#[derive(Clone)]
pub(super) struct Blowfish {
    boxes: Box<[[u32; 256]; 4]>,
    subkeys: Subkeys,
}

impl Blowfish {
    /// The state that no key has changed.
    pub(super) fn initial() -> Blowfish {
        Blowfish { boxes: Box::new(BOXES), subkeys: SUBKEYS }
    }

    /// The state of a key, whose bytes are used over and over. It cannot be empty.
    pub(super) fn new(key: &[u8]) -> Blowfish {
        let mut state = Blowfish::initial();
        let mut bytes = key.iter().cycle();
        let mut word = || (0..4).fold(0, |w, _| w << 8 | bytes.next().map_or(0, |b| u32::from(*b)));
        state.mix(&std::array::from_fn(|_| word()));
        state.expand([0; 4]);
        state
    }

    /// Changes the subkeys by some words.
    pub(super) fn mix(&mut self, words: &Subkeys) {
        self.subkeys.iter_mut().zip(words).for_each(|(subkey, word)| *subkey ^= word);
    }

    /// Replaces the subkeys and the boxes by what they encrypt, changed by a salt.
    pub(super) fn expand(&mut self, salt: [u32; 4]) {
        let (mut l, mut r, mut half) = (0, 0, 0);
        let mut next = |state: &Blowfish| {
            (l, r) = state.encrypt(l ^ salt[half], r ^ salt[half + 1]);
            half ^= 2;
            (l, r)
        };
        for i in (0..self.subkeys.len()).step_by(2) {
            (self.subkeys[i], self.subkeys[i + 1]) = next(self);
        }
        for b in 0..self.boxes.len() {
            for i in (0..256).step_by(2) {
                (self.boxes[b][i], self.boxes[b][i + 1]) = next(self);
            }
        }
    }

    fn round(&self, half: u32) -> u32 {
        let [a, b, c, d] = half.to_be_bytes().map(usize::from);
        let boxes = &self.boxes;
        (boxes[0][a].wrapping_add(boxes[1][b]) ^ boxes[2][c]).wrapping_add(boxes[3][d])
    }

    /// Encrypts the halves of a block.
    pub(super) fn encrypt(&self, mut l: u32, mut r: u32) -> (u32, u32) {
        for subkeys in self.subkeys[..16].as_chunks::<2>().0 {
            l ^= subkeys[0];
            r ^= self.round(l) ^ subkeys[1];
            l ^= self.round(r);
        }
        (r ^ self.subkeys[17], l ^ self.subkeys[16])
    }

    /// Decrypts them.
    pub(super) fn decrypt(&self, mut l: u32, mut r: u32) -> (u32, u32) {
        for subkeys in self.subkeys[2..].as_chunks::<2>().0.iter().rev() {
            l ^= subkeys[1];
            r ^= self.round(l) ^ subkeys[0];
            l ^= self.round(r);
        }
        (r ^ self.subkeys[0], l ^ self.subkeys[1])
    }
}
