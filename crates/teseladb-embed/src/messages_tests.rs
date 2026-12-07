//! The messages of the crate's errors: what a client reads when a model file, a tokenizer or a job is refused. Each
//! names the part at fault and the values that put it out of range.

use teseladb_infer::tensor::DataType;

use crate::encoder::cross::PairError;
use crate::encoder::graph_model::GraphModelError;
use crate::encoder::input::InputError;
use crate::encoder::job::JobError;
use crate::static_model::StaticModelError;
use crate::static_model::file::StaticFileError;
use crate::tokenizer::added::AddedTokenError;
use crate::tokenizer::bpe::MergesError;
use crate::tokenizer::normalize::CharsmapError;
use crate::tokenizer::unigram::UnigramError;
use crate::tokenizer::vocab::VocabError;
use crate::weights::descriptor::Kind;

fn check<E: std::fmt::Display>(cases: &[(E, &str)]) {
    for (error, message) in cases {
        assert_eq!(error.to_string(), *message);
    }
}

#[test]
fn the_tokenizer_errors_name_the_piece_or_part_at_fault() {
    check(&[
        (MergesError::Length, "the merges are not a count and that many merges"),
        (MergesError::PieceOutOfRange(9), "a merge names the piece 9, outside the vocabulary"),
        (MergesError::Repeated(1, 2), "the pair 1 2 is merged twice"),
    ]);
    check(&[
        (UnigramError::BadScores, "the Unigram scores are not a whole number of f64"),
        (UnigramError::Empty, "the Unigram model has no scores"),
        (UnigramError::UnkOutOfRange, "the Unigram unknown token has no score"),
    ]);
    check(&[
        (VocabError::EmptyKey { index: 3 }, "piece 3 is empty"),
        (VocabError::NulInKey { index: 4 }, "piece 4 holds a NUL byte"),
        (VocabError::DuplicateKey { index: 5 }, "piece 5 is repeated"),
        (VocabError::IdTooLarge { index: 6 }, "the id of piece 6 does not fit in 31 bits"),
        (VocabError::Truncated, "the vocabulary's bytes are cut short"),
        (VocabError::BadMagic, "the bytes are not a vocabulary"),
        (VocabError::UnknownFormat(7), "vocabulary format 7 is not one this node reads"),
        (VocabError::BadLength, "the vocabulary's units are not a whole number of blocks"),
    ]);
    assert!(VocabError::TooManyEntries.to_string().starts_with("a vocabulary holds at most "));
    assert!(VocabError::TooLarge.to_string().starts_with("the vocabulary's trie needs more than "));
    check(&[
        (AddedTokenError::Empty { index: 1 }, "added token 1 has no text"),
        (AddedTokenError::Truncated, "the added tokens are cut short"),
        (AddedTokenError::Trailing, "bytes after the last added token"),
        (AddedTokenError::NotUtf8 { index: 2 }, "the text of added token 2 is not UTF-8"),
        (
            AddedTokenError::UnsupportedFlags { index: 0, flags: 2 },
            "added token 0 has flags 0x02: a normalized token or one bound to word edges is not run",
        ),
    ]);
}

#[test]
fn the_static_model_errors_name_the_part_of_the_file_at_fault() {
    check(&[
        (
            StaticModelError::TableShape { values: 10, weights: 3, dimensions: 4 },
            "a table of 10 values is not 3 rows of 4 dimensions",
        ),
        (StaticModelError::BadScale(-1.0), "the scale must be positive and finite, not -1"),
        (
            StaticModelError::TokenOutOfRange { token: 9, vocabulary: 8 },
            "token 9 outside a vocabulary of 8",
        ),
        (StaticModelError::TooManyTokens { limit: 5 }, "more than 5 tokens"),
    ]);
    check(&[
        (StaticFileError::NotStatic("graph".into()), "executor graph is not the static model's"),
        (
            StaticFileError::Vocab(VocabError::Truncated),
            "vocabulary: the vocabulary's bytes are cut short",
        ),
        (
            StaticFileError::Unigram(UnigramError::Empty),
            "Unigram scores: the Unigram model has no scores",
        ),
        (
            StaticFileError::Charsmap(CharsmapError::NotUtf8),
            "character map: the charsmap's strings are not UTF-8",
        ),
        (
            StaticFileError::AddedTokens(AddedTokenError::Trailing),
            "added tokens: bytes after the last added token",
        ),
        (
            StaticFileError::Table(StaticModelError::TooManyTokens { limit: 5 }),
            "table: more than 5 tokens",
        ),
        (
            StaticFileError::VocabularyOverRows { pieces: 10, rows: 8 },
            "a vocabulary of 10 pieces for a table of 8 rows",
        ),
        (
            StaticFileError::AddedTokenOutOfRange { id: 9, rows: 8 },
            "added token 9 outside a table of 8 rows",
        ),
        (StaticFileError::OtherBytes, "the bytes are not those of the model file that was read"),
    ]);
}

#[test]
fn the_encoder_errors_name_the_input_the_output_or_the_setting_at_fault() {
    check(&[
        (
            InputError::InputType(DataType::F32),
            format!(
                "a token input of type {}, where the encoder writes int64 or int32",
                DataType::F32
            )
            .as_str(),
        ),
        (InputError::TokenRange(7), "token 7 does not fit an int32 input"),
    ]);
    check(&[
        (
            JobError::Dimensions { requested: 3 },
            "3 dimensions are neither the model's nor one of its Matryoshka dimensions",
        ),
        (JobError::Kind(Kind::Sparse), "the embedding job does not run a model of kind Sparse"),
    ]);
    check(&[
        (
            GraphModelError::NotGraph { executor: "static" },
            "the model file is of executor 'static', not of the graph executor",
        ),
        (
            GraphModelError::Parameter("pooling"),
            "parameter pooling of the descriptor is missing or has a wrong type",
        ),
    ]);
    assert!(GraphModelError::MissingWeight { index: 2 }.to_string().ends_with("2 of its graph"));
    check(&[(
        PairError::SecondTooShort { second: 2, remove: 5 },
        "the pair must lose 5 tokens and its text has only 2 to cut",
    )]);
}
