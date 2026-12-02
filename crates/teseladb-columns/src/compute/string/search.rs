//! The search of a run of bytes inside another.
//!
//! Where the processor compares sixteen bytes at once, two bytes of the needle that are rare in text are looked
//! for at their distance in the haystack, sixteen places at a time, and the needle is compared only where both are
//! (Muła, "SIMD-friendly algorithms for substring searching", 2016). A haystack too short for a block is walked
//! place by place.
//!
//! Everywhere else, and when the pair is found too often where the needle is not, the search is by the two-way
//! method (Crochemore and Perrin, "Two-way string-matching", Journal of the ACM, 1991). The needle is cut in two
//! where its local period is its whole period. The right part is compared from the cut to the right and then the
//! left part from the cut to the left, and a mismatch moves the needle by more than one place: by where the right
//! part failed, or by the period of the needle. Its time is linear in the two lengths, so the search always is.

/// The bytes of a needle among which the pair is chosen: a block starts no further into the needle.
const PAIR_WINDOW: usize = 64;

/// How common each byte is taken to be in text, from the rarest: the space, then the small letters by how often
/// English writes them, the digits, the usual punctuation and the bytes of the characters past ASCII, the
/// capitals, the rest of the punctuation and the control bytes.
const fn commonness() -> [u8; 256] {
    let mut common = [20_u8; 256];
    let mut byte = 0x21;
    while byte < 0x7f {
        common[byte] = 50;
        byte += 1;
    }
    let usual = b".,-_'\"/:;()";
    let mut at = 0;
    while at < usual.len() {
        common[usual[at] as usize] = 110;
        at += 1;
    }
    let mut digit = b'0';
    while digit <= b'9' {
        common[digit as usize] = 115;
        digit += 1;
    }
    let by_use = b"etaoinshrdlcumwfgypbvkjxqz";
    let mut place = 0;
    while place < by_use.len() {
        let small = 250 - 4 * place as u8;
        common[by_use[place] as usize] = small;
        common[by_use[place].to_ascii_uppercase() as usize] = small / 3;
        place += 1;
    }
    let mut high = 0x80;
    while high < 0x100 {
        common[high] = if high < 0xc0 { 110 } else { 90 };
        high += 1;
    }
    common[b' ' as usize] = 255;
    common[b'\n' as usize] = 180;
    common[b'\t' as usize] = 100;
    common[b'\r' as usize] = 100;
    common
}

static COMMON: [u8; 256] = commonness();

/// The places of the two rarest bytes among the first of a needle of two bytes or more, the lower place first.
/// The second is a byte other than the first when the needle has one.
fn rare_pair(needle: &[u8]) -> (usize, usize) {
    let window = &needle[..needle.len().min(PAIR_WINDOW)];
    let rarest = |skip: Option<usize>| {
        let other = |place: &usize| skip.is_none_or(|skip| window[*place] != window[skip]);
        (0..window.len()).filter(other).min_by_key(|place| COMMON[usize::from(window[*place])])
    };
    let first = rarest(None).unwrap_or(0);
    let second = rarest(Some(first)).unwrap_or(if first == 0 { 1 } else { first - 1 });
    (first.min(second), first.max(second))
}

/// The bit that tells a small ASCII letter from its capital.
const CASE_BIT: u8 = 0x20;

/// What is worked out of a needle to look for it in many haystacks. The needle goes with it to each search.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Prepared {
    /// Where the needle is cut: the length of its left part.
    cut: usize,
    /// What the needle moves by after its right part matched and its left part did not.
    shift: usize,
    /// Whether the whole needle repeats with the period `shift`: then what matched before the move is remembered.
    periodic: bool,
    /// The places of the two bytes of the needle that are looked for sixteen at a time.
    pair: (usize, usize),
    /// Three places spread over the first bytes of the needle: where the pair is found, the bytes there say
    /// whether the needle is worth comparing.
    spread: [usize; 3],
    /// Whether an ASCII letter of the haystack is the same in either case. The needle is then in small letters.
    folded: bool,
}

/// The first place, the middle one and the last among the first bytes of a needle.
fn spread_over(len: usize) -> [usize; 3] {
    let last = len.min(PAIR_WINDOW).saturating_sub(1);
    [0, last / 2, last]
}

