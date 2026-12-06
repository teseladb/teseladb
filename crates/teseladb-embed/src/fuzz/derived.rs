//! The encoding of the derived writes against generated and damaged bodies (026 FR-065, FR-067, FR-113). A command of
//! any content reads back as the same bytes; the commands `cut_version` makes of a version read back as its passages,
//! in order, within their bound of bytes; and a damaged body reads as a command or is refused, holding memory bounded
//! by the body.

use teseladb_sqltest::fuzz;
use teseladb_sqltest::rand::StdRng;

use super::{bounded, run};
use crate::derived::{
    Content, DerivedWrite, Header, Hlc, MAX_PASSAGE_BYTES, Passage, Reason, TermPassage,
    cut_version,
};

const CASES: u64 = 2000;
/// Dimensions of the vectors drawn.
const DIMENSIONS: [usize; 6] = [0, 1, 3, 8, 384, 1024];
const PER_BYTE: usize = 16;
const SLACK: usize = 64 << 10;
/// Bytes of a command besides its passages: the header with a short key, and the flags.
const COMMAND_HEAD: usize = 1024;

fn hlc(rng: &mut StdRng) -> Hlc {
    Hlc { physical: rng.random(), logical: rng.random() }
}

fn header(rng: &mut StdRng) -> Header {
    Header {
        index: rng.random(),
        definition: rng.random(),
        document: fuzz::random_bytes(rng, 64),
        version: hlc(rng),
        digest: rng.random(),
    }
}

fn passages(rng: &mut StdRng, dims: usize, most: usize) -> Vec<Passage> {
    (0..rng.random_range(0..most))
        .map(|i| Passage {
            ordinal: i as u32,
            start: rng.random(),
            end: rng.random(),
            vector: (0..dims).map(|_| f32::from_bits(rng.random())).collect(),
        })
        .collect()
}

fn terms(rng: &mut StdRng) -> Vec<TermPassage> {
    (0..rng.random_range(0..8usize))
        .map(|i| TermPassage {
            ordinal: i as u32,
            start: rng.random(),
            end: rng.random(),
            terms: (0..rng.random_range(0..16usize))
                .map(|_| {
                    let term = String::from_utf8_lossy(&fuzz::random_bytes(rng, 24)).into_owned();
                    (term, f32::from_bits(rng.random()))
                })
                .collect(),
        })
        .collect()
}

/// A command of any content and the dimensions of its vectors.
fn command(rng: &mut StdRng) -> (DerivedWrite, usize) {
    let dims = *fuzz::pick(rng, &DIMENSIONS);
    let reasons = [
        Reason::Rejected,
        Reason::EncoderFailed,
        Reason::NotFinite,
        Reason::Replaced,
        Reason::Deleted,
    ];
    let content = match rng.random_range(0..4u8) {
        0 => Content::Passages(passages(rng, dims, 12)),
        1 => Content::Terms(terms(rng)),
        2 => Content::Copy(hlc(rng)),
        _ => Content::NoVector(*fuzz::pick(rng, &reasons)),
    };
    let write = DerivedWrite {
        header: header(rng),
        first: rng.random(),
        last: rng.random(),
        retired: rng.random(),
        content,
    };
    (write, dims)
}

#[test]
fn a_command_of_any_content_reads_back_as_the_same_bytes() {
    run(0x4457_0001, CASES, |rng| {
        let (write, dims) = command(rng);
        let body = write.encode();
        let read = DerivedWrite::decode(&body, dims).expect("an encoded command");
        assert_eq!(read.encode(), body);
        let (head, first, last) = Header::decode(&body).expect("its header");
        assert_eq!((head, first, last), (write.header.clone(), write.first, write.last));
    });
}

#[test]
fn the_commands_of_a_version_read_back_as_its_passages_within_their_bound() {
    run(0x4457_0002, CASES / 10, |rng| {
        let dims = *fuzz::pick(rng, &DIMENSIONS[1..]);
        let head = header(rng);
        let version = passages(rng, dims, 2000);
        let retired: u64 = rng.random();
        let commands = cut_version(&head, dims, version.clone(), retired).expect("a version");
        let mut read = Vec::new();
        for (i, c) in commands.iter().enumerate() {
            let body = c.encode();
            assert!(body.len() <= MAX_PASSAGE_BYTES + COMMAND_HEAD, "{} bytes", body.len());
            assert_eq!(c.last, i + 1 == commands.len());
            assert_eq!(c.retired, if i == 0 { retired } else { 0 });
            match DerivedWrite::decode(&body, dims).expect("a command").content {
                Content::Passages(p) => read.extend(p),
                other => panic!("{other:?}"),
            }
        }
        let bits = |p: &[Passage]| -> Vec<(u32, Vec<u32>)> {
            p.iter().map(|x| (x.ordinal, x.vector.iter().map(|f| f.to_bits()).collect())).collect()
        };
        assert_eq!(bits(&read), bits(&version));
    });
}

#[test]
fn a_damaged_command_reads_as_one_or_is_refused() {
    run(0x4457_0003, CASES, |rng| {
        let (write, dims) = command(rng);
        let (other, _) = command(rng);
        let body = fuzz::damage(rng, &write.encode(), 4, &other.encode());
        let dims = if rng.random_bool(0.8) { dims } else { *fuzz::pick(rng, &DIMENSIONS) };
        bounded(body.len(), PER_BYTE, SLACK, "a damaged derived write", || {
            if let Ok(read) = DerivedWrite::decode(&body, dims) {
                assert_eq!(read.encode(), body, "a command reads back as its bytes");
            }
            let _ = Header::decode(&body);
        });
    });
}
