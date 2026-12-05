//! The derived write's body byte by byte (`range-commands.md` of 005, format 9) and the cut of a
//! version into commands of at most 1 MiB of passages (026 FR-067, FR-069, FR-070, T169).

use super::*;

fn at(physical: u64, logical: u32) -> Hlc {
    Hlc { physical, logical }
}

fn passage(ordinal: u32, dims: usize) -> Passage {
    let vector = (0..dims).map(|i| ordinal as f32 + i as f32 / 8.0).collect();
    Passage { ordinal, start: ordinal * 10, end: ordinal * 10 + 9, vector }
}

fn header() -> Header {
    Header {
        index: 0x0102_0304_0506_0708,
        definition: 3,
        document: b"\x01doc".to_vec(),
        version: at(0x1122, 7),
        digest: [0xAB; 32],
    }
}

/// The body in the order and widths of the contract: index and definition in u64, the document
/// with its length, the version in 12 bytes, the digest, the first ordinal in u32, the flag of the
/// last command, the retired bytes in u64, the content byte and the passages (ordinal, start and
/// end in u32 and the vector in float32), all in the little-endian codec of the commands.
#[test]
fn a_command_of_passages_is_laid_out_as_the_contract_says() {
    let w = DerivedWrite {
        header: header(),
        first: 0,
        last: true,
        retired: 0x0A0B_0C0D,
        content: Content::Passages(vec![passage(0, 2)]),
    };
    let bytes = w.encode();
    let mut want = Vec::new();
    want.extend_from_slice(&0x0102_0304_0506_0708u64.to_le_bytes());
    want.extend_from_slice(&3u64.to_le_bytes());
    want.push(4);
    want.extend_from_slice(b"\x01doc");
    want.extend_from_slice(&0x1122u64.to_le_bytes());
    want.extend_from_slice(&7u32.to_le_bytes());
    want.extend_from_slice(&[0xAB; 32]);
    want.extend_from_slice(&0u32.to_le_bytes());
    want.push(1);
    want.extend_from_slice(&0x0A0B_0C0Du64.to_le_bytes());
    want.push(CONTENT_PASSAGES);
    want.push(1);
    for v in [0u32, 0, 9] {
        want.extend_from_slice(&v.to_le_bytes());
    }
    for f in [0.0f32, 0.125] {
        want.extend_from_slice(&f.to_le_bytes());
    }
    assert_eq!(bytes, want);
    assert_eq!(DerivedWrite::decode(&bytes, 2).unwrap(), w);
}

#[test]
fn every_content_comes_back_as_it_went() {
    let terms = vec![TermPassage {
        ordinal: 4,
        start: 1,
        end: 30,
        terms: vec![("tesela".to_string(), 0.75), ("base".to_string(), -1.5)],
    }];
    for (first, last, content) in [
        (2, false, Content::Passages(vec![passage(2, 3), passage(3, 3)])),
        (0, true, Content::Passages(Vec::new())),
        (4, true, Content::Terms(terms)),
        (0, true, Content::Copy(at(9, 1))),
        (0, true, Content::NoVector(Reason::Rejected)),
        (0, true, Content::NoVector(Reason::EncoderFailed)),
        (0, true, Content::NoVector(Reason::NotFinite)),
        (0, true, Content::NoVector(Reason::Replaced)),
        (0, true, Content::NoVector(Reason::Deleted)),
    ] {
        let w = DerivedWrite { header: header(), first, last, retired: 4096, content };
        let bytes = w.encode();
        assert_eq!(DerivedWrite::decode(&bytes, 3).unwrap(), w, "{w:?}");
        assert_eq!(Header::decode(&bytes).unwrap(), (header(), first, last));
    }
    // The byte of each reason, from 1 to 5.
    let reasons = [
        Reason::Rejected,
        Reason::EncoderFailed,
        Reason::NotFinite,
        Reason::Replaced,
        Reason::Deleted,
    ];
    assert_eq!(reasons.map(|r| r as u8), [1, 2, 3, 4, 5]);
    let copy = DerivedWrite::copy(header(), at(9, 1), 0);
    let bytes = copy.encode();
    assert_eq!(bytes[bytes.len() - 13], CONTENT_COPY);
    assert_eq!(&bytes[bytes.len() - 12..bytes.len() - 4], &9u64.to_le_bytes());
}

