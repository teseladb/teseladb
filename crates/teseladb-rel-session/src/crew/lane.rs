//! What a core of a node has for the boxes of another node, in order and once: a stream of bytes that goes in pieces, each one
//! again until it is answered, and only then the next. A piece may have a part of something, so that what does not fit in a
//! message between nodes goes too.

use std::collections::VecDeque;

use teseladb_types::{Decoder, Encoder};

use super::News;
use crate::node::message::Decoded;

/// The most bytes of a piece.
const PIECE: usize = 1 << 20;

/// The side of the one that sends.
#[derive(Debug)]
pub struct Lane {
    /// Which stream this is: a later one has a higher number.
    id: u64,
    piece: u64,
    waiting: Vec<u8>,
    /// The bytes of the piece that is on its way.
    sent: usize,
    /// The bytes that went, and the boxes to close when so many did.
    went: u64,
    closes: VecDeque<(u64, u64)>,
}

impl Lane {
    /// A lane with a number higher than that of any this core had before.
    #[must_use]
    pub fn new(id: u64) -> Lane {
        Lane { id, piece: 0, waiting: Vec::new(), sent: 0, went: 0, closes: VecDeque::new() }
    }

    /// Leaves something for a box, and closes one of this node when it is there.
    pub fn push(&mut self, to: u64, news: &News, closes: Option<u64>) {
        let mut e = Encoder::new();
        news.put(e.u64(to));
        let bytes = e.finish();
        self.waiting.extend((bytes.len() as u64).to_le_bytes());
        self.waiting.extend(bytes);
        if let Some(own) = closes {
            self.closes.push_back((self.went + self.waiting.len() as u64, own));
        }
    }

    /// The piece to send, the same one until it [went](Self::went): the numbers of the stream and of the piece, and its bytes.
    pub fn to_send(&mut self) -> Option<(u64, u64, Vec<u8>)> {
        if self.waiting.is_empty() {
            return None;
        }
        if self.sent == 0 {
            self.sent = self.waiting.len().min(PIECE);
            self.piece += 1;
        }
        Some((self.id, self.piece, self.waiting[..self.sent].to_vec()))
    }

    /// The piece is there. Gives the boxes to close.
    pub fn went(&mut self) -> Vec<u64> {
        self.waiting.drain(..self.sent);
        self.went += self.sent as u64;
        self.sent = 0;
        let still = self.closes.partition_point(|(at, _)| *at <= self.went);
        self.closes.drain(..still).map(|(_, own)| own).collect()
    }

    /// The other node is gone, with what was for it. Gives the boxes to close.
    pub fn clear(&mut self) -> Vec<u64> {
        let closes = std::mem::take(&mut self.closes);
        *self = Lane::new(self.id + 1);
        closes.into_iter().map(|(_, own)| own).collect()
    }
}

/// The side of the one that receives what a core of a node sends.
#[derive(Debug, Default)]
pub struct Landing {
    id: u64,
    piece: u64,
    waiting: Vec<u8>,
    /// What was answered to the last piece.
    said: Vec<u64>,
}

impl Landing {
    /// Takes a piece. `deliver` leaves each thing in its box, and says whether it was there. Gives the boxes that were not.
    ///
    /// # Errors
    ///
    /// The bytes are not of a lane.
    pub fn take(
        &mut self,
        (id, piece): (u64, u64),
        bytes: &[u8],
        mut deliver: impl FnMut(u64, News) -> bool,
    ) -> Decoded<Vec<u64>> {
        if (id, piece) <= (self.id, self.piece) {
            // It came before: its answer was lost.
            return Ok(self.said.clone());
        }
        if id != self.id {
            self.waiting.clear();
        }
        (self.id, self.piece) = (id, piece);
        self.waiting.extend_from_slice(bytes);
        self.said.clear();
        let mut at = 0;
        while let Some((size, rest)) = self.waiting[at..].split_first_chunk::<8>() {
            let size = usize::try_from(u64::from_le_bytes(*size)).unwrap_or(usize::MAX);
            let Some(one) = rest.get(..size) else { break };
            at += 8 + size;
            let mut d = Decoder::new(one);
            let (to, news) = (d.u64()?, News::get(&mut d)?);
            d.finish()?;
            if !deliver(to, news) && !self.said.contains(&to) {
                self.said.push(to);
            }
        }
        self.waiting.drain(..at);
        Ok(self.said.clone())
    }
}
