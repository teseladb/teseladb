//! The tokenizer sections of a graph model file (`contracts/model-catalog.md`, «Tensores de cada ejecutor»): the
//! importer writes the whole tokenizer read from `tokenizer.json`, the settings read back are those it wrote, and the
//! reader refuses a file with a tokenizer setting or tensor missing or one that its tokenizer does not have.

use teseladb_infer::onnx::NoExternalFiles;

use super::tokenizer_config::{Parts, TEMPLATE};
use super::{embedding_graph, model_of, options, registry};
use crate::convert::tokenizer::Cap;
use crate::executor::{
    NO_TOKEN, PARAM_SCALE, PARAM_TOKENIZER_BYTE_LEVEL, PARAM_TOKENIZER_CLS_ID,
    PARAM_TOKENIZER_LOWERCASE, PARAM_TOKENIZER_PADDING_SIDE, PARAM_TOKENIZER_PAIR_TEMPLATE,
    PARAM_TOKENIZER_UNKNOWN_ID, TENSOR_ADDED_TOKENS, TENSOR_BPE_MERGES, TENSOR_UNIGRAM_SCORES,
};
use crate::import::{ImportTokenizer, TokenizerConfig, import_onnx};
use crate::tokenizer::graph_settings::GraphTokenizerSettings;
use crate::weights::descriptor::{Descriptor, Kind, ParamValue, Parameter};
use crate::weights::format::DType;
use crate::weights::model_file::{ModelFile, ModelFileError};
use crate::weights::model_writer::{TensorData, WriteError, write_model};

fn imported(t: &TokenizerConfig) -> Vec<u8> {
    import_onnx(
        &model_of(&embedding_graph()),
        &NoExternalFiles,
        t,
        &options(Kind::Embedding),
        &registry(),
    )
    .expect("the model is imported")
    .file
}

fn config(parts: &Parts<'_>) -> TokenizerConfig {
    TokenizerConfig::from_json(parts.json().as_bytes(), Cap::None).expect("the tokenizer is read")
}

/// The file written again with `edit` applied to its descriptor and tensors: the reader's answer.
fn rewritten(
    file: &[u8],
    edit: impl FnOnce(&mut Descriptor<'_>, &mut Vec<TensorData<'_>>),
) -> Result<Vec<u8>, WriteError> {
    let model = ModelFile::parse(file).unwrap();
    let mut descriptor = model.descriptor().clone();
    let shapes: Vec<Vec<u64>> = model.tensors().iter().map(|t| t.shape().dims().to_vec()).collect();
    let mut tensors: Vec<TensorData<'_>> = model
        .tensors()
        .iter()
        .zip(&shapes)
        .map(|(t, shape)| TensorData { name: t.name(), dtype: t.dtype(), shape, bytes: t.bytes() })
        .collect();
    edit(&mut descriptor, &mut tensors);
    write_model(&descriptor, model.graph(), &tensors)
}

#[test]
fn the_importer_writes_the_whole_tokenizer_and_reads_it_back() {
    let t = config(&Parts::bert());
    let file = imported(&t);
    let model = ModelFile::parse(&file).unwrap();
    let settings = GraphTokenizerSettings::from_descriptor(model.descriptor()).unwrap();
    assert_eq!(settings, t.settings());
    assert_eq!(
        (settings.post.cls_id, settings.post.sep_id, settings.post.pad_id),
        (Some(2), Some(3), 0)
    );
    assert_eq!(settings.post.pair_template, "CLS A SEP B:1 SEP:1");
    assert_eq!(settings.post.max_tokens, 128);
    let added = model.tensor(TENSOR_ADDED_TOKENS).expect("the added tokens");
    let converted = t.converted().unwrap().tensors();
    let original = converted.iter().find(|x| x.name == TENSOR_ADDED_TOKENS).unwrap();
    assert_eq!(added.bytes(), original.bytes);
}