#[test]
fn a_body_that_is_not_a_derived_write_is_refused() {
    let ok = DerivedWrite {
        header: header(),
        first: 0,
        last: true,
        retired: 0,
        content: Content::Passages(vec![passage(0, 4)]),
    };
    let bytes = ok.encode();
    // Another number of dimensions than the index's, cut short, or with bytes left over.
    assert!(matches!(DerivedWrite::decode(&bytes, 3), Err(DerivedError::Decode(_))));
    assert!(DerivedWrite::decode(&bytes[..bytes.len() - 1], 4).is_err());
    assert!(DerivedWrite::decode(&[bytes.as_slice(), &[0]].concat(), 4).is_err());
    // An unknown content byte, a reason out of 1 to 5 and a flag that is not 0 or 1.
    let none = DerivedWrite::no_vector(header(), Reason::Rejected, 0);
    let mut bad = none.encode();
    let n = bad.len();
    for reason in [0, 6, 255] {
        bad[n - 1] = reason;
        assert_eq!(DerivedWrite::decode(&bad, 4), Err(DerivedError::Reason(reason)));
    }
    bad[n - 1] = 1;
    bad[n - 2] = 4;
    assert_eq!(DerivedWrite::decode(&bad, 4), Err(DerivedError::Content(4)));
    bad[n - 2] = CONTENT_NONE;
    bad[n - 11] = 2;
    assert!(DerivedWrite::decode(&bad, 4).is_err());
    assert!(DerivedWrite::decode(&[], 4).is_err());
}

/// 026 FR-067: no command carries more than 1 MiB of passages; a version with more goes in
/// commands in a row, each with its first ordinal, and only the last flagged.
#[test]
fn a_version_with_more_than_a_mebibyte_of_passages_goes_in_several_commands() {
    let dims = 1024;
    // 12 bytes of ordinal and offsets and 4 KiB of vector a passage: 255 passages fit in 1 MiB.
    let per = 12 + 4 * dims;
    assert_eq!(MAX_PASSAGE_BYTES / per, 255);
    // Under Miri the same cut with commands of 3 passages: 2 MiB of vectors take too long there.
    let (dims, max) = if cfg!(miri) { (4, 3 * 28) } else { (dims, MAX_PASSAGE_BYTES) };
    let per = 12 + 4 * dims;
    let fit = (max / per) as u32;
    let passages: Vec<Passage> = (0..2 * fit + fit / 2).map(|o| passage(o, dims)).collect();
    let commands = cut_at(&header(), dims, passages.clone(), 77, max).unwrap();
    assert_eq!(commands.len(), 3);
    let firsts: Vec<u32> = commands.iter().map(|c| c.first).collect();
    assert_eq!(firsts, [0, fit, 2 * fit]);
    let lasts: Vec<bool> = commands.iter().map(|c| c.last).collect();
    assert_eq!(lasts, [false, false, true]);
    // Only the first command of the version carries the retired bytes.
    let retired: Vec<u64> = commands.iter().map(|c| c.retired).collect();
    assert_eq!(retired, [77, 0, 0]);
    if !cfg!(miri) {
        assert_eq!(cut_version(&header(), dims, passages.clone(), 77).unwrap(), commands);
    }
    let mut back = Vec::new();
    for c in &commands {
        let Content::Passages(p) = &c.content else { panic!("{c:?}") };
        assert!(p.len() * per <= max);
        assert_eq!(c.header, header());
        back.extend(p.iter().cloned());
    }
    assert_eq!(back, passages);

    // One that fits goes in one command; one without passages too.
    let one = cut_version(&header(), dims, passages[..3].to_vec(), 5).unwrap();
    assert_eq!((one.len(), one[0].first, one[0].last, one[0].retired), (1, 0, true, 5));
    let empty = cut_version(&header(), dims, Vec::new(), 0).unwrap();
    assert_eq!(
        empty,
        vec![DerivedWrite {
            header: header(),
            first: 0,
            last: true,
            retired: 0,
            content: Content::Passages(Vec::new()),
        }]
    );
    // A vector with other dimensions than the index's is refused before any command.
    let mut wrong = passages[..3].to_vec();
    wrong[1].vector.pop();
    assert_eq!(
        cut_version(&header(), dims, wrong, 0),
        Err(DerivedError::Dimensions { expected: dims, got: dims - 1 })
    );
}

/// The copy and «no vector» commands of a version: one command, the last of its version.
#[test]
fn a_copy_and_a_no_vector_are_one_command() {
    let copy = DerivedWrite::copy(header(), at(4, 0), 9);
    assert_eq!(
        (copy.first, copy.last, copy.retired, copy.content.clone()),
        (0, true, 9, Content::Copy(at(4, 0)))
    );
    let none = DerivedWrite::no_vector(header(), Reason::Deleted, 12);
    assert_eq!(none.content, Content::NoVector(Reason::Deleted));
    assert!(none.last);
    assert_eq!(none.retired, 12);
}

/// The digest of the embedded value is its SHA-256: two versions with the same text share it.
#[test]
fn the_digest_is_the_sha256_of_the_value() {
    let a = digest(b"una casa azul");
    assert_eq!(a, digest(b"una casa azul"));
    assert_ne!(a, digest(b"una casa roja"));
    assert_eq!(
        digest(b"abc")[..4],
        [0xba, 0x78, 0x16, 0xbf],
        "the SHA-256 of abc starts with ba7816bf"
    );
}