/// Whether two runs of bytes of one length are the same, eight bytes at a time: for the few bytes of a needle
/// this is done before a call to the comparison of the library would return.
#[inline(always)]
fn same_bytes(left: &[u8], right: &[u8]) -> bool {
    const WORD: usize = 8;
    let word = |bytes: &[u8], at: usize| {
        let mut chunk = [0_u8; WORD];
        chunk.copy_from_slice(&bytes[at..at + WORD]);
        u64::from_ne_bytes(chunk)
    };
    let len = left.len();
    if len != right.len() {
        return false;
    }
    if len < WORD {
        return left.iter().zip(right).all(|(a, b)| a == b);
    }
    // Whole words from the start, and the last word, which may share bytes with the one before it.
    let mut at = 0;
    while at + WORD <= len {
        if word(left, at) != word(right, at) {
            return false;
        }
        at += WORD;
    }
    word(left, len - WORD) == word(right, len - WORD)
}

/// A needle made ready to be looked for in many haystacks.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Finder<'n> {
    needle: &'n [u8],
    prepared: Prepared,
}

/// The start of the greatest suffix of a needle and its period, by the order of the bytes or by its reverse.
fn greatest_suffix(needle: &[u8], reversed: bool) -> (usize, usize) {
    let (mut start, mut candidate, mut matched, mut period) = (0, 1, 0, 1);
    while candidate + matched < needle.len() {
        let (new, old) = (needle[candidate + matched], needle[start + matched]);
        let smaller = if reversed { new > old } else { new < old };
        if smaller {
            // The candidate is a smaller suffix: what was compared is a period of the greatest so far.
            candidate += matched + 1;
            matched = 0;
            period = candidate - start;
        } else if new == old {
            if matched + 1 == period {
                candidate += period;
                matched = 0;
            } else {
                matched += 1;
            }
        } else {
            start = candidate;
            candidate += 1;
            matched = 0;
            period = 1;
        }
    }
    (start, period)
}

impl<'n> Finder<'n> {
    /// Makes a needle ready.
    pub(crate) fn new(needle: &'n [u8]) -> Self {
        Self { needle, prepared: Prepared::new(needle, false) }
    }

    /// Where the needle first is in a haystack.
    #[inline]
    pub(crate) fn find(&self, haystack: &[u8]) -> Option<usize> {
        self.prepared.find(self.needle, haystack)
    }
}

impl Prepared {
    /// Works out what the search of a needle needs. With `folded`, the needle is in small letters and an ASCII
    /// letter of a haystack is the same in either case.
    pub(crate) fn new(needle: &[u8], folded: bool) -> Self {
        let (forward, backward) = (greatest_suffix(needle, false), greatest_suffix(needle, true));
        let (cut, period) = if forward.0 > backward.0 { forward } else { backward };
        // The needle has that period when its left part is the end of a repetition of it.
        let periodic =
            cut + period <= needle.len() && needle[..cut] == needle[period..period + cut];
        let shift = if periodic { period } else { cut.max(needle.len() - cut) + 1 };
        let pair = if needle.len() < 2 { (0, 0) } else { rare_pair(needle) };
        Self { cut, shift, periodic, pair, spread: spread_over(needle.len()), folded }
    }

    /// Whether a byte of a haystack is a byte of the needle.
    #[inline(always)]
    fn same(&self, in_haystack: u8, in_needle: u8) -> bool {
        if self.folded {
            in_haystack.to_ascii_lowercase() == in_needle
        } else {
            in_haystack == in_needle
        }
    }

    /// Whether a window of a haystack, as long as the needle, is the needle.
    #[inline(always)]
    fn is_at(&self, needle: &[u8], window: &[u8]) -> bool {
        if self.folded { window.eq_ignore_ascii_case(needle) } else { same_bytes(window, needle) }
    }

    /// Where the needle these were worked out of first is in a haystack.
    #[inline]
    pub(crate) fn find(&self, needle: &[u8], haystack: &[u8]) -> Option<usize> {
        match needle {
            [] => Some(0),
            [byte] if !self.folded => find_byte(*byte, haystack),
            [byte] => haystack.iter().position(|candidate| candidate.to_ascii_lowercase() == *byte),
            _ if haystack.len() < needle.len() => None,
            _ => self.find_longer(needle, haystack),
        }
    }

