//! The bytes of a cursor's batch as its reply carries them (006 FR-017, F005 of the functional tester).
//!
//! A batch is the array `firstBatch` or `nextBatch` of a reply: each document is an element of it, with a type byte
//! and its index as a decimal key before the document. The array holds at most `maxBsonObjectSize` (16 MiB), counted
//! with those bytes, as the reference server counts the batch it has built; the reply's other fields (the cursor's id
//! and namespace, a resume token, `ok`, the cluster time) fit in the 16 KiB a reply may pass 16 MiB by
//! ([`crate::msg::MAX_COMMAND_SIZE`]). Counting the documents alone let a batch of many small documents take a reply
//! past that limit: 16,000 documents of 1 KiB add some 110 KiB of keys, and the reply failed with
//! `BSONObjectTooLarge`.

use crate::MAX_BSON_OBJECT_SIZE;

/// Largest batch, in bytes of its array (`maxBsonObjectSize`).
pub const MAX_BATCH_BYTES: usize = MAX_BSON_OBJECT_SIZE as usize;

/// An empty array: its length and its terminator.
const EMPTY_ARRAY: usize = 5;

/// The bytes of an element besides its key and its value: the type byte and the key's terminating zero.
const ELEMENT_FRAME: usize = 2;

/// The batch being filled: its documents and the bytes of its array so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatchBytes {
    docs: usize,
    bytes: usize,
}

impl Default for BatchBytes {
    fn default() -> Self {
        Self::new()
    }
}

impl BatchBytes {
    /// An empty batch.
    pub const fn new() -> Self {
        BatchBytes { docs: 0, bytes: EMPTY_ARRAY }
    }

    /// The bytes the next document, of `len` bytes, takes in the array.
    pub fn element(&self, len: usize) -> usize {
        ELEMENT_FRAME.saturating_add(decimal_len(self.docs)).saturating_add(len)
    }

    /// Whether the next document, of `len` bytes, fits. The first one always does, so that a cursor moves on: a
    /// stored document is 16 MiB at most and the reply's 16 KiB over it hold its key and the reply's other fields.
    pub fn fits(&self, len: usize) -> bool {
        self.docs == 0 || self.bytes.saturating_add(self.element(len)) <= MAX_BATCH_BYTES
    }

    /// The batch with the next document, of `len` bytes.
    pub fn with(self, len: usize) -> Self {
        BatchBytes { docs: self.docs + 1, bytes: self.bytes.saturating_add(self.element(len)) }
    }

    /// Documents in the batch.
    pub fn docs(&self) -> usize {
        self.docs
    }

    /// Bytes of the batch's array.
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// Digits of `n` in decimal.
fn decimal_len(n: usize) -> usize {
    n.checked_ilog10().map_or(1, |d| d as usize + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::msg::{MAX_COMMAND_DEPTH, MAX_COMMAND_SIZE};
    use teseladb_bson::{Document, Limits, Value};

    fn doc(i: usize, text: &str) -> Document {
        Document::new().with("_id", format!("d{i}")).with("text", text)
    }

    /// Fills a batch from `docs` as a cursor does: the documents that fit, in order.
    fn cut(docs: &[Document]) -> (Vec<Document>, BatchBytes) {
        let mut batch = BatchBytes::new();
        let mut out = Vec::new();
        for d in docs {
            let n = d.encoded_len();
            if !batch.fits(n) {
                break;
            }
            batch = batch.with(n);
            out.push(d.clone());
        }
        (out, batch)
    }

    fn reply(batch: Vec<Document>) -> Document {
        let batch: Vec<Value> = batch.into_iter().map(Value::Document).collect();
        let cursor = Document::new()
            .with("id", i64::MAX)
            .with("ns", "f005.t")
            .with("nextBatch", batch)
            .with("postBatchResumeToken", Document::new().with("_data", "8".repeat(200)));
        let time = Document::new().with("clusterTime", 1_i64).with("signature", "s".repeat(100));
        Document::new().with("cursor", cursor).with("ok", 1.0).with("$clusterTime", time)
    }

    #[test]
    fn decimal_keys_have_their_digits() {
        let lens: Vec<usize> = [0, 9, 10, 99, 100, 16_383, 100_000].map(decimal_len).to_vec();
        assert_eq!(lens, vec![1, 1, 2, 2, 3, 5, 6]);
    }

    #[test]
    fn a_batch_counts_each_document_with_its_element_and_matches_the_encoded_array() {
        let docs: Vec<Document> = (0..1_234).map(|i| doc(i, "abc")).collect();
        let (out, batch) = cut(&docs);
        assert_eq!(out.len(), docs.len());
        let array: Vec<Value> = out.into_iter().map(Value::Document).collect();
        let wrapped = Document::new().with("a", array).encoded_len();
        // The wrapping document adds its length, its terminator, the type byte and the key «a» with its zero.
        assert_eq!(batch.bytes(), wrapped - 5 - 3);
        assert_eq!(batch.docs(), 1_234);
    }

    #[test]
    fn many_small_documents_fill_the_batch_to_sixteen_mib_and_the_reply_encodes() {
        let text = "river stone garden window paper silver orange market ".repeat(20);
        let docs: Vec<Document> = (0..40_000).map(|i| doc(i, &text)).collect();
        let (out, batch) = cut(&docs);
        assert!(out.len() < docs.len(), "the batch was cut by its bytes");
        let next = docs[out.len()].encoded_len();
        assert!(!batch.fits(next));
        assert!(batch.bytes() + batch.element(next) > MAX_BATCH_BYTES, "the batch is full");
        assert!(batch.bytes() <= MAX_BATCH_BYTES);
        let limits = Limits { max_size: MAX_COMMAND_SIZE, max_depth: MAX_COMMAND_DEPTH + 4 };
        let encoded = reply(out).to_bytes_with(limits);
        assert!(encoded.is_ok(), "{:?}", encoded.err());
    }

    #[test]
    fn the_first_document_always_fits_and_a_largest_one_still_encodes() {
        // A document 19 bytes under 16 MiB: with its key the array is a few bytes under, and no other document fits.
        let big = Document::new().with("s", "x".repeat(MAX_BATCH_BYTES - 32));
        assert!(big.encoded_len() <= MAX_BATCH_BYTES);
        let small = doc(1, "a");
        let (out, batch) = cut(&[big, small]);
        assert_eq!(out.len(), 1, "the large document goes alone");
        assert_eq!(batch.docs(), 1);
        let limits = Limits { max_size: MAX_COMMAND_SIZE, max_depth: MAX_COMMAND_DEPTH + 4 };
        assert!(reply(out).to_bytes_with(limits).is_ok());
    }
}
