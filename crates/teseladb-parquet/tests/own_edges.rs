//! The crate's own modules at their edges (025 FR-062, FR-066, FR-067): the encryption of an archived object
//! refusing every damaged header, tail and read, the reader asked out of its order, the writer of parts, and the
//! bytes and base64 the format shares.

mod support;

use std::hash::{BuildHasher, Hasher};
use std::io::Read;
use std::ops::Range;
use std::rc::Rc;

use teseladb_crypto::at_rest::{CipherMode, KeyRing};
use teseladb_parquet::base64::{DecodeError, decode, encode};
use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::crypt::{CHUNK_BYTES, HEADER_LEN, Opened, Sealer, TAIL_LEN, edges};
use teseladb_parquet::format::data_type::{Int32Type, Int64Type};
use teseladb_parquet::format::errors::Result;
use teseladb_parquet::format::schema::parser::parse_message_type;
use teseladb_parquet::reader::{Reader, Step};
use teseladb_parquet::writer::Writer;

const MASTER: [u8; 32] = [7; 32];

fn fixed_seed(out: &mut [u8]) -> std::io::Result<()> {
    out.fill(0x5a);
    Ok(())
}

fn failing_seed(_out: &mut [u8]) -> std::io::Result<()> {
    Err(std::io::Error::other("no randomness"))
}

fn ring() -> KeyRing {
    KeyRing::new(&MASTER, CipherMode::Gcm, fixed_seed, "archive test")
}

