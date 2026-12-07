//! `indexingMethod` and `hnswOptions` of a vector field (026 FR-074, FR-077).

use teseladb_bson::{Document, Value};

use super::graph::{
    DEFAULT_MAX_EDGES, DEFAULT_NUM_EDGE_CANDIDATES, HNSW_OPTIONS, HnswOptions, INDEXING_METHOD,
    IndexingMethod, MAX_EDGES, METHOD_FLAT, METHOD_HNSW, NUM_EDGE_CANDIDATES,
};
use super::{VectorDefinition, VectorField};

const PREFIX: &str = "userCommand.indexes[0].";

fn vector() -> Document {
    Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "cosine")
}

fn def(field: Document) -> Document {
    Document::new().with("fields", Value::Array(vec![Value::Document(field)]))
}

fn options(max_edges: Option<i32>, candidates: Option<i32>) -> Document {
    let mut d = Document::new();
    if let Some(n) = max_edges {
        d.push(MAX_EDGES, n);
    }
    if let Some(n) = candidates {
        d.push(NUM_EDGE_CANDIDATES, n);
    }
    d
}

fn error(d: &Document) -> String {
    VectorDefinition::parse(d).expect_err("refused").message(PREFIX)
}

fn graph_of(d: &Document) -> super::graph::GraphOptions {
    match &VectorDefinition::parse(d).expect("valid").fields[0] {
        VectorField::Vector { graph, .. } => *graph,
        VectorField::AutoEmbed(f) => f.graph,
        other => panic!("not a vector field: {other:?}"),
    }
}

#[test]
fn hnsw_options_take_their_defaults_and_show_both_once_given() {
    let none = graph_of(&def(vector()));
    assert_eq!(none.method(), IndexingMethod::Hnsw);
    let defaults = HnswOptions {
        max_edges: DEFAULT_MAX_EDGES,
        num_edge_candidates: DEFAULT_NUM_EDGE_CANDIDATES,
    };
    assert_eq!(none.hnsw_options(), defaults);
    assert_eq!((DEFAULT_MAX_EDGES, DEFAULT_NUM_EDGE_CANDIDATES), (16, 100));
    // Without the options the definition shows none of them.
    let plain = VectorDefinition::parse(&def(vector())).expect("valid").normalized();
    assert_eq!(plain, def(vector()));

    let given = def(vector().with(HNSW_OPTIONS, options(Some(32), Some(400))));
    let parsed = graph_of(&given);
    assert_eq!(parsed.hnsw_options(), HnswOptions { max_edges: 32, num_edge_candidates: 400 });
    assert_eq!(VectorDefinition::parse(&given).expect("valid").normalized(), given);

    let half = def(vector().with(HNSW_OPTIONS, options(Some(20), None)));
    let shown = VectorDefinition::parse(&half).expect("valid").normalized();
    let want = def(vector().with(HNSW_OPTIONS, options(Some(20), Some(100))));
    assert_eq!(shown, want);
    let method = def(vector().with(INDEXING_METHOD, METHOD_HNSW));
    assert_eq!(VectorDefinition::parse(&method).expect("valid").normalized(), method);
}

#[test]
fn hnsw_options_out_of_their_bounds_are_refused() {
    let at = format!("\"{PREFIX}fields[0].{HNSW_OPTIONS}");
    let cases = [
        (options(Some(15), None), format!("{at}.{MAX_EDGES}\" must be within bounds [16..64]")),
        (options(Some(65), None), format!("{at}.{MAX_EDGES}\" must be within bounds [16..64]")),
        (
            options(None, Some(99)),
            format!("{at}.{NUM_EDGE_CANDIDATES}\" must be within bounds [100..3200]"),
        ),
        (
            options(None, Some(3201)),
            format!("{at}.{NUM_EDGE_CANDIDATES}\" must be within bounds [100..3200]"),
        ),
        (options(None, None).with("ef", 3), format!("{at}\" unrecognized field \"ef\"")),
    ];
    for (o, want) in cases {
        assert_eq!(error(&def(vector().with(HNSW_OPTIONS, o))), want);
    }
    for edge in [16, 64] {
        assert!(
            VectorDefinition::parse(&def(vector().with(HNSW_OPTIONS, options(Some(edge), None))))
                .is_ok()
        );
    }
    for c in [100, 3200] {
        assert!(
            VectorDefinition::parse(&def(vector().with(HNSW_OPTIONS, options(None, Some(c)))))
                .is_ok()
        );
    }
    assert_eq!(error(&def(vector().with(HNSW_OPTIONS, 3))), format!("{at}\" must be a document"));
    let max_edges = options(None, None).with(MAX_EDGES, "x");
    assert_eq!(
        error(&def(vector().with(HNSW_OPTIONS, max_edges))),
        format!("{at}.{MAX_EDGES}\" must be an integer")
    );
}

#[test]
fn indexing_method_is_flat_or_hnsw_and_flat_takes_no_graph_options() {
    let flat = def(vector().with(INDEXING_METHOD, METHOD_FLAT));
    assert_eq!(graph_of(&flat).method(), IndexingMethod::Flat);
    assert_eq!(VectorDefinition::parse(&flat).expect("valid").normalized(), flat);
    let at = format!("\"{PREFIX}fields[0].");
    assert_eq!(
        error(&def(vector().with(INDEXING_METHOD, "ivf"))),
        format!("{at}{INDEXING_METHOD}\" must be one of [flat, hnsw]")
    );
    let both =
        vector().with(INDEXING_METHOD, METHOD_FLAT).with(HNSW_OPTIONS, options(Some(32), None));
    // The reference search server's words (1.70.6, 026 T203).
    assert_eq!(
        error(&def(both)),
        format!(
            "\"{PREFIX}fields[0]\" {HNSW_OPTIONS} is only supported with \"{INDEXING_METHOD}: {METHOD_HNSW}\"."
        )
    );
}

#[test]
fn an_auto_embed_field_takes_the_same_options() {
    let auto = Document::new()
        .with("type", "autoEmbed")
        .with("path", "body")
        .with("model", "m")
        .with("modality", "text")
        .with(INDEXING_METHOD, METHOD_HNSW)
        .with(HNSW_OPTIONS, options(Some(48), Some(800)));
    let read = VectorDefinition::read(&def(auto.clone())).expect("valid");
    let VectorField::AutoEmbed(f) = &read.fields[0] else { panic!("an autoEmbed field") };
    assert_eq!(f.graph.hnsw_options(), HnswOptions { max_edges: 48, num_edge_candidates: 800 });
    assert_eq!(read.normalized(), def(auto));
}
