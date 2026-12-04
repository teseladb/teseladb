//! The conditions of a statement's filter asked of the cells of a column block, before its columns become arrays
//! (025 FR-030).
//!
//! A scan gave every document of a column block to the statement, whose filter then ruled most of them out: a
//! filter that keeps five rows of a hundred thousand still paid for the arrays of all of them. A condition that
//! compares a column with a literal can be asked of the column's cells where the block is read, and the documents it
//! rules out never become rows. The answer is the one SQL gives for the value the decoder would put in the array: a
//! double by the total order of doubles, an integer of the column's block read as the double it becomes, a text by
//! its bytes, and no answer but NULL for a document without a value, which the filter does not keep. A condition
//! that cannot be asked so (another operator, a column of several types in the block, a subdocument) is left to the
//! plan, which applies the whole filter to what the scan gives in any case.
//!
//! Asking must cost less than the arrays it saves, and the example `scan_floor` measures both. A number is read at
//! its stride however the block keeps it, in a loop of its own for each way of comparing: 2.0 ns a row asked
//! against 1.2 ns for the arrays of a block kept as plain buffers. A text kept as an element of a document is
//! found only by walking the texts before it, 20.6 ns a row against 5.3 ns for the arrays of the whole block: a
//! scan asks the filter only of a block whose columns are all read at their place
//! ([`super::BatchDecoder::reads_at_place`]).

use std::cmp::Ordering;

use teseladb_bson::types;
use teseladb_columns::datatypes::{DataType, Schema};
use teseladb_keys::columns::{ColumnsView, FixedCells};

use super::Marks;
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::expr::Operator;

/// The documents of a block still kept, one in this many or more, from which a condition on a text walks the
/// texts of all of them one after another; with fewer it reads the text of each at its place.
const MANY_KEPT: usize = 8;

/// The bytes up to which two texts of one length are compared byte by byte, without a call.
const SHORT_TEXT: usize = 16;

/// How a cell must compare with the literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    Equal,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
}

impl Asked {
    fn of(op: Operator) -> Option<Asked> {
        Some(match op {
            Operator::Eq => Asked::Equal,
            Operator::Lt => Asked::Less,
            Operator::LtEq => Asked::LessOrEqual,
            Operator::Gt => Asked::Greater,
            Operator::GtEq => Asked::GreaterOrEqual,
            _ => return None,
        })
    }

    /// Whether a cell that compares as `found` with the literal passes.
    fn passes(self, found: Ordering) -> bool {
        match self {
            Asked::Equal => found == Ordering::Equal,
            Asked::Less => found == Ordering::Less,
            Asked::LessOrEqual => found != Ordering::Greater,
            Asked::Greater => found == Ordering::Greater,
            Asked::GreaterOrEqual => found != Ordering::Less,
        }
    }

    /// Whether the text `text` passes against `literal`. Asked whether they are equal, two texts of another
    /// length are told apart by it, and short ones byte by byte without a call.
    #[inline]
    fn passes_text(self, text: &[u8], literal: &[u8]) -> bool {
        match self {
            Asked::Equal => {
                text.len() == literal.len()
                    && match text.len() <= SHORT_TEXT {
                        true => text.iter().zip(literal).all(|(a, b)| a == b),
                        false => text == literal,
                    }
            }
            _ => self.passes(text.cmp(literal)),
        }
    }

    /// Rules out in `keep` the documents of `fixed` whose value, which `order` compares with the literal, does not
    /// pass. Each way of comparing gets a loop of its own, with no choice inside it for every value.
    fn rule_out(
        self,
        fixed: &FixedCells<'_>,
        keep: &mut Marks,
        order: impl Fn(&[u8]) -> Option<Ordering>,
    ) {
        use Ordering::{Equal, Greater, Less};
        match self {
            Asked::Equal => ask_fixed(fixed, keep, |value| order(value) == Some(Equal)),
            Asked::Less => ask_fixed(fixed, keep, |value| order(value) == Some(Less)),
            Asked::LessOrEqual => {
                ask_fixed(fixed, keep, |value| matches!(order(value), Some(Less | Equal)));
            }
            Asked::Greater => ask_fixed(fixed, keep, |value| order(value) == Some(Greater)),
            Asked::GreaterOrEqual => {
                ask_fixed(fixed, keep, |value| matches!(order(value), Some(Greater | Equal)));
            }
        }
    }
}