    /// Where a needle of two bytes or more first is in a haystack no shorter than it, by the two-way method,
    /// when no start before `from` is a match.
    fn find_two_way(&self, needle: &[u8], haystack: &[u8], from: usize) -> Option<usize> {
        let (mut at, mut remembered) = (from, 0);
        while at + needle.len() <= haystack.len() {
            let window = &haystack[at..at + needle.len()];
            let mut right = self.cut.max(remembered);
            while right < needle.len() && self.same(window[right], needle[right]) {
                right += 1;
            }
            if right < needle.len() {
                at += right - self.cut + 1;
                remembered = 0;
                continue;
            }
            let mut left = self.cut;
            while left > remembered && self.same(window[left - 1], needle[left - 1]) {
                left -= 1;
            }
            if left <= remembered {
                return Some(at);
            }
            at += self.shift;
            // After a move by the period, the start of the needle is known to match.
            remembered = if self.periodic { needle.len() - self.shift } else { 0 };
        }
        None
    }
}

/// Sixteen bytes compared at once with the vector instructions every processor of the architecture has.
#[cfg(all(target_arch = "aarch64", not(miri)))]
mod block {
    use core::arch::aarch64::{
        uint8x16_t, vandq_u8, vceqq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vorrq_u8,
        vreinterpret_u64_u8, vreinterpretq_u16_u8, vshrn_n_u16,
    };

    #[cfg(not(target_feature = "neon"))]
    compile_error!("the search by blocks needs NEON, which every aarch64 target of the node has");

    /// The bits each byte of a block has in a mask.
    pub(super) const BITS: u32 = 4;

    /// A byte in the sixteen places of a block.
    #[derive(Clone, Copy)]
    pub(super) struct Splat(uint8x16_t);

    impl Splat {
        pub(super) fn new(byte: u8) -> Self {
            // SAFETY: the build is for a processor with NEON, or the module would not compile.
            Self(unsafe { vdupq_n_u8(byte) })
        }
    }

    /// A mask with the bits of each place where the comparison held: every byte keeps the four middle bits of
    /// its sixteen once each pair of bytes is shifted and narrowed to one.
    #[target_feature(enable = "neon")]
    fn mask(equal: uint8x16_t) -> u64 {
        vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(vreinterpretq_u16_u8(equal))))
    }

    /// The places of a block where the byte is the one looked for.
    ///
    /// # Safety
    ///
    /// Sixteen bytes can be read from `at`. The processor has NEON, which the module checks when it is built.
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn one(at: *const u8, byte: Splat) -> u64 {
        // SAFETY: the caller gives sixteen readable bytes.
        mask(vceqq_u8(unsafe { vld1q_u8(at) }, byte.0))
    }

    /// The places where the block from `first` has one byte and the block from `second` has the other.
    ///
    /// # Safety
    ///
    /// Sixteen bytes can be read from each of the two pointers. The processor has NEON, which the module checks
    /// when it is built.
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn both(first: *const u8, a: Splat, second: *const u8, b: Splat) -> u64 {
        // SAFETY: the caller gives sixteen readable bytes at each pointer.
        let (left, right) = unsafe { (vld1q_u8(first), vld1q_u8(second)) };
        mask(vandq_u8(vceqq_u8(left, a.0), vceqq_u8(right, b.0)))
    }

    /// As [`both`], with the bits of `mix` set in the bytes of the two blocks before they are compared.
    ///
    /// # Safety
    ///
    /// As [`both`].
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn both_folded(
        first: *const u8,
        a: Splat,
        second: *const u8,
        b: Splat,
        mix: Splat,
    ) -> u64 {
        // SAFETY: the caller gives sixteen readable bytes at each pointer.
        let (left, right) = unsafe { (vld1q_u8(first), vld1q_u8(second)) };
        mask(vandq_u8(vceqq_u8(vorrq_u8(left, mix.0), a.0), vceqq_u8(vorrq_u8(right, mix.0), b.0)))
    }
}

/// Sixteen bytes compared at once with the vector instructions every processor of the architecture has.
#[cfg(target_arch = "x86_64")]
mod block {
    use core::arch::x86_64::{
        __m128i, _mm_and_si128, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128,
        _mm_set1_epi8,
    };