/// 026 T325: the node reads the tokenizer back from the model file alone, and it cuts as the one the import read.
#[test]
fn the_tokenizer_of_the_model_file_cuts_as_the_one_the_import_read() {
    use crate::encoder::cross::{PairInput, PairTruncation, encode_pair};
    use crate::encoder::input::{Prefixes, TextTokenizer};
    use crate::tokenizer::graph::{GraphTokenizer, file_merges};
    use crate::tokenizer::stream::Scratch;
    let file = imported(&config(&Parts::bert()));
    let model = ModelFile::parse(&file).unwrap();
    let merges = file_merges(&model).unwrap();
    assert!(merges.is_none(), "a WordPiece tokenizer has no merges");
    let t = GraphTokenizer::of_file(&model, merges.as_ref()).unwrap();
    let mut out = Vec::new();
    TextTokenizer::encode(&t, "Hola mundos", usize::MAX, &mut Scratch::default(), &mut out);
    assert_eq!(out, [4, 5, 6]);
    assert_eq!(TextTokenizer::special_tokens(&t), (&[2][..], &[3][..]));
    let input = PairInput {
        tokenizer: &t,
        prefixes: Prefixes { query: "", document: "" },
        max_tokens: 64,
        truncation: PairTruncation::LongestFirst,
    };
    let pair = encode_pair(&input, "hola", "mundos", &mut Scratch::default(), &mut out).unwrap();
    assert_eq!(out, [2, 4, 3, 5, 6, 3], "[CLS] A [SEP] B [SEP]");
    assert_eq!(pair.second, 3, "type 1 from the second text");
}

/// 026 T317: the node's tokenizer of a graph model, read from the file alone, gives the ids the importer's tokenizer
/// gives, with the special tokens apart so that the input step puts the prefix inside them.
#[test]
fn the_node_reads_the_tokenizer_of_a_graph_model_from_its_file() {
    use crate::encoder::file_tokenizer::{FileTokenizer, merges_of};
    use crate::encoder::input::{TextTokenizer, encode_text};
    use crate::tokenizer::stream::Scratch;
    let t = config(&Parts::bert());
    let file = imported(&t);
    let model = ModelFile::parse(&file).unwrap();
    let merges = merges_of(&model).unwrap();
    assert!(merges.is_none(), "a WordPiece tokenizer has no merges");
    let node = FileTokenizer::new(&model, merges.as_ref()).unwrap();
    assert_eq!(node.special_tokens(), (&[2][..], &[3][..]));
    let mut scratch = Scratch::new();
    for text in ["hello world", "the quick brown fox", ""] {
        let mut ids = Vec::new();
        let cut = encode_text(&node, "", text, 128, &mut scratch, &mut ids);
        assert!(!cut);
        assert_eq!(ids, t.encode(text, 128), "{text:?}");
    }
    // Cut to the maximum length, both special tokens kept.
    let mut ids = Vec::new();
    assert!(encode_text(&node, "", "hello world hello world", 4, &mut scratch, &mut ids));
    assert_eq!(ids.len(), 4);
    assert_eq!((ids[0], ids[3]), (2, 3));
}

#[test]
fn the_pair_template_of_each_post_processor() {
    let roberta = r#"{"type": "RobertaProcessing", "sep": ["[SEP]", 3], "cls": ["[CLS]", 2],
        "trim_offsets": true, "add_prefix_space": false}"#;
    let types = TEMPLATE.replace(r#""type_id": 1"#, r#""type_id": 0"#);
    for (post_processor, want, cls) in [
        (TEMPLATE, "CLS A SEP B:1 SEP:1", 2),
        (
            r#"{"type": "BertProcessing", "sep": ["[SEP]", 3], "cls": ["[CLS]", 2]}"#,
            "CLS A SEP B:1 SEP:1",
            2,
        ),
        (roberta, "CLS A SEP SEP B SEP", 2),
        (&types, "CLS A SEP B SEP", 2),
        ("null", "A B", NO_TOKEN),
    ] {
        let t = config(&Parts { post_processor, ..Parts::bert() });
        let file = imported(&t);
        let d = ModelFile::parse(&file).unwrap().descriptor().clone();
        assert_eq!(
            d.parameter(PARAM_TOKENIZER_PAIR_TEMPLATE).and_then(ParamValue::as_text),
            Some(want)
        );
        assert_eq!(d.parameter(PARAM_TOKENIZER_CLS_ID).and_then(ParamValue::as_uint), Some(cls));
    }
}