/// The literal of a condition, of the type of its column.
#[derive(Debug, Clone, PartialEq)]
enum Literal {
    Int(i64),
    Double(f64),
    Text(Vec<u8>),
}

/// A column compared with a literal.
#[derive(Debug, Clone, PartialEq)]
struct Condition {
    column: String,
    asked: Asked,
    literal: Literal,
}

/// The conditions of a filter that are asked of the cells of each column block a scan reads; every one must hold.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CellFilter {
    conditions: Vec<Condition>,
}

impl CellFilter {
    /// Whether it asks nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.conditions.is_empty()
    }

    /// Takes in the conjunct `column op literal` of a filter over `schema`, when it can be asked of cells: a
    /// comparison, but for `<>`, of a top-level column of integers, doubles or text with a literal of its type.
    /// Anything else is left out, and with it the filter rules out fewer documents, never more.
    pub fn push(&mut self, schema: &Schema, column: &str, op: Operator, literal: &ScalarValue) {
        let Some(asked) = Asked::of(op) else { return };
        let Ok(field) = schema.field_with_name(column) else { return };
        let literal = match (field.data_type(), literal) {
            (DataType::Int64, ScalarValue::Int64(Some(v))) => Literal::Int(*v),
            // SQL holds the two zeros equal, and the cells are compared by the total order of doubles, which has
            // the zero below zero before the other: a column is under a zero, or at least a zero, when it is so of
            // the zero below zero, and at most a zero, or over it, when it is so of the other. Whether it is
            // equal to a zero is left to the plan.
            (DataType::Float64, ScalarValue::Float64(Some(v))) => match (*v == 0.0, asked) {
                (false, _) => Literal::Double(*v),
                (true, Asked::Less | Asked::GreaterOrEqual) => Literal::Double(-0.0),
                (true, Asked::LessOrEqual | Asked::Greater) => Literal::Double(0.0),
                (true, Asked::Equal) => return,
            },
            (DataType::Utf8, ScalarValue::Utf8(Some(v))) => Literal::Text(v.as_bytes().to_vec()),
            _ => return,
        };
        self.conditions.push(Condition { column: column.to_owned(), asked, literal });
    }

    /// Marks in `keep`, one mark for each document of `view`, those no condition rules out, and gives how many
    /// they are; `None` when no condition could be asked of the block's columns, and then `keep` says nothing.
    pub fn select(&self, view: &ColumnsView<'_>, keep: &mut Marks) -> Option<usize> {
        keep.keep_all(view.docs());
        let mut asked = false;
        // The conditions on numbers first: they are read at a fixed stride, and a text is then compared only for
        // the documents they left.
        let texts = |condition: &&Condition| matches!(condition.literal, Literal::Text(_));
        for condition in self.conditions.iter().filter(|c| !texts(c)) {
            asked |= condition.ask(view, keep);
        }
        for condition in self.conditions.iter().filter(texts) {
            asked |= condition.ask(view, keep);
        }
        asked.then(|| keep.kept())
    }
}

/// The most bytes of a literal whose equal texts are told by a word of their bytes ([`equal_short`]).
const WORD_TEXT: usize = 8;