    #[cfg(not(target_feature = "sse2"))]
    compile_error!("the search by blocks needs SSE2, which every x86_64 target of the node has");

    /// The bits each byte of a block has in a mask.
    pub(super) const BITS: u32 = 1;

    /// A byte in the sixteen places of a block.
    #[derive(Clone, Copy)]
    pub(super) struct Splat(__m128i);

    impl Splat {
        pub(super) fn new(byte: u8) -> Self {
            // SAFETY: the build is for a processor with SSE2, or the module would not compile.
            Self(unsafe { _mm_set1_epi8(byte.cast_signed()) })
        }
    }

    #[target_feature(enable = "sse2")]
    fn mask(equal: __m128i) -> u64 {
        u64::from(_mm_movemask_epi8(equal).cast_unsigned())
    }

    /// The places of a block where the byte is the one looked for.
    ///
    /// # Safety
    ///
    /// Sixteen bytes can be read from `at`. The processor has SSE2, which the module checks when it is built.
    #[target_feature(enable = "sse2")]
    pub(super) unsafe fn one(at: *const u8, byte: Splat) -> u64 {
        // SAFETY: the caller gives sixteen readable bytes, and the load asks for no alignment.
        mask(_mm_cmpeq_epi8(unsafe { _mm_loadu_si128(at.cast()) }, byte.0))
    }

    /// The places where the block from `first` has one byte and the block from `second` has the other.
    ///
    /// # Safety
    ///
    /// Sixteen bytes can be read from each of the two pointers. The processor has SSE2, which the module checks
    /// when it is built.
    #[target_feature(enable = "sse2")]
    pub(super) unsafe fn both(first: *const u8, a: Splat, second: *const u8, b: Splat) -> u64 {
        // SAFETY: the caller gives sixteen readable bytes at each pointer, and the loads ask for no alignment.
        let (left, right) =
            unsafe { (_mm_loadu_si128(first.cast()), _mm_loadu_si128(second.cast())) };
        mask(_mm_and_si128(_mm_cmpeq_epi8(left, a.0), _mm_cmpeq_epi8(right, b.0)))
    }

    /// As [`both`], with the bits of `mix` set in the bytes of the two blocks before they are compared.
    ///
    /// # Safety
    ///
    /// As [`both`].
    #[target_feature(enable = "sse2")]
    pub(super) unsafe fn both_folded(
        first: *const u8,
        a: Splat,
        second: *const u8,
        b: Splat,
        mix: Splat,
    ) -> u64 {
        // SAFETY: the caller gives sixteen readable bytes at each pointer, and the loads ask for no alignment.
        let (left, right) =
            unsafe { (_mm_loadu_si128(first.cast()), _mm_loadu_si128(second.cast())) };
        let (left, right) = (_mm_or_si128(left, mix.0), _mm_or_si128(right, mix.0));
        mask(_mm_and_si128(_mm_cmpeq_epi8(left, a.0), _mm_cmpeq_epi8(right, b.0)))
    }
}

/// The bytes of a block.
#[cfg(any(all(target_arch = "aarch64", not(miri)), target_arch = "x86_64"))]
const BLOCK: usize = 16;

#[cfg(any(all(target_arch = "aarch64", not(miri)), target_arch = "x86_64"))]
impl Prepared {
    /// Where a needle of two bytes or more first is in a haystack no shorter than it.
    fn find_longer(&self, needle: &[u8], haystack: &[u8]) -> Option<usize> {
        if self.folded {
            self.find_by_pair::<true>(needle, haystack)
        } else {
            self.find_by_pair::<false>(needle, haystack)
        }
    }

    /// The two bytes of the pair, and the bit of the case, in the sixteen places of a block. Folded, the two
    /// bytes and the blocks are compared with that bit set: a letter is then itself in either case. A byte that
    /// is no letter may look like another, and the comparison of the whole needle tells.
    #[inline(always)]
    fn wanted<const FOLDED: bool>(
        &self,
        needle: &[u8],
    ) -> (block::Splat, block::Splat, block::Splat) {
        let bit = if FOLDED { CASE_BIT } else { 0 };
        (
            block::Splat::new(needle[self.pair.0] | bit),
            block::Splat::new(needle[self.pair.1] | bit),
            block::Splat::new(bit),
        )
    }

