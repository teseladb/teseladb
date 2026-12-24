//! What the stemmers do to a word. Translated from backend/snowball/libstemmer/utilities.c of the reference (see NOTICE).

/// A stemmer asked for a part of the word that is not in it. The word stays as it was then.
#[derive(Debug)]
pub struct Broken;

/// Whether a step of a stemmer applied.
pub type Stem = Result<bool, Broken>;

/// A suffix or a prefix: its text, how far the longest one inside it is, its number and the condition it has.
pub struct Among(pub &'static str, pub i32, pub i32, pub i32);

/// A word with a cursor and with the part that a step works on.
#[derive(Debug, Default)]
pub struct Word {
    /// Its bytes.
    pub p: Vec<u8>,
    /// The cursor.
    pub c: i32,
    /// The end.
    pub l: i32,
    /// The start, going backwards.
    pub lb: i32,
    /// Where the part starts.
    pub bra: i32,
    /// Where the part ends.
    pub ket: i32,
}

/// Whether a character is in a set, which has a bit for each one from `min`.
fn member(set: &[u8], min: i32, max: i32, ch: i32) -> bool {
    if ch > max || ch < min {
        return false;
    }
    let at = ch - min;
    set[(at >> 3) as usize] & (1 << (at & 7)) != 0
}

impl Word {
    /// A word with the cursor at its start.
    pub fn new(text: &[u8]) -> Word {
        Word { p: text.to_vec(), l: text.len() as i32, ket: text.len() as i32, ..Word::default() }
    }

    /// What it is now.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.p[..self.l as usize]).into_owned()
    }

    /// The byte at a place.
    pub fn at(&self, place: i32) -> u8 {
        self.p.get(place as usize).copied().unwrap_or(0)
    }

    /// The place some characters after the cursor, or -1.
    pub fn skip(&self, n: i32) -> i32 {
        let mut c = self.c;
        for _ in 0..n {
            if c >= self.l {
                return -1;
            }
            c += 1;
            if self.at(c - 1) >= 0xc0 {
                while c < self.l && (0x80..0xc0).contains(&self.at(c)) {
                    c += 1;
                }
            }
        }
        c
    }

    /// The place some characters before the cursor, or -1.
    pub fn skip_back(&self, n: i32) -> i32 {
        let mut c = self.c;
        for _ in 0..n {
            if c <= self.lb {
                return -1;
            }
            c -= 1;
            if self.at(c) >= 0x80 {
                while c > self.lb && self.at(c) < 0xc0 {
                    c -= 1;
                }
            }
        }
        c
    }

    /// The character at the cursor and how many bytes it has, which are 0 at the end.
    fn character(&self) -> (i32, i32) {
        let (mut c, l) = (self.c, self.l);
        if c >= l {
            return (0, 0);
        }
        let mut next = || {
            c += 1;
            (i32::from(self.at(c - 1)), c == l)
        };
        let (b0, end) = next();
        if b0 < 0xc0 || end {
            return (b0, 1);
        }
        let (b1, end) = next();
        let b1 = b1 & 0x3f;
        if b0 < 0xe0 || end {
            return ((b0 & 0x1f) << 6 | b1, 2);
        }
        let (b2, end) = next();
        let b2 = b2 & 0x3f;
        if b0 < 0xf0 || end {
            return ((b0 & 0xf) << 12 | b1 << 6 | b2, 3);
        }
        let (b3, _) = next();
        ((b0 & 7) << 18 | b1 << 12 | b2 << 6 | (b3 & 0x3f), 4)
    }

    /// The character before the cursor and how many bytes it has, which are 0 at the start.
    fn character_back(&self) -> (i32, i32) {
        let (mut c, lb) = (self.c, self.lb);
        if c <= lb {
            return (0, 0);
        }
        let mut before = || {
            c -= 1;
            (i32::from(self.at(c)), c == lb)
        };
        let (b, end) = before();
        if b < 0x80 || end {
            return (b, 1);
        }
        let mut a = b & 0x3f;
        let (b, end) = before();
        if b >= 0xc0 || end {
            return ((b & 0x1f) << 6 | a, 2);
        }
        a |= (b & 0x3f) << 6;
        let (b, end) = before();
        if b >= 0xe0 || end {
            return ((b & 0xf) << 12 | a, 3);
        }
        let (first, _) = before();
        ((first & 7) << 18 | (b & 0x3f) << 12 | a, 4)
    }

    /// Goes over a character of a set, or over all those there are. It gives 0, or what it stopped at: the bytes of the
    /// character, or -1 at the end.
    pub fn inside(&mut self, set: &[u8], min: i32, max: i32, repeat: bool) -> i32 {
        self.go(set, min, max, repeat, true)
    }

    /// The same with the characters that are not in the set.
    pub fn outside(&mut self, set: &[u8], min: i32, max: i32, repeat: bool) -> i32 {
        self.go(set, min, max, repeat, false)
    }

    /// `inside` going backwards.
    pub fn inside_back(&mut self, set: &[u8], min: i32, max: i32, repeat: bool) -> i32 {
        self.go_back(set, min, max, repeat, true)
    }

    /// `outside` going backwards.
    pub fn outside_back(&mut self, set: &[u8], min: i32, max: i32, repeat: bool) -> i32 {
        self.go_back(set, min, max, repeat, false)
    }

    fn go(&mut self, set: &[u8], min: i32, max: i32, repeat: bool, wanted: bool) -> i32 {
        loop {
            let (ch, width) = self.character();
            if width == 0 {
                return -1;
            }
            if member(set, min, max, ch) != wanted {
                return width;
            }
            self.c += width;
            if !repeat {
                return 0;
            }
        }
    }

    fn go_back(&mut self, set: &[u8], min: i32, max: i32, repeat: bool, wanted: bool) -> i32 {
        loop {
            let (ch, width) = self.character_back();
            if width == 0 {
                return -1;
            }
            if member(set, min, max, ch) != wanted {
                return width;
            }
            self.c -= width;
            if !repeat {
                return 0;
            }
        }
    }

    /// Goes over a text if it is at the cursor.
    pub fn starts(&mut self, text: impl AsRef<[u8]>) -> bool {
        let text = text.as_ref();
        let rest = self.p.get(self.c as usize..self.l as usize).unwrap_or_default();
        let found = rest.starts_with(text);
        self.c += if found { text.len() as i32 } else { 0 };
        found
    }

    /// Goes back over a text if it is before the cursor.
    pub fn ends(&mut self, text: impl AsRef<[u8]>) -> bool {
        let text = text.as_ref();
        let before = self.p.get(self.lb as usize..self.c as usize).unwrap_or_default();
        let found = before.ends_with(text);
        self.c -= if found { text.len() as i32 } else { 0 };
        found
    }

    /// Goes over the longest text of a table that is at the cursor, and gives its number or 0.
    pub fn among(&mut self, table: &[Among]) -> i32 {
        self.among_if(table, &mut |_, _| Ok(true))
    }

    /// The same, asking for the conditions of the texts that have one.
    pub fn among_if(
        &mut self,
        table: &[Among],
        test: &mut dyn FnMut(&mut Word, i32) -> Stem,
    ) -> i32 {
        let c = self.c;
        let rest = self.p.get(c as usize..self.l as usize).unwrap_or_default();
        let after = table.partition_point(|a| a.0.as_bytes() <= rest);
        self.longest(table, after, test, |z, text| {
            let end = c + text.len() as i32;
            let rest = z.p.get(c as usize..z.l as usize).unwrap_or_default();
            rest.starts_with(text).then_some(end)
        })
    }

    /// `among` with the texts before the cursor.
    pub fn among_back(&mut self, table: &[Among]) -> i32 {
        self.among_back_if(table, &mut |_, _| Ok(true))
    }

    /// `among_if` with the texts before the cursor.
    pub fn among_back_if(
        &mut self,
        table: &[Among],
        test: &mut dyn FnMut(&mut Word, i32) -> Stem,
    ) -> i32 {
        let c = self.c;
        let before = self.p.get(self.lb as usize..c as usize).unwrap_or_default();
        let after = table.partition_point(|a| a.0.bytes().rev().le(before.iter().rev().copied()));
        self.longest(table, after, test, |z, text| {
            let before = z.p.get(z.lb as usize..c as usize).unwrap_or_default();
            before.ends_with(text).then_some(c - text.len() as i32)
        })
    }

    /// The table is in the order of the texts, so the longest one is the last that is not after the word or one inside it.
    fn longest(
        &mut self,
        table: &[Among],
        after: usize,
        test: &mut dyn FnMut(&mut Word, i32) -> Stem,
        fits: impl Fn(&Word, &[u8]) -> Option<i32>,
    ) -> i32 {
        let Some(mut place) = after.checked_sub(1) else { return 0 };
        loop {
            let Among(text, up, result, function) = &table[place];
            if let Some(end) = fits(self, text.as_bytes()) {
                self.c = end;
                if *function == 0 {
                    return *result;
                }
                if test(self, *function).unwrap_or(true) {
                    self.c = end;
                    return *result;
                }
            }
            if *up == 0 {
                return 0;
            }
            place = place.wrapping_add_signed(*up as isize);
        }
    }

    fn put(&mut self, start: i32, end: i32, text: &[u8]) {
        self.p.splice(start as usize..end as usize, text.iter().copied());
        let adjustment = text.len() as i32 - (end - start);
        if adjustment != 0 {
            self.l += adjustment;
            if self.c >= end {
                self.c += adjustment;
            } else if self.c > start {
                self.c = start;
            }
        }
    }

    fn check(&self) -> Result<(), Broken> {
        let valid = 0 <= self.bra
            && self.bra <= self.ket
            && self.ket <= self.l
            && self.l as usize <= self.p.len();
        if valid { Ok(()) } else { Err(Broken) }
    }

    /// Puts a text in the place of the part.
    pub fn replace(&mut self, text: &str) -> Result<(), Broken> {
        self.check()?;
        self.put(self.bra, self.ket, text.as_bytes());
        self.ket = self.bra + text.len() as i32;
        Ok(())
    }

    /// Takes the part out.
    pub fn delete(&mut self) -> Result<(), Broken> {
        self.replace("")
    }

    /// Puts a text in the place of another part.
    pub fn insert(&mut self, start: i32, end: i32, text: impl AsRef<[u8]>) -> Result<(), Broken> {
        let text = text.as_ref();
        self.put(start, end, text);
        if start <= self.ket {
            let adjustment = text.len() as i32 - (end - start);
            self.ket += adjustment;
            self.bra += if start <= self.bra { adjustment } else { 0 };
        }
        Ok(())
    }

    /// Copies the part.
    pub fn copy_slice(&self, into: &mut Vec<u8>) -> Result<(), Broken> {
        self.check()?;
        into.clear();
        into.extend_from_slice(&self.p[self.bra as usize..self.ket as usize]);
        Ok(())
    }

    /// How many characters it has.
    pub fn chars(&self) -> i32 {
        self.p.iter().filter(|b| !(0x80..0xc0).contains(*b)).count() as i32
    }
}
