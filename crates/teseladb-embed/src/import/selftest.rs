//! The run of the imported model on a fixed set of texts the binary carries (`contracts/onnx-import.md`, step 9);
//! written with T300.

/// The texts of the run: several scripts, punctuation, digits and a symbol outside the basic plane.
pub const SELF_TEST_TEXTS: [&str; 6] = [
    "The quick brown fox jumps over the lazy dog.",
    "¿Dónde está la biblioteca más cercana a la estación?",
    "Ein kurzer Satz mit Umlauten: Größe, Übung und Ärger.",
    "文档存储在每个节点上。",
    "Numbers 12345, symbols #@% and an emoji 🙂.",
    "a",
];