    /// Where the needle first is in a haystack, by the two bytes of its pair.
    fn find_by_pair<const FOLDED: bool>(&self, needle: &[u8], haystack: &[u8]) -> Option<usize> {
        let (low, high) = self.pair;
        let spread = self.spread;
        let (a, b, bit) = self.wanted::<FOLDED>(needle);
        let mut mistaken = 0;
        // The last of the spread places is the highest place a block is read from.
        let Some(last_block) = haystack.len().checked_sub(spread[2] + BLOCK) else {
            // No room for a block after that place: there is in a copy with zeros after it. The needle reaches
            // that place, so its starts are fewer than the places of one block.
            let mut padded = [0_u8; PAIR_WINDOW + BLOCK];
            padded[..haystack.len()].copy_from_slice(haystack);
            // SAFETY: `low < high < PAIR_WINDOW`, so the sixteen bytes from each of the two places are within
            // the copy. The processor has the instructions of the block, which its module checks when it is
            // built.
            let found = unsafe {
                Self::places::<FOLDED>(
                    padded.as_ptr().add(low),
                    a,
                    padded.as_ptr().add(high),
                    b,
                    bit,
                )
            };
            return self.settle(needle, haystack, found, 0, &mut mistaken).flatten();
        };
        // The last block is the one whose read from the highest place ends with the haystack. It may start
        // before the end of the one before it. The places the two share were seen without the needle, and one
        // where the pair is, is compared again: fewer times than the loop would spend in leaving them out.
        // Two blocks for each jump of the loop were measured: no faster where the pair is not found, and
        // slower where it is.
        let mut at = 0;
        loop {
            // SAFETY: `at <= last_block`, so the sixteen bytes from the highest place a block is read from are
            // within the haystack, and so are those from each of the two of the pair. The processor has the
            // instructions of the block, which its module checks when it is built.
            let mut found = unsafe {
                let start = haystack.as_ptr().add(at);
                Self::places::<FOLDED>(start.add(low), a, start.add(high), b, bit)
            };
            if found != 0 && !FOLDED {
                // Where the pair is, the bytes of the spread places say most of the times that the needle is
                // not.
                for place in spread {
                    let wanted = block::Splat::new(needle[place]);
                    // SAFETY: as above, for the sixteen bytes from a spread place.
                    found &= unsafe { block::one(haystack.as_ptr().add(at + place), wanted) };
                }
            }
            if found != 0
                && let Some(end) = self.settle(needle, haystack, found, at, &mut mistaken)
            {
                return end;
            }
            if at == last_block {
                return None;
            }
            at = (at + BLOCK).min(last_block);
        }
    }

    /// The places of a block where the two bytes of the pair are.
    ///
    /// # Safety
    ///
    /// Sixteen bytes can be read from each of the two pointers, and the processor has the instructions of the
    /// block.
    #[inline(always)]
    unsafe fn places<const FOLDED: bool>(
        first: *const u8,
        a: block::Splat,
        second: *const u8,
        b: block::Splat,
        bit: block::Splat,
    ) -> u64 {
        // SAFETY: the caller gives what the two functions ask for.
        unsafe {
            if FOLDED {
                block::both_folded(first, a, second, b, bit)
            } else {
                block::both(first, a, second, b)
            }
        }
    }

    /// Compares the needle at the places of a block where its pair was found. Gives the end of the search when
    /// the block settles it: the needle found, or no room left for it.
    #[inline]
    fn settle(
        &self,
        needle: &[u8],
        haystack: &[u8],
        mut places: u64,
        block: usize,
        mistaken: &mut usize,
    ) -> Option<Option<usize>> {
        while places != 0 {
            let place = (places.trailing_zeros() / block::BITS) as usize;
            let start = block + place;
            if start + needle.len() > haystack.len() {
                return Some(None);
            }
            if self.is_at(needle, &haystack[start..start + needle.len()]) {
                return Some(Some(start));
            }
            // A pair that keeps being where the needle is not would make the search slow: from here on it is
            // the two-way search, whose time does not depend on the texts.
            *mistaken += 1;
            if *mistaken > 8 + start / BLOCK {
                return Some(self.find_two_way(needle, haystack, start + 1));
            }
            places &= !(((1 << block::BITS) - 1) << (place as u32 * block::BITS));
        }
        None
    }
}