fn plain(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

fn seal_at_once(ring: &KeyRing, id: &[u8], data: &[u8]) -> Vec<u8> {
    let mut sealer = Sealer::new(ring, id).unwrap();
    let mut out = sealer.push(data).unwrap();
    out.extend(sealer.finish().unwrap());
    out
}

/// Opens `object` with its header and tail changed by `change`.
fn open_changed(object: &[u8], change: impl FnOnce(&mut [u8], &mut [u8])) -> Result<Opened> {
    let mut header = object[..HEADER_LEN].to_vec();
    let mut tail = object[object.len() - TAIL_LEN..].to_vec();
    change(&mut header, &mut tail);
    Opened::new(&ring(), b"o", object.len() as u64, &header, &tail)
}

fn open(object: &[u8]) -> Opened {
    open_changed(object, |_, _| {}).unwrap()
}

#[test]
fn an_object_shorter_than_a_header_and_a_tail_has_no_edges() {
    assert!(edges((HEADER_LEN + TAIL_LEN - 1) as u64).is_err());
    let (head, tail) = edges((HEADER_LEN + TAIL_LEN) as u64).unwrap();
    assert_eq!(
        (head, tail),
        (0..HEADER_LEN as u64, HEADER_LEN as u64..(HEADER_LEN + TAIL_LEN) as u64)
    );
}

#[test]
fn a_header_or_tail_that_is_not_an_archived_objects_is_refused() {
    let object = seal_at_once(&ring(), b"o", &plain(1000));
    let refused = |change: fn(&mut [u8], &mut [u8])| open_changed(&object, change).is_err();
    assert!(refused(|h, _| h[0] = b'X'), "the header's magic");
    assert!(refused(|_, t| t[TAIL_LEN - 1] = b'X'), "the tail's magic");
    assert!(refused(|h, _| h[4] = 9), "another version");
    assert!(refused(|h, _| h[8..12].copy_from_slice(&0u32.to_le_bytes())), "chunks of no bytes");
    assert!(
        refused(|h, _| h[8..12].copy_from_slice(&((16u32 << 20) + 1).to_le_bytes())),
        "chunks too large"
    );
    assert!(refused(|h, _| h[5] = 1), "a mode that is not the key's");
    assert!(refused(|h, _| h[20] ^= 1), "a wrapped key that does not open");
    assert!(
        refused(|_, t| t[..8].copy_from_slice(&1001u64.to_le_bytes())),
        "a length the object does not have"
    );
    assert!(
        refused(|_, t| t[..8].copy_from_slice(&u64::MAX.to_le_bytes())),
        "a length past the object"
    );
    assert!(
        Opened::new(
            &ring(),
            b"o",
            object.len() as u64,
            &object[..HEADER_LEN - 1],
            &object[..TAIL_LEN]
        )
        .is_err()
    );
    assert!(
        Opened::new(
            &ring(),
            b"o",
            object.len() as u64,
            &object[..HEADER_LEN],
            &object[..TAIL_LEN - 1]
        )
        .is_err()
    );
    assert!(open_changed(&object, |_, _| {}).is_ok());
}

#[test]
fn a_read_of_a_range_past_the_end_or_of_other_bytes_is_refused() {
    let object = seal_at_once(&ring(), b"o", &plain(1000));
    let opened = open(&object);
    let named = opened.encrypted_range(10..20);
    let bytes = &object[named.start as usize..named.end as usize];
    let reversed = Range { start: 20, end: 10 };
    assert!(opened.read(reversed, named.start, bytes).is_err());
    assert!(opened.read(990..1001, named.start, bytes).is_err());
    assert!(opened.read(10..20, named.start + 1, bytes).is_err());
    assert!(opened.read(10..20, named.start, &bytes[1..]).is_err());
    assert_eq!(opened.read(10..20, named.start, bytes).unwrap().to_vec(), plain(1000)[10..20]);
}

#[test]
fn an_object_sealed_in_one_piece_of_whole_chunks_reads_back() {
    let data = plain(CHUNK_BYTES * 2);
    let object = seal_at_once(&ring(), b"o", &data);
    let opened = open(&object);
    assert_eq!(opened.plain_len(), data.len() as u64);
    let all = 0..data.len() as u64;
    let named = opened.encrypted_range(all.clone());
    assert_eq!(named, HEADER_LEN as u64..(object.len() - TAIL_LEN) as u64);
    let read = opened.read(all, named.start, &object[named.start as usize..named.end as usize]);
    assert_eq!(read.unwrap().to_vec(), data);
    // An empty range at the end names the last chunk.
    let end = data.len() as u64;
    let last = opened.encrypted_range(end..end);
    assert_eq!(last.end, named.end);
    assert!(
        opened
            .read(end..end, last.start, &object[last.start as usize..last.end as usize])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn the_sealer_and_the_opened_object_never_show_their_key() {
    let sealer = Sealer::new(&ring(), b"o").unwrap();
    let shown = format!("{sealer:?}");
    assert!(shown.starts_with("Sealer") && shown.contains(".."), "{shown}");
    let object = seal_at_once(&ring(), b"o", &plain(10));
    let shown = format!("{:?}", open(&object));
    assert!(shown.contains("plain_len: 10") && shown.contains(".."), "{shown}");
}

#[test]
fn a_ring_without_randomness_makes_no_sealer() {
    let ring = KeyRing::new(&MASTER, CipherMode::Gcm, failing_seed, "archive test without seed");
    assert!(Sealer::new(&ring, b"o").is_err());
}

/// Serves a step of `reader` from `file`.
fn serve<T>(
    reader: &mut Reader,
    file: &Bytes,
    mut step: impl FnMut(&mut Reader) -> Result<Step<T>>,
) -> Result<T> {
    loop {
        match step(reader)? {
            Step::Ready(value) => return Ok(value),
            Step::Need(ranges) => {
                let data =
                    ranges.iter().map(|r| file.slice(r.start as usize..r.end as usize)).collect();
                reader.push(ranges, data)?;
            }
        }
    }
}

#[test]
fn a_file_shorter_than_its_footer_has_no_metadata() {
    let mut reader = Reader::new(3);
    assert!(reader.metadata().is_err());
}

#[test]
fn the_reader_asked_out_of_its_order_says_so() {
    let file = support::test_file();
    let mut reader = Reader::new(file.len() as u64);
    assert!(reader.columns(0, &[0]).is_err(), "columns before the metadata");
    serve(&mut reader, &file, Reader::metadata).unwrap();
    assert!(matches!(reader.metadata(), Ok(Step::Ready(_))), "the metadata is kept");
    assert!(reader.columns(support::GROUPS as usize, &[0]).is_err(), "a row group past the file");
    assert!(reader.columns(0, &[3]).is_err(), "a column past the row group");
    assert!(
        reader.push(std::iter::once(0..10).collect(), vec![file.slice(0..5)]).is_err(),
        "a buffer shorter than its range"
    );
    assert!(
        reader.push(std::iter::once(0..10).collect(), vec![]).is_err(),
        "a range without its buffer"
    );
}

#[test]
fn released_chunks_are_asked_for_again() {
    let file = support::test_file();
    let mut reader = Reader::new(file.len() as u64);
    serve(&mut reader, &file, Reader::metadata).unwrap();
    let columns = serve(&mut reader, &file, |r| r.columns(0, &[0])).unwrap();
    assert_eq!(columns.num_rows(), support::ROWS_PER_GROUP as usize);
    assert!(matches!(reader.columns(0, &[0]), Ok(Step::Ready(_))));
    reader.release_chunks();
    assert!(matches!(reader.columns(0, &[0]), Ok(Step::Need(ranges)) if ranges.len() == 1));
    let mut wrong = Vec::new();
    let err = columns.read::<Int32Type>(0, &mut wrong, None).unwrap_err().to_string();
    assert!(err.contains("INT64"), "{err}");
    let mut keys = Vec::new();
    assert_eq!(
        columns.read::<Int64Type>(0, &mut keys, None).unwrap(),
        support::ROWS_PER_GROUP as usize
    );
}

#[test]
fn the_writer_of_parts_refuses_a_row_group_left_open() {
    let schema = Rc::new(parse_message_type("message m { REQUIRED INT64 v; }").unwrap());
    let mut writer = Writer::new(Rc::clone(&schema), support::properties(), 0).unwrap();
    assert_eq!(format!("{writer:?}"), "Writer { .. }");
    {
        let _left_open = writer.next_row_group().unwrap();
    }
    assert!(writer.next_row_group().is_err());
    assert!(writer.finish().is_err());
    let empty = Writer::new(schema, support::properties(), 0).unwrap();
    let (parts, metadata) = empty.finish().unwrap();
    assert_eq!(metadata.num_row_groups(), 0);
    assert!(parts.iter().all(|p| !p.is_empty()), "parts of at least one byte");
    let file: Vec<u8> = parts.iter().flat_map(|p| p.to_vec()).collect();
    assert_eq!(&file[..4], b"PAR1");
    assert_eq!(&file[file.len() - 4..], b"PAR1");
}

#[test]
fn bytes_convert_compare_and_read_without_surprises() {
    let bytes = Bytes::from("abcdef");
    assert_eq!(bytes, *b"abcdef");
    assert_eq!(bytes, &b"abcdef"[..]);
    assert_eq!(bytes, b"abcdef".to_vec());
    assert_eq!(bytes, Bytes::from(String::from("abcdef")));
    assert_eq!(bytes, Bytes::from(b"abcdef".to_vec().into_boxed_slice()));
    assert_eq!(bytes, b"abcdef".iter().copied().collect::<Bytes>());
    assert_eq!(bytes, Bytes::copy_from_slice(b"abcdef"));
    assert_eq!(bytes.slice((std::ops::Bound::Excluded(0), std::ops::Bound::Unbounded)), *b"bcdef");
    assert_eq!(format!("{:?}", Bytes::from(&[b'a', 0][..])), "b\"a\\x00\"");
    let mut shorter = bytes.clone();
    shorter.truncate(10);
    assert_eq!(shorter.len(), 6, "a truncate past the end changes nothing");
    assert!(Bytes::new().is_empty());
    let buffer = bytes.clone().into_buffer();
    assert_eq!(Bytes::from(buffer).as_ref(), b"abcdef");
    assert_eq!(Vec::<u8>::from(bytes.clone()), b"abcdef");
    let hash = |b: &Bytes| {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        std::hash::Hash::hash(b, &mut h);
        h.finish()
    };
    let _ = hash(&bytes);
    let mut reader = bytes.reader();
    let mut all = Vec::new();
    reader.read_to_end(&mut all).unwrap();
    assert_eq!(all, b"abcdef");
    assert!(reader.remaining().is_empty());
    assert_eq!(reader.get_ref().len(), 6);
}

#[test]
fn every_base64_error_says_what_it_is() {
    assert_eq!(
        DecodeError::Length(3).to_string(),
        "a base64 text of 3 bytes is not a multiple of four"
    );
    assert_eq!(DecodeError::Byte(2).to_string(), "byte 2 is not base64");
    assert_eq!(
        DecodeError::TrailingBits.to_string(),
        "the last base64 symbol has bits beyond the data"
    );
    assert_eq!(decode("Zm8=").unwrap(), b"fo");
    assert_eq!(decode("Zm9="), Err(DecodeError::TrailingBits));
    assert_eq!(encode(b"fo"), "Zm8=");
}