#[test]
fn a_pair_template_with_another_special_token_is_refused_with_its_name() {
    let other = TEMPLATE.replacen(
        r#"{"Sequence": {"id": "B", "type_id": 1}}"#,
        r#"{"SpecialToken": {"id": "[UNK]", "type_id": 1}}, {"Sequence": {"id": "B", "type_id": 1}}"#,
        1,
    );
    let other = other.replacen(
        r#""special_tokens": {"#,
        r#""special_tokens": {"[UNK]": {"id": "[UNK]", "ids": [1], "tokens": ["[UNK]"]}, "#,
        1,
    );
    let error = TokenizerConfig::from_json(
        Parts { post_processor: &other, ..Parts::bert() }.json().as_bytes(),
        Cap::None,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("[UNK]"), "{error}");
}

#[test]
fn a_graph_file_without_a_tokenizer_setting_or_tensor_is_refused() {
    let file = imported(&config(&Parts::bert()));
    for key in [
        PARAM_TOKENIZER_UNKNOWN_ID,
        PARAM_TOKENIZER_LOWERCASE,
        PARAM_TOKENIZER_CLS_ID,
        PARAM_TOKENIZER_PADDING_SIDE,
    ] {
        let error = rewritten(&file, |d, _| d.architecture.retain(|p| p.key != key)).unwrap_err();
        assert_eq!(error, WriteError::Invalid(ModelFileError::MissingParameter(key)));
    }
    let error = rewritten(&file, |_, t| t.retain(|t| t.name != TENSOR_ADDED_TOKENS)).unwrap_err();
    assert_eq!(error, WriteError::Invalid(ModelFileError::MissingTensor(TENSOR_ADDED_TOKENS)));
}

#[test]
fn a_graph_file_with_a_setting_or_tensor_its_tokenizer_does_not_have_is_refused() {
    let file = imported(&config(&Parts::bert()));
    for key in [PARAM_TOKENIZER_BYTE_LEVEL, PARAM_SCALE] {
        let error = rewritten(&file, |d, _| {
            d.architecture.push(Parameter { key, value: ParamValue::UInt(1) });
        })
        .unwrap_err();
        assert_eq!(error, WriteError::Invalid(ModelFileError::UnexpectedParameter(key.to_owned())));
    }
    static SHAPE: [u64; 1] = [8];
    static ZEROS: [u8; 64] = [0; 64];
    for (name, dtype, len) in
        [(TENSOR_UNIGRAM_SCORES, DType::F64, 64), (TENSOR_BPE_MERGES, DType::U8, 8)]
    {
        let error = rewritten(&file, |_, t| {
            t.push(TensorData { name, dtype, shape: &SHAPE, bytes: &ZEROS[..len] });
        })
        .unwrap_err();
        assert_eq!(error, WriteError::Invalid(ModelFileError::UnexpectedTensor(name.to_owned())));
    }
}

#[test]
fn a_graph_file_with_a_setting_out_of_its_range_is_refused() {
    let file = imported(&config(&Parts::bert()));
    for (key, value) in [
        (PARAM_TOKENIZER_PAIR_TEMPLATE, ParamValue::Text("A")),
        (PARAM_TOKENIZER_PADDING_SIDE, ParamValue::Text("middle")),
        (PARAM_TOKENIZER_CLS_ID, ParamValue::UInt(NO_TOKEN + 1)),
    ] {
        let error = rewritten(&file, |d, _| {
            d.architecture.retain(|p| p.key != key);
            d.architecture.push(Parameter { key, value });
        })
        .unwrap_err();
        assert_eq!(error, WriteError::Invalid(ModelFileError::InvalidParameter(key)));
    }
}