#[cfg(not(any(all(target_arch = "aarch64", not(miri)), target_arch = "x86_64")))]
impl Prepared {
    /// Where a needle of two bytes or more first is in a haystack no shorter than it.
    fn find_longer(&self, needle: &[u8], haystack: &[u8]) -> Option<usize> {
        self.find_two_way(needle, haystack, 0)
    }
}

/// Where a byte first is in a haystack.
#[cfg(any(all(target_arch = "aarch64", not(miri)), target_arch = "x86_64"))]
pub(crate) fn find_byte(byte: u8, haystack: &[u8]) -> Option<usize> {
    if haystack.len() < BLOCK {
        return haystack.iter().position(|candidate| *candidate == byte);
    }
    let wanted = block::Splat::new(byte);
    let last_block = haystack.len() - BLOCK;
    let place = |places: u64| (places.trailing_zeros() / block::BITS) as usize;
    let mut at = 0;
    // Two blocks for each jump of the loop while there is room for both.
    while at + BLOCK <= last_block {
        // SAFETY: `at + BLOCK <= last_block`, so the sixteen bytes from `at` and from `at + BLOCK` are within the
        // haystack. The processor has the instructions of the block, which its module checks when it is built.
        let (first, second) = unsafe {
            let start = haystack.as_ptr().add(at);
            (block::one(start, wanted), block::one(start.add(BLOCK), wanted))
        };
        if first | second != 0 {
            return Some(if first != 0 { at + place(first) } else { at + BLOCK + place(second) });
        }
        at += 2 * BLOCK;
    }
    // What is left is under two blocks: one from `at` when it fits, and the last one, which may start before
    // the end of the one before it.
    loop {
        let block = at.min(last_block);
        // SAFETY: `block <= last_block`, so the sixteen bytes from it are within the haystack. The processor has
        // the instructions of the block, which its module checks when it is built.
        let places = unsafe { block::one(haystack.as_ptr().add(block), wanted) };
        if places != 0 {
            return Some(block + place(places));
        }
        if block == last_block {
            return None;
        }
        at += BLOCK;
    }
}

/// Where a byte first is in a haystack.
#[cfg(not(any(all(target_arch = "aarch64", not(miri)), target_arch = "x86_64")))]
pub(crate) fn find_byte(byte: u8, haystack: &[u8]) -> Option<usize> {
    haystack.iter().position(|candidate| *candidate == byte)
}

/// Where a needle first is in a haystack.
pub(crate) fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    Finder::new(needle).find(haystack)
}

