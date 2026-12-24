//! The compression the reference has had since the beginning: a control byte for eight items, each a literal or a copy
//! of up to 273 bytes from the last 4 KiB. It gives the same bytes as the reference for the same input.

const HISTORY: usize = 4096;
const MAX_MATCH: usize = 273;
const MAX_DISTANCE: usize = 0x0FFF;
/// Below this size it does not try.
const MIN_INPUT: usize = 32;
/// The part of the size, in hundredths, that has to go.
const MIN_RATE: usize = 25;
/// Where it gives up when nothing has repeated yet.
const FIRST_SUCCESS: usize = 1024;
/// The length of a copy that is good enough at the first try, and what each try takes from it, in hundredths.
const GOOD_MATCH: usize = 128;
const GOOD_DROP: usize = 10;

#[derive(Clone, Copy, Default)]
struct Entry {
    next: u16,
    prev: u16,
    bucket: u16,
    at: u32,
}

/// The last places of the input with each hash. The entry 0 is none.
struct History<'a> {
    input: &'a [u8],
    starts: Vec<u16>,
    entries: Vec<Entry>,
    next: usize,
    recycle: bool,
}

impl<'a> History<'a> {
    fn new(input: &'a [u8]) -> History<'a> {
        let buckets = match input.len() {
            0..128 => 512,
            128..256 => 1024,
            256..512 => 2048,
            512..1024 => 4096,
            _ => 8192,
        };
        let entries = vec![Entry::default(); HISTORY + 1];
        History { input, starts: vec![0; buckets], entries, next: 1, recycle: false }
    }

    /// The bytes count with their sign, as the reference reads them.
    fn bucket(&self, at: usize) -> usize {
        let byte = |i: usize| i32::from(self.input[at + i] as i8);
        let hash = if self.input.len() - at < 4 {
            byte(0)
        } else {
            (byte(0) << 6) ^ (byte(1) << 4) ^ (byte(2) << 2) ^ byte(3)
        };
        hash as usize & (self.starts.len() - 1)
    }

    fn add(&mut self, at: usize) {
        let bucket = self.bucket(at);
        let me = self.next;
        if self.recycle {
            let old = self.entries[me];
            if old.prev == 0 {
                self.starts[usize::from(old.bucket)] = old.next;
            } else {
                self.entries[usize::from(old.prev)].next = old.next;
            }
            if old.next != 0 {
                self.entries[usize::from(old.next)].prev = old.prev;
            }
        }
        let head = self.starts[bucket];
        self.entries[me] = Entry { next: head, prev: 0, bucket: bucket as u16, at: at as u32 };
        self.entries[usize::from(head)].prev = me as u16;
        self.starts[bucket] = me as u16;
        self.next += 1;
        if self.next > HISTORY {
            self.next = 1;
            self.recycle = true;
        }
    }

    /// The length and the distance of the best copy for what comes at a place.
    fn find(&self, at: usize) -> Option<(usize, usize)> {
        let (mut length, mut distance, mut good) = (0, 0, GOOD_MATCH);
        let mut entry = self.starts[self.bucket(at)];
        while entry != 0 {
            let Entry { next, at: from, .. } = self.entries[usize::from(entry)];
            let away = at - from as usize;
            if away >= MAX_DISTANCE {
                break;
            }
            let pairs = self.input[at..].iter().zip(&self.input[from as usize..]).take(MAX_MATCH);
            let same = pairs.take_while(|(a, b)| a == b).count();
            if same > length {
                (length, distance) = (same, away);
            }
            entry = next;
            if entry != 0 {
                if length >= good {
                    break;
                }
                good -= good * GOOD_DROP / 100;
            }
        }
        (length > 2).then_some((length, distance))
    }
}

/// The bytes compressed, or `None` when a quarter of them does not go.
pub fn compress(input: &[u8]) -> Option<Vec<u8>> {
    if input.len() < MIN_INPUT {
        return None;
    }
    let limit = input.len() * (100 - MIN_RATE) / 100;
    let mut history = History::new(input);
    let mut out = Vec::with_capacity(limit + 4);
    let (mut control, mut bit) = (0, 0u8);
    let (mut at, mut found) = (0, false);
    while at < input.len() {
        if out.len() >= limit || !found && out.len() >= FIRST_SUCCESS {
            return None;
        }
        if bit == 0 {
            control = out.len();
            out.push(0);
            bit = 1;
        }
        let end = match history.find(at) {
            Some((length, distance)) => {
                found = true;
                out[control] |= bit;
                let high = (distance >> 4) as u8 & 0xF0;
                if length > 17 {
                    out.extend([high | 0x0F, distance as u8, (length - 18) as u8]);
                } else {
                    out.extend([high | (length - 3) as u8, distance as u8]);
                }
                at + length
            }
            None => {
                out.push(input[at]);
                at + 1
            }
        };
        bit <<= 1;
        (at..end).for_each(|at| history.add(at));
        at = end;
    }
    (out.len() < limit).then_some(out)
}

/// The `size` bytes it was; `None` when the bytes are damaged.
pub fn decompress(mut input: &[u8], size: usize) -> Option<Vec<u8>> {
    let mut out: Vec<u8> = Vec::with_capacity(size.min(input.len().saturating_mul(MAX_MATCH)));
    while let Some((control, rest)) = input.split_first() {
        input = rest;
        for bit in 0..8 {
            if input.is_empty() || out.len() >= size {
                break;
            }
            if control >> bit & 1 == 0 {
                out.push(input[0]);
                input = &input[1..];
                continue;
            }
            let ([a, b], rest) = input.split_first_chunk::<2>()?;
            input = rest;
            let mut length = usize::from(a & 0x0F) + 3;
            let distance = usize::from(a & 0xF0) << 4 | usize::from(*b);
            if length == 18 {
                let (more, rest) = input.split_first()?;
                input = rest;
                length += usize::from(*more);
            }
            let start = out.len().checked_sub(distance).filter(|_| distance > 0)?;
            for i in start..start + length.min(size - out.len()) {
                out.push(out[i]);
            }
        }
        if out.len() >= size {
            break;
        }
    }
    (out.len() == size && input.is_empty()).then_some(out)
}