/// Rules out in `keep` the documents of a column of texts every document holds whose text is not `literal`, of
/// [`WORD_TEXT`] bytes at most. The texts follow one another in `bytes` from `start`, each ending where `ends`
/// says. A text is `literal` when it has its length and the word of its first bytes, those past the length
/// cleared, is the literal's: eight bytes read at once from where the text starts, whatever its length, and
/// the answers of 64 documents put together as one word of marks. Each text was cut out of the bytes and
/// compared, its mark read and written by itself: 1.75 ns a row, 35.6 % of the CPU of a statement that keeps
/// the rows of one country of ten million (025 campaign, profiled pass `m10-all`). The last texts of the
/// bytes, with fewer than eight bytes after their start, are compared as they were.
fn equal_short(ends: &[[u8; 4]], start: usize, bytes: &[u8], literal: &[u8], keep: &mut Marks) {
    let len = literal.len();
    let mut word = [0_u8; WORD_TEXT];
    word[..len].copy_from_slice(literal);
    let wanted = u64::from_le_bytes(word);
    let mask = u64::MAX.checked_shr(((WORD_TEXT - len) * 8) as u32).unwrap_or(0);
    let mut from = start;
    for (marks, ends) in keep.words_mut().iter_mut().zip(ends.chunks(64)) {
        let mut answers = 0_u64;
        for (bit, end) in ends.iter().enumerate() {
            let to = u32::from_le_bytes(*end) as usize;
            let same = match bytes.get(from..).and_then(|rest| rest.first_chunk::<WORD_TEXT>()) {
                Some(eight) => u64::from_le_bytes(*eight) & mask == wanted,
                None => bytes.get(from..to).is_some_and(|text| text == literal),
            };
            answers |= u64::from(same && to.wrapping_sub(from) == len) << bit;
            from = to;
        }
        *marks &= answers;
    }
}

/// The little-endian integer of a cell of four or eight bytes.
fn int_of(bytes: &[u8]) -> Option<i64> {
    match bytes.len() {
        8 => Some(i64::from_le_bytes(bytes.try_into().ok()?)),
        4 => Some(i64::from(i32::from_le_bytes(bytes.try_into().ok()?))),
        _ => None,
    }
}

/// Rules out in `keep` the documents of a column of one fixed width whose value does not pass, and those without
/// a value: NULL to SQL, which no comparison keeps. A column every document holds is read one value after another,
/// without a look at which documents hold one, and from the plain buffer of a column of eight bytes a value the
/// answers of 64 documents are put together as one word of marks.
fn ask_fixed(fixed: &FixedCells<'_>, keep: &mut Marks, passes: impl Fn(&[u8]) -> bool) {
    if fixed.held() == keep.len() {
        if let Some(buffer) = fixed.buffer().filter(|buffer| buffer.len() == 8 * keep.len()) {
            for (word, values) in keep.words_mut().iter_mut().zip(buffer.chunks(64 * 8)) {
                let mut bits = 0_u64;
                for (bit, value) in values.as_chunks::<8>().0.iter().enumerate() {
                    bits |= u64::from(passes(value)) << bit;
                }
                *word &= bits;
            }
            return;
        }
        let mut values = fixed.values();
        keep.ask_all(|_, _| values.next().is_some_and(&passes));
        return;
    }
    let mut values = fixed.values();
    keep.ask_all(|row, _| fixed.holds(row).then(|| values.next()).flatten().is_some_and(&passes));
}