/// Where the first of three bytes is in a haystack.
pub(crate) fn find_any_of_three(
    first: u8,
    second: u8,
    third: u8,
    haystack: &[u8],
) -> Option<usize> {
    haystack.iter().position(|byte| *byte == first || *byte == second || *byte == third)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::{
        Finder, Prepared, find, find_any_of_three, find_byte, rare_pair, same_bytes, spread_over,
    };
    use crate::test_rand::StdRng;

    fn plain(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        if needle.is_empty() {
            return Some(0);
        }
        haystack.windows(needle.len()).position(|window| window == needle)
    }

    #[test]
    fn the_table_of_commonness_ranks_spaces_and_small_letters_over_capitals_and_controls() {
        // The table is computed while compiling; computed again here it is the same.
        let table = super::commonness();
        assert_eq!(table, super::COMMON);
        assert_eq!(table[usize::from(b' ')], 255);
        assert!(table[usize::from(b'e')] > table[usize::from(b'E')]);
        assert!(table[usize::from(b'7')] > table[usize::from(b'#')]);
        assert!(table[0xa0] > table[0xe0] && table[0xe0] > table[0x01]);
    }

    #[test]
    fn a_needle_is_found_where_it_first_is() {
        assert_eq!(find(b"la tesela de teselas", b"tesela"), Some(3));
        assert_eq!(find(b"la tesela de teselas", b"teselas"), Some(13));
        assert_eq!(find(b"la tesela", b"teselas"), None);
        assert_eq!(find(b"abc", b""), Some(0));
        assert_eq!(find(b"", b""), Some(0));
        assert_eq!(find(b"", b"a"), None);
        assert_eq!(find(b"abc", b"c"), Some(2));
        assert_eq!(find(b"ab", b"abc"), None);
        assert_eq!(find(b"\xff\x00\xff\x00\x01", b"\xff\x00\x01"), Some(2));
    }

    #[test]
    fn a_needle_that_repeats_is_found_among_its_own_repetitions() {
        assert_eq!(find(b"aaaaaaaaab", b"aaab"), Some(6));
        assert_eq!(find(b"abababababc", b"ababc"), Some(6));
        assert_eq!(find(b"abcabcabcabd", b"abcabd"), Some(6));
        assert_eq!(find(b"aabaabaabaac", b"aabaac"), Some(6));
        assert_eq!(find(b"aaaaaaaaaa", b"aaaaab"), None);
        let finder = Finder::new(b"abab");
        assert_eq!(
            (finder.find(b"xxababxx"), finder.find(b"abaabab"), finder.find(b"aba")),
            (Some(2), Some(3), None)
        );
    }

    #[test]
    fn every_needle_over_a_small_alphabet_is_found_as_a_plain_search_finds_it() {
        let mut rng = StdRng::seed_from_u64(0x007e_5e1a);
        // Interpreted, one case in fifty.
        let cases = if cfg!(miri) { 400 } else { 20_000 };
        for _ in 0..cases {
            let letters = rng.random_range(1..=3_u8);
            let haystack: Vec<u8> =
                (0..rng.random_range(0..40)).map(|_| b'a' + rng.random_range(0..letters)).collect();
            let needle: Vec<u8> =
                (0..rng.random_range(0..9)).map(|_| b'a' + rng.random_range(0..letters)).collect();
            assert_eq!(
                find(&haystack, &needle),
                plain(&haystack, &needle),
                "{haystack:?} {needle:?}"
            );
        }
    }

    #[test]
    fn the_first_of_three_bytes_is_found() {
        assert_eq!(find_any_of_three(b'%', b'_', b'\\', b"plain"), None);
        assert_eq!(find_any_of_three(b'%', b'_', b'\\', b"a_b%"), Some(1));
        assert_eq!(find_any_of_three(b'%', b'_', b'\\', b"ab\\"), Some(2));
        assert_eq!(find_any_of_three(b'%', b'_', b'\\', b""), None);
    }
    #[test]
    fn a_needle_is_found_at_every_place_of_a_haystack_of_several_blocks() {
        let needle = b"qz-needle";
        // Interpreted, the lengths around the edges of a block.
        let lengths: Vec<usize> = if cfg!(miri) {
            vec![9, 15, 16, 17, 24, 25, 31, 32, 33, 41]
        } else {
            (9..90).collect()
        };
        for length in lengths {
            for place in 0..=length - needle.len() {
                let mut haystack = vec![b'e'; length];
                haystack[place..place + needle.len()].copy_from_slice(needle);
                assert_eq!(find(&haystack, needle), Some(place), "at {place} of {length}");
                // The same with another last byte is not the needle.
                haystack[place + needle.len() - 1] = b'_';
                assert_eq!(find(&haystack, needle), None, "cut at {place} of {length}");
            }
        }
    }

    #[test]
    fn long_haystacks_over_a_small_alphabet_are_searched_as_a_plain_search_does() {
        let mut rng = StdRng::seed_from_u64(0x5ea2c4);
        // Interpreted, one case in a hundred.
        let cases = if cfg!(miri) { 300 } else { 30_000 };
        for _ in 0..cases {
            let letters = rng.random_range(1..=4_u8);
            let haystack: Vec<u8> = (0..rng.random_range(0..160))
                .map(|_| b'a' + rng.random_range(0..letters))
                .collect();
            let needle: Vec<u8> =
                (0..rng.random_range(0..24)).map(|_| b'a' + rng.random_range(0..letters)).collect();
            assert_eq!(
                find(&haystack, &needle),
                plain(&haystack, &needle),
                "{haystack:?} {needle:?}"
            );
        }
    }

    #[test]
    fn a_pair_that_is_everywhere_does_not_hide_the_needle() {
        // The two rarest bytes of the needle are at their distance all over the haystack, and the needle is not.
        let needle = b"xyxyxyxz";
        let mut haystack = b"xy".repeat(200);
        assert_eq!(find(&haystack, needle), None);
        haystack.extend_from_slice(b"xyxyxyxz and more");
        assert_eq!(find(&haystack, needle), plain(&haystack, needle));
        assert_eq!(find(&haystack, needle), Some(400));
    }

    #[test]
    fn a_byte_is_found_at_every_place_of_haystacks_of_every_length() {
        for length in 0..70 {
            let mut haystack = vec![b'.'; length];
            assert_eq!(find_byte(b'x', &haystack), None, "none in {length}");
            for place in (0..length).rev() {
                haystack[place] = b'x';
                assert_eq!(find_byte(b'x', &haystack), Some(place), "at {place} of {length}");
                assert_eq!(find(&haystack, b"x"), Some(place));
            }
        }
    }

    #[test]
    fn the_pair_of_a_needle_is_two_places_with_its_rarest_bytes() {
        assert_eq!(rare_pair(b"the quiz"), (4, 7));
        assert_eq!(rare_pair(b"aa"), (0, 1));
        assert_eq!(rare_pair(b"eeeeZ"), (0, 4));
        assert_eq!(rare_pair(b"Zeeee"), (0, 1));
        let long = [b"e".repeat(70), b"QZ".to_vec()].concat();
        let (low, high) = rare_pair(&long);
        assert!(low < high && high < 64, "the pair is among the first bytes: {low}, {high}");
    }
    #[test]
    fn a_needle_in_small_letters_is_found_in_either_case() {
        let needle = b"lote fila";
        let prepared = Prepared::new(needle, true);
        assert_eq!(prepared.find(needle, b"un LOTE Fila de datos y mas texto"), Some(3));
        assert_eq!(prepared.find(needle, b"un lote de filas y bastante mas texto"), None);
        assert_eq!(prepared.find(needle, b"LoTe FiLa"), Some(0));
        assert_eq!(prepared.find(needle, b"lote fil"), None);
        // A byte that differs from a letter only in the bit of the case is not that letter.
        assert_eq!(
            Prepared::new(b"a`", true)
                .find(b"a`", b"this is not it: A@ a\x00, but this is: A` ..."),
            Some(36)
        );
        assert_eq!(Prepared::new(b"x", true).find(b"x", b"..X.."), Some(2));
    }

    #[test]
    fn haystacks_in_two_cases_are_searched_as_a_plain_search_of_their_small_letters() {
        let mut rng = StdRng::seed_from_u64(0xf01d);
        // Interpreted, one case in a hundred.
        let cases = if cfg!(miri) { 200 } else { 20_000 };
        let alphabet = b"aAbB@`[{ ";
        for _ in 0..cases {
            let letters = rng.random_range(2..=alphabet.len());
            let haystack: Vec<u8> = (0..rng.random_range(0..120))
                .map(|_| alphabet[rng.random_range(0..letters)])
                .collect();
            let needle: Vec<u8> = (0..rng.random_range(0..12))
                .map(|_| alphabet[rng.random_range(0..letters)].to_ascii_lowercase())
                .collect();
            let found = Prepared::new(&needle, true).find(&needle, &haystack);
            assert_eq!(
                found,
                plain(&haystack.to_ascii_lowercase(), &needle),
                "{haystack:?} {needle:?}"
            );
        }
    }
    #[test]
    fn the_spread_places_are_the_ends_and_the_middle_of_the_first_bytes() {
        assert_eq!(spread_over(15), [0, 7, 14]);
        assert_eq!(spread_over(2), [0, 0, 1]);
        assert_eq!(spread_over(1), [0, 0, 0]);
        assert_eq!(spread_over(0), [0, 0, 0]);
        assert_eq!(spread_over(200), [0, 31, 63]);
    }
    #[test]
    fn two_runs_of_bytes_are_the_same_when_every_byte_is() {
        let text = b"the search of a run of bytes inside another";
        for len in 0..text.len() {
            let mut other = text[..len].to_vec();
            assert!(same_bytes(&text[..len], &other), "{len} bytes");
            for place in 0..len {
                other[place] ^= 1;
                assert!(!same_bytes(&text[..len], &other), "{len} bytes with another at {place}");
                other[place] ^= 1;
            }
            assert!(!same_bytes(&text[..len], &text[..len + 1]));
        }
    }
}