impl Condition {
    /// Rules out in `keep` the documents of `view` whose cell does not pass; false when the block does not keep
    /// the column in a way the condition can be asked of.
    fn ask(&self, view: &ColumnsView<'_>, keep: &mut Marks) -> bool {
        match &self.literal {
            Literal::Text(literal) => {
                let Some(texts) = view.texts(&self.column) else { return false };
                if let Some((ends, start, bytes)) = texts.buffers() {
                    // With every document holding a text and many of them still kept, the texts are walked one
                    // after another by where each ends, which says where the next starts: finding each at its
                    // place, with what its place costs to work out, was 45 % of the CPU of a scan whose filter
                    // on a text keeps one document in eight (025 campaign, profiled pass `n1-all`).
                    let (ends, _) = ends.as_chunks::<4>();
                    let many = keep.kept() * MANY_KEPT >= keep.len();
                    if many
                        && ends.len() == keep.len()
                        && self.asked == Asked::Equal
                        && literal.len() <= WORD_TEXT
                    {
                        equal_short(ends, start, bytes, literal, keep);
                        return true;
                    }
                    if many && ends.len() == keep.len() {
                        let mut from = start;
                        keep.ask_all(|row, kept| {
                            let to = u32::from_le_bytes(ends[row]) as usize;
                            let passes = kept
                                && bytes
                                    .get(from..to)
                                    .is_some_and(|text| self.asked.passes_text(text, literal));
                            from = to;
                            passes
                        });
                        return true;
                    }
                    // Kept as plain buffers: the text of a document is read at its place, and only for the
                    // documents the conditions before left, found without a look at the others.
                    keep.ask_kept(|row| {
                        texts
                            .cell(row)
                            .is_some_and(|text| self.asked.passes(text.cmp(literal.as_slice())))
                    });
                    return true;
                }
                let mut values = texts.values();
                keep.ask_all(|row, _| {
                    // A document without a value is NULL to SQL, which no comparison keeps.
                    let found = texts.holds(row).then(|| values.next()).flatten();
                    found.is_some_and(|text| self.asked.passes(text.cmp(literal.as_slice())))
                });
                true
            }
            Literal::Int(literal) => {
                let Some(fixed) = view.fixed(&self.column) else { return false };
                if !matches!(fixed.kind(), types::INT64 | types::INT32) {
                    return false;
                }
                self.asked.rule_out(&fixed, keep, |bytes| Some(int_of(bytes)?.cmp(literal)));
                true
            }
            Literal::Double(literal) => {
                let Some(fixed) = view.fixed(&self.column) else { return false };
                // SQL compares doubles by their total order, and the double is the one the decoder puts in the
                // array: the value itself, or the integer as a double.
                match fixed.kind() {
                    types::DOUBLE => self.asked.rule_out(&fixed, keep, |bytes| {
                        Some(f64::from_le_bytes(bytes.try_into().ok()?).total_cmp(literal))
                    }),
                    types::INT64 | types::INT32 => self.asked.rule_out(&fixed, keep, |bytes| {
                        Some((int_of(bytes)? as f64).total_cmp(literal))
                    }),
                    _ => return false,
                }
                true
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_bson::{Document, RawDoc};
    use teseladb_columns::datatypes::Field;
    use teseladb_keys::columns::{ColumnsBuilder, Pieces};

    use super::*;

    fn schema() -> Schema {
        Schema::new(vec![
            Field::new("n", DataType::Int64, true),
            Field::new("amount", DataType::Float64, true),
            Field::new("country", DataType::Utf8, true),
        ])
    }

    /// Event `n`: its number, a country of three and, but for one in four, half its number as its amount.
    fn event(n: i64) -> Document {
        let doc = Document::new().with("n", n).with("country", ["ES", "FR", "PT"][n as usize % 3]);
        if n % 4 == 0 { doc } else { doc.with("amount", n as f64 / 2.0) }
    }

    fn block(pieces: Pieces, docs: &[Document]) -> Vec<u8> {
        let mut builder = ColumnsBuilder::with_pieces(pieces);
        for doc in docs {
            let bytes = doc.to_bytes().expect("a document");
            builder.add(RawDoc::from_bytes(&bytes).expect("a document"));
        }
        builder.finish().expect("a block with columns")
    }

    fn filter(conditions: &[(&str, Operator, ScalarValue)]) -> CellFilter {
        let mut filter = CellFilter::default();
        for (column, op, literal) in conditions {
            filter.push(&schema(), column, *op, literal);
        }
        filter
    }

    /// The numbers of the events of `payload` the filter keeps.
    fn kept(
        filter: &CellFilter,
        payload: &[u8],
        rows: std::ops::Range<usize>,
    ) -> Option<Vec<usize>> {
        let view = ColumnsView::parse(payload).expect("a block").rows(rows.clone());
        let mut keep = Marks::default();
        let count = filter.select(&view, &mut keep)?;
        let rows: Vec<usize> = keep.rows().map(|at| rows.start + at).collect();
        assert_eq!(rows.len(), count);
        Some(rows)
    }

    /// The reason of the filter: the documents a condition rules out are known from the cells, in a block kept as
    /// the elements of a document as in one kept as plain buffers, whole or in the part of a run a scan took.
    #[test]
    fn the_conditions_rule_out_the_documents_sql_would() {
        let docs: Vec<Document> = (0..40).map(event).collect();
        let double = |v| ScalarValue::Float64(Some(v));
        let text = |v: &str| ScalarValue::Utf8(Some(v.to_owned()));
        for pieces in [Pieces::NONE, Pieces { typed: true, ..Pieces::NONE }] {
            let payload = block(pieces, &docs);
            // An amount over 15, of the documents that hold one: n over 30 and not a multiple of four.
            let over = filter(&[("amount", Operator::Gt, double(15.0))]);
            assert_eq!(kept(&over, &payload, 0..40), Some(vec![31, 33, 34, 35, 37, 38, 39]));
            // And from Spain: n a multiple of three.
            let both = filter(&[
                ("amount", Operator::Gt, double(15.0)),
                ("country", Operator::Eq, text("ES")),
            ]);
            assert_eq!(kept(&both, &payload, 0..40), Some(vec![33, 39]));
            assert_eq!(kept(&both, &payload, 34..40), Some(vec![39]), "a part of a run");
            assert_eq!(kept(&both, &payload, 10..20), Some(vec![]));
            let ints = filter(&[
                ("n", Operator::GtEq, ScalarValue::Int64(Some(5))),
                ("n", Operator::Lt, ScalarValue::Int64(Some(8))),
                ("country", Operator::LtEq, text("FR")),
            ]);
            assert_eq!(kept(&ints, &payload, 0..40), Some(vec![6, 7]));
        }
    }

    /// The documents of a text equal to a short literal are told by a word of each text, 64 documents a word of
    /// marks, and none is looked at by itself: texts of other lengths that start as the literal does, the empty
    /// text, the last texts of the block, with no eight bytes after their start, and literals of every length a
    /// word holds. The documents kept are those the block kept as elements keeps, where each text is compared.
    #[test]
    fn the_texts_equal_to_a_short_literal_are_told_by_a_word_of_each() {
        let names = ["ES", "E", "ESP", "", "FR", "ES", "ESPANA00", "ESPANA001", "es", "ES"];
        let docs: Vec<Document> = (0..200_i64)
            .map(|n| Document::new().with("n", n).with("country", names[n as usize % names.len()]))
            .collect();
        let plain = block(Pieces { typed: true, ..Pieces::NONE }, &docs);
        let elements = block(Pieces::NONE, &docs);
        for literal in ["ES", "E", "", "ESP", "ESPANA00", "es", "PT"] {
            let equal =
                filter(&[("country", Operator::Eq, ScalarValue::Utf8(Some(literal.to_owned())))]);
            let wanted: Vec<usize> =
                (0..200).filter(|n| names[n % names.len()] == literal).collect();
            super::super::marks::documents_looked_at();
            assert_eq!(kept(&equal, &plain, 0..200), Some(wanted.clone()), "= '{literal}'");
            assert_eq!(
                super::super::marks::documents_looked_at(),
                0,
                "documents looked at one by one for = '{literal}'"
            );
            assert_eq!(kept(&equal, &elements, 0..200), Some(wanted), "= '{literal}', as elements");
            // A part of the block: its texts start after those of the documents before it.
            let part: Vec<usize> =
                (37..113).filter(|n| names[n % names.len()] == literal).collect();
            assert_eq!(kept(&equal, &plain, 37..113), Some(part), "= '{literal}', a part");
        }
        // A literal longer than a word is compared text by text.
        let long =
            filter(&[("country", Operator::Eq, ScalarValue::Utf8(Some("ESPANA001".into())))]);
        let wanted: Vec<usize> = (0..200).filter(|n| n % names.len() == 7).collect();
        assert_eq!(kept(&long, &plain, 0..200), Some(wanted));
    }

    /// A condition went through the mark of every document of its block, whatever the conditions before it had
    /// left: with 102 documents of two million kept, marking those a condition on a number and one on a text keep
    /// took 0.67 ns a row, 0.23 of it the number (example `scan_floor`). A number kept as a plain buffer answers
    /// 64 documents a word, and a condition after it looks at the documents still kept alone.
    #[test]
    fn a_condition_after_one_that_left_few_documents_looks_at_those_alone() {
        let docs: Vec<Document> = (0..1_000).map(event).collect();
        let payload = block(Pieces { typed: true, ..Pieces::NONE }, &docs);
        let view = ColumnsView::parse(&payload).expect("a block");
        // The last ten events, and of those the ones from Spain: n a multiple of three.
        let both = filter(&[
            ("n", Operator::GtEq, ScalarValue::Int64(Some(990))),
            ("country", Operator::Eq, ScalarValue::Utf8(Some("ES".to_owned()))),
        ]);
        let mut keep = Marks::default();
        super::super::marks::documents_looked_at();
        assert_eq!(both.select(&view, &mut keep), Some(4));
        assert_eq!(keep.rows().collect::<Vec<_>>(), vec![990, 993, 996, 999]);
        assert_eq!(
            super::super::marks::documents_looked_at(),
            10,
            "documents looked at one by one"
        );
    }

    /// SQL reads an integer of a column of doubles as the double it becomes, and compares doubles by their total
    /// order, a NaN above every number, but for the two zeros, which it holds equal: a filter that asked for the
    /// amounts of at least zero lost the rows of a zero below zero, which the plan's filter keeps.
    #[test]
    fn a_double_is_compared_as_sql_compares_it() {
        let docs = vec![
            Document::new().with("amount", 2.5),
            Document::new().with("amount", f64::NAN),
            Document::new().with("amount", -0.0),
            Document::new().with("amount", 0.0),
        ];
        let payload = block(Pieces::NONE, &docs);
        let double = |v| ScalarValue::Float64(Some(v));
        let over = filter(&[("amount", Operator::Gt, double(1.0))]);
        assert_eq!(kept(&over, &payload, 0..4), Some(vec![0, 1]), "a NaN is above every number");
        // Either zero asked for, each way of comparing keeps the rows of both zeros or of neither.
        for zero in [0.0, -0.0] {
            let cases: [(Operator, Option<Vec<usize>>); 5] = [
                (Operator::GtEq, Some(vec![0, 1, 2, 3])),
                (Operator::Gt, Some(vec![0, 1])),
                (Operator::LtEq, Some(vec![2, 3])),
                (Operator::Lt, Some(vec![])),
                // Left to the plan.
                (Operator::Eq, None),
            ];
            for (op, rows) in cases {
                let asked = filter(&[("amount", op, double(zero))]);
                assert_eq!(kept(&asked, &payload, 0..4), rows, "amount {op} {zero:?}");
            }
        }
        // Integers in a column of doubles.
        let ints: Vec<Document> = (0..6_i64).map(|n| Document::new().with("amount", n)).collect();
        let payload = block(Pieces::NONE, &ints);
        assert_eq!(kept(&over, &payload, 0..6), Some(vec![2, 3, 4, 5]));
    }

    /// What cannot be asked of the cells is left to the plan: the filter then says nothing of the block.
    #[test]
    fn a_condition_that_cannot_be_asked_of_the_cells_rules_nothing_out() {
        let docs: Vec<Document> = (0..8).map(event).collect();
        let payload = block(Pieces::NONE, &docs);
        // `<>`, a literal of another type than its column, a NULL and a column the schema does not have.
        let left_out = filter(&[
            ("n", Operator::NotEq, ScalarValue::Int64(Some(3))),
            ("n", Operator::Gt, ScalarValue::Float64(Some(3.0))),
            ("amount", Operator::Gt, ScalarValue::Float64(None)),
            ("other", Operator::Gt, ScalarValue::Int64(Some(3))),
        ]);
        assert!(left_out.is_empty());
        assert_eq!(kept(&left_out, &payload, 0..8), None);
        // A column of several types in the block, and one the block does not keep.
        let mixed: Vec<Document> = (0..4_i64)
            .map(|n| {
                let doc = Document::new().with("country", "ES");
                if n == 2 { doc.with("n", "two") } else { doc.with("n", n) }
            })
            .collect();
        let payload = block(Pieces::NONE, &mixed);
        let on_n = filter(&[("n", Operator::Gt, ScalarValue::Int64(Some(1)))]);
        assert_eq!(kept(&on_n, &payload, 0..4), None);
        let on_amount = filter(&[("amount", Operator::Gt, ScalarValue::Float64(Some(1.0)))]);
        assert_eq!(kept(&on_amount, &payload, 0..4), None);
        // One condition that can be asked and one that cannot: the first still rules out.
        let both = filter(&[
            ("n", Operator::Gt, ScalarValue::Int64(Some(1))),
            ("country", Operator::Eq, ScalarValue::Utf8(Some("ES".to_owned()))),
        ]);
        assert_eq!(kept(&both, &payload, 0..4), Some(vec![0, 1, 2, 3]));
    }
}
