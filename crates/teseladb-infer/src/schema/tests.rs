// Origin: edf4cde4184638075a81345b5dc7d6dc0203b7d88581df829ce7b92a2ba1f9e1
// Origin: cf5c50755f7110f712422930c8f4acccd1a4437bec522ecddd7670805ab1970f
//! Tests of the schemas and their registry (026 T214), from the original's tests of operator registration and of the
//! registry manager, and the registry against the pinned schemas: `testdata/schemas.tsv` has one line per schema
//! version in scope and `testdata/resolve.tsv` the version each opset of the executor resolves.

use teseladb_names::{ONNX_DOMAIN_CONTRIB, ONNX_DOMAIN_ML};

use super::*;
use crate::miri_sample::sample;
use crate::model::{Attribute, Graph, Model, Opset};

mod builders;

const SCHEMAS_TSV: &str = include_str!("testdata/schemas.tsv");
const RESOLVE_TSV: &str = include_str!("testdata/resolve.tsv");

fn domain_of(index: &str) -> &'static str {
    if index == "0" { "" } else { ONNX_DOMAIN_CONTRIB }
}

/// Under Miri, every this many rows of a pinned table are checked ([`crate::miri_sample`]); natively, all of them.
const TABLE_MIRI_STRIDE: usize = 10;

fn lines(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.lines().filter(|l| !l.starts_with('#')).map(|l| l.split('\t').collect())
}

const TEST_OUTPUT: &[FormalParameter] = &[single("output_1", "tensor(int32)")];

/// The original's test schema: one output of `tensor(int32)`.
const fn test_schema(name: &'static str, domain: &'static str, since: i64) -> OpSchema {
    OpSchema {
        name,
        domain,
        since_version: since,
        outputs: TEST_OUTPUT,
        min_output: 1,
        max_output: 1,
        ..EMPTY
    }
}

// FormalParamTest.Success
#[test]
fn formal_parameter_keeps_its_name_and_type() {
    let p = single("input", "tensor(int32)");
    assert_eq!(p.name, "input");
    assert_eq!(p.type_str, "tensor(int32)");
}

// OpRegistrationTest.OpRegTest
#[test]
fn schema_with_typed_inputs_and_output() {
    const S: OpSchema = OpSchema {
        name: "__TestOpReg",
        inputs: &[single("input_1", "tensor(int32)"), single("input_2", "tensor(int32)")],
        outputs: TEST_OUTPUT,
        min_input: 2,
        max_input: 2,
        min_output: 1,
        max_output: 1,
        ..EMPTY
    };
    let s = S;
    assert_eq!(s.inputs.len(), 2);
    assert_eq!(s.inputs[0].name, "input_1");
    assert_eq!(s.allowed_types(&s.inputs[0]), ["tensor(int32)"]);
    assert_eq!(s.inputs[1].name, "input_2");
    assert_eq!(s.allowed_types(&s.inputs[1]), ["tensor(int32)"]);
    assert_eq!(s.outputs.len(), 1);
    assert_eq!(s.outputs[0].name, "output_1");
    assert_eq!(s.allowed_types(&s.outputs[0]), ["tensor(int32)"]);
}

// OpRegistrationTest.TypeConstraintTest
#[test]
fn type_constraint_gives_its_types_to_each_parameter() {
    let floats = ["tensor(float16)", "tensor(float)", "tensor(double)"];
    const S: OpSchema = OpSchema {
        name: "__TestTypeConstraint",
        inputs: &[single("input_1", "T"), single("input_2", "T")],
        outputs: &[single("output_1", "T")],
        type_constraints: &[TypeConstraint {
            param: "T",
            allowed: &["tensor(float16)", "tensor(float)", "tensor(double)"],
        }],
        ..EMPTY
    };
    let s = S;
    for p in s.inputs.iter().chain(s.outputs) {
        assert_eq!(s.allowed_types(p), floats);
    }
}

// OpRegistrationTest.AttributeDefaultValueTest
#[test]
fn attributes_with_default_values() {
    const S: OpSchema = OpSchema {
        attributes: &[
            with_default("my_attr_int", AttrDefault::Int(99)),
            with_default("my_attr_float", AttrDefault::Float(0.99)),
            with_default("my_attr_string", AttrDefault::String("99")),
        ],
        ..EMPTY
    };
    let s = S;
    assert_eq!(s.attributes.len(), 3);
    let int = s.attribute("my_attr_int").unwrap();
    assert_eq!(
        (int.ty, int.required, int.default),
        (AttrType::Int, false, Some(AttrDefault::Int(99)))
    );
    let float = s.attribute("my_attr_float").unwrap();
    assert_eq!(float.ty, AttrType::Float);
    assert!(!float.required);
    assert_eq!(float.default, Some(AttrDefault::Float(0.99)));
    let string = s.attribute("my_attr_string").unwrap();
    assert_eq!(string.ty, AttrType::String);
    assert!(!string.required);
    assert_eq!(string.default, Some(AttrDefault::String("99")));
}

// OpRegistrationTest.AttributeDefaultValueListTest
#[test]
fn attributes_with_default_lists() {
    const S: OpSchema = OpSchema {
        attributes: &[
            with_default("my_attr_ints", AttrDefault::Ints(&[98, 99, 100])),
            with_default("my_attr_floats", AttrDefault::Floats(&[0.98, 0.99, 1.00])),
            with_default("my_attr_strings", AttrDefault::Strings(&["98", "99", "100"])),
        ],
        ..EMPTY
    };
    let s = S;
    let ints = s.attribute("my_attr_ints").unwrap();
    assert_eq!((ints.ty, ints.required), (AttrType::Ints, false));
    assert_eq!(ints.default, Some(AttrDefault::Ints(&[98, 99, 100])));
    let floats = s.attribute("my_attr_floats").unwrap();
    assert_eq!((floats.ty, floats.required), (AttrType::Floats, false));
    assert_eq!(floats.default, Some(AttrDefault::Floats(&[0.98, 0.99, 1.00])));
    let strings = s.attribute("my_attr_strings").unwrap();
    assert_eq!((strings.ty, strings.required), (AttrType::Strings, false));
    assert_eq!(strings.default, Some(AttrDefault::Strings(&["98", "99", "100"])));
}

// The original's registry test OpsetRegTest_WrongDomain
#[test]
fn op_set_with_schemas_of_another_domain_is_refused() {
    let schemas = [test_schema("Op1", "Domain1", 1), test_schema("Op2", "Domain1", 1)];
    let mut registry = CustomRegistry::new();
    assert!(registry.register_op_set(&schemas, "WrongDomain", 0, 1).is_err());
}

// FeatureVectorizerTest.TraditionalMlOpTest: the domain of classical learning is out of scope.
#[test]
fn operators_of_the_classical_learning_domain_do_not_resolve() {
    assert!(schema("CastMap", 1, ONNX_DOMAIN_ML).is_none());
    assert!(schema("FeatureVectorizer", 1, ONNX_DOMAIN_ML).is_none());
}

// SchemaRegistryManager.search_onnx_op
#[test]
fn manager_finds_a_standard_operator() {
    let manager = SchemaRegistryManager::new();
    assert_eq!(manager.schema("Gemm", 10, "").map(|s| s.since_version), Some(9));
}

// SchemaRegistryManager.search_memcpy_op and search_memcpy_op_wrong_version: the copies between devices are out of
// scope, so neither version resolves.
#[test]
fn manager_does_not_find_the_copy_between_devices() {
    let manager = SchemaRegistryManager::new();
    assert!(manager.schema("MemcpyToHost", 1, "").is_none());
    assert!(manager.schema("MemcpyToHost", 9999, "").is_none());
}

// SchemaRegistryManager.search_custom_op_wrong_opset_version
#[test]
fn manager_does_not_find_an_unregistered_custom_operator() {
    let manager = SchemaRegistryManager::new();
    assert!(manager.schema("Op1", 99, "Domain1").is_none());
}

fn since(s: Option<OpSchema>) -> Option<i64> {
    s.map(|s| s.since_version)
}

// SchemaRegistryManager.OpsetRegTest
#[test]
fn registries_of_several_opsets_through_a_manager() {
    let schema_v1 = [test_schema("Op1", "Domain1", 1), test_schema("Op2", "Domain1", 1)];
    let mut registry = CustomRegistry::new();
    registry.register_op_set(&schema_v1, "Domain1", 0, 1).unwrap();
    assert_eq!(registry.schema("Op1", 1, "Domain1").unwrap().name, "Op1");
    assert_eq!(registry.schema("Op2", 1, "Domain1").unwrap().name, "Op2");
    assert!(registry.schema("Op1", 1, "WrongDomain").is_none());
    assert!(registry.schema("WrongOp", 1, "Domain1").is_none());
    assert!(registry.schema("Op1", 2, "Domain1").is_none());
    assert!(registry.schema("Op1", 0, "Domain1").is_none());

    let schema_v2 = [test_schema("Op1", "Domain1", 2)];
    assert!(registry.register_op_set(&schema_v2, "Domain1", 1, 2).is_err());
    let domain2 = [test_schema("Op2", "Domain2", 1)];
    registry.register_op_set(&domain2, "Domain2", 0, 1).unwrap();
    assert_eq!(registry.schema("Op1", 1, "Domain1").unwrap().name, "Op1");
    assert_eq!(registry.schema("Op2", 1, "Domain2").unwrap().name, "Op2");
    assert!(registry.register_op_set(&schema_v1, "Domain1", 0, 1).is_err());

    let mut manager = SchemaRegistryManager::new();
    manager.register_registry(registry);
    let registry2 = manager.register_registry(CustomRegistry::new());
    manager.registry_mut(registry2).register_op_set(&schema_v2, "Domain1", 1, 2).unwrap();
    assert!(manager.registry(registry2).schema("Op1", 1, "Domain1").is_none());
    assert!(manager.registry(registry2).schema("Op1", 2, "Domain1").is_some());
    assert!(manager.registry(registry2).schema("Op1", 3, "Domain1").is_none());

    let mut registry3 = CustomRegistry::new();
    registry3.register_op_set(&schema_v2, "Domain1", 1, 3).unwrap();
    assert!(registry3.schema("Op1", 3, "Domain1").is_some());

    assert_eq!(since(manager.schema("Op1", 1, "Domain1")), Some(1));
    assert_eq!(since(manager.schema("Op1", 2, "Domain1")), Some(2));
    assert_eq!(since(manager.schema("Op2", 1, "Domain1")), Some(1));
    assert_eq!(since(manager.schema("Op2", 2, "Domain1")), Some(1));

    let registry_v5 = manager.register_registry(CustomRegistry::new());
    let schema_v5 = [
        test_schema("Op3", "Domain1", 4),
        test_schema("Op4", "Domain1", 5),
        test_schema("Op5", "Domain1", 1),
    ];
    manager.registry_mut(registry_v5).register_op_set(&schema_v5, "Domain1", 4, 5).unwrap();
    assert_eq!(since(manager.schema("Op4", 5, "Domain1")), Some(5));
    assert!(manager.schema("Op4", 4, "Domain1").is_none());
    assert!(manager.schema("Op1", 5, "Domain1").is_none());
    assert_eq!(since(manager.schema("Op3", 5, "Domain1")), Some(4));
    assert_eq!(since(manager.schema("Op3", 4, "Domain1")), Some(4));
    assert_eq!(since(manager.schema("Op5", 5, "Domain1")), Some(1));
    assert_eq!(since(manager.schema("Op5", 1, "Domain1")), Some(1));
}

/// The same schema twice keeps the first, as the original does; a schema newer than the opset is refused; an opset of
/// a domain out of scope holds no schema.
#[test]
fn an_op_set_keeps_a_repeated_schema_once_and_refuses_one_past_its_opset() {
    let twice = [test_schema("Op1", "Domain1", 1), test_schema("Op1", "Domain1", 1)];
    let mut registry = CustomRegistry::new();
    registry.register_op_set(&twice, "Domain1", 0, 1).expect("the first stays");
    assert_eq!(since(registry.schema("Op1", 1, "Domain1")), Some(1));
    let newer = [test_schema("Op1", "Domain2", 3)];
    assert!(matches!(
        CustomRegistry::new().register_op_set(&newer, "Domain2", 0, 2),
        Err(RegistryError::VersionAboveOpset { version: 3, opset: 2, .. })
    ));
    assert!(opset_schemas("no.such.domain", 1).is_empty());
}

fn option_letter(o: FormalOption) -> &'static str {
    match o {
        FormalOption::Single => "S",
        FormalOption::Optional => "O",
        FormalOption::Variadic => "V",
    }
}

fn formal_text(params: &[FormalParameter]) -> String {
    params
        .iter()
        .map(|p| {
            format!(
                "{}:{}:{}:{}",
                p.name,
                p.type_str,
                option_letter(p.option),
                u8::from(p.homogeneous)
            )
        })
        .collect::<Vec<_>>()
        .join(";")
}

fn type_name(t: AttrType) -> &'static str {
    match t {
        AttrType::Float => "Float",
        AttrType::Int => "Int",
        AttrType::String => "String",
        AttrType::Tensor => "Tensor",
        AttrType::Graph => "Graph",
        AttrType::TypeProto => "TypeProto",
        AttrType::Floats => "Floats",
        AttrType::Ints => "Ints",
        AttrType::Strings => "Strings",
        AttrType::Tensors => "Tensors",
        AttrType::Graphs => "Graphs",
        AttrType::TypeProtos => "TypeProtos",
        AttrType::SparseTensor => "SparseTensor",
        AttrType::SparseTensors => "SparseTensors",
    }
}

/// A default as the fixture writes it, in JSON, with floats compared as `f32`.
fn default_matches(default: Option<AttrDefault>, text: &str) -> bool {
    let floats = |t: &str| -> Vec<f32> {
        t.trim_matches(['[', ']'])
            .split(',')
            .filter(|x| !x.trim().is_empty())
            .map(|x| x.trim().parse::<f64>().unwrap() as f32)
            .collect()
    };
    let strings = |t: &str| -> Vec<String> {
        t.trim_matches(['[', ']'])
            .split(", ")
            .filter(|x| !x.is_empty())
            .map(|x| x.trim_matches('"').to_string())
            .collect()
    };
    match default {
        None => text.is_empty(),
        Some(AttrDefault::Float(f)) => floats(text) == [f],
        Some(AttrDefault::Int(i)) => text.parse::<i64>().ok() == Some(i),
        Some(AttrDefault::String(s)) => text == format!("\"{s}\""),
        Some(AttrDefault::Floats(v)) => floats(text) == v,
        Some(AttrDefault::Ints(v)) => {
            let got: Vec<i64> = text
                .trim_matches(['[', ']'])
                .split(',')
                .filter(|x| !x.trim().is_empty())
                .map(|x| x.trim().parse().unwrap())
                .collect();
            got == v
        }
        Some(AttrDefault::Strings(v)) => strings(text) == v,
    }
}

/// The original's checker refuses a node with more values than its schema declares when the last is not variadic; here
/// the count of [`OpSchema::verify`] refuses it first, because no such schema takes more values than it declares.
#[test]
fn every_schema_counts_no_more_values_than_it_declares() {
    let variadic = |formal: &[FormalParameter]| {
        formal.last().is_some_and(|p| p.option == FormalOption::Variadic)
    };
    for r in registry::all() {
        let s = r.schema;
        let label = format!("{} {}", s.name, s.since_version);
        assert!(variadic(s.inputs) || s.max_input <= s.inputs.len(), "{label} inputs");
        assert!(variadic(s.outputs) || s.max_output <= s.outputs.len(), "{label} outputs");
    }
    // A node with one input more than Relu declares.
    let relu = registry::schema("Relu", 14, "").expect("Relu");
    let node = Node {
        name: "r".to_string(),
        domain: String::new(),
        op_type: "Relu".to_string(),
        overload: String::new(),
        version: 14,
        inputs: vec![Some(0), Some(1)],
        outputs: vec![Some(2)],
        attributes: Vec::new(),
    };
    let err = relu.schema.verify(&node).expect_err("two inputs");
    assert!(matches!(err, SchemaError::Count { what: "input", count: 2, .. }), "{err}");
}

// Each operator in scope, with each of its versions, against the pinned schemas.
#[test]
fn every_schema_in_scope_matches_the_pinned_one() {
    let rows: Vec<Vec<&str>> = lines(SCHEMAS_TSV).collect();
    assert_eq!(registry::all().count(), rows.len());
    for f in sample(rows, TABLE_MIRI_STRIDE) {
        let domain = domain_of(f[0]);
        let since: i64 = f[2].parse().unwrap();
        // A version older than the lowest opset is the one that opset reaches.
        let opset = since.max(domain_range(domain).unwrap().min);
        let r = schema(f[1], opset, domain).unwrap_or_else(|| panic!("{} {since} not found", f[1]));
        let s = r.schema;
        let label = format!("{}:{}", f[1], since);
        assert_eq!(s.since_version, since, "{label}");
        assert_eq!(u8::from(s.deprecated).to_string(), f[3], "{label} deprecated");
        let counts = [s.min_input, s.max_input, s.min_output, s.max_output].map(|c| c.to_string());
        assert_eq!(counts, [f[4], f[5], f[6], f[7]], "{label} counts");
        assert_eq!(formal_text(s.inputs), f[8], "{label} inputs");
        assert_eq!(formal_text(s.outputs), f[9], "{label} outputs");
        let attrs: Vec<&str> = f[10].split(';').filter(|a| !a.is_empty()).collect();
        assert_eq!(s.attributes.len(), attrs.len(), "{label} attributes");
        for (a, text) in s.attributes.iter().zip(attrs) {
            let parts: Vec<&str> = text.splitn(4, ':').collect();
            assert_eq!(a.name, parts[0], "{label}");
            assert_eq!(type_name(a.ty), parts[1], "{label} {}", a.name);
            assert_eq!(u8::from(a.required).to_string(), parts[2], "{label} {}", a.name);
            assert!(
                default_matches(a.default, parts[3]),
                "{label} {} default {}",
                a.name,
                parts[3]
            );
        }
        let constraints: Vec<String> = s
            .type_constraints
            .iter()
            .map(|c| format!("{}={}", c.param, c.allowed.join(",")))
            .collect();
        assert_eq!(constraints.join(";"), f[11], "{label} constraints");
        assert_eq!(u8::from(s.inference).to_string(), f[12], "{label} inference");
    }
}

// Each operator resolved by domain, name and opset as the pinned version resolves it.
#[test]
fn every_opset_resolves_the_pinned_version() {
    for f in sample(lines(RESOLVE_TSV), TABLE_MIRI_STRIDE) {
        let opset: i64 = f[2].parse().unwrap();
        let got = schema(f[1], opset, domain_of(f[0])).map_or(0, |r| r.schema.since_version);
        assert_eq!(got.to_string(), f[3], "{} at opset {opset}", f[1]);
    }
}

#[test]
fn opsets_outside_the_executor_range_resolve_nothing() {
    assert!(schema("Add", 6, "").is_none());
    assert!(schema("Add", 27, "").is_none());
    assert!(schema("Attention", 2, ONNX_DOMAIN_CONTRIB).is_none());
    assert_eq!(
        schema("Add", 26, teseladb_names::ONNX_DOMAIN_STANDARD).map(|r| r.schema.since_version),
        Some(14)
    );
    assert_eq!(opset_schemas("", 6).len(), 0);
    let opset13 = opset_schemas("", 13);
    assert!(opset13.iter().any(|r| r.schema.name == "Softmax" && r.schema.since_version == 13));
    assert!(!opset13.iter().any(|r| r.schema.name == "Gelu"));
}

fn node(op: &str, domain: &str, version: i64) -> Node {
    Node {
        name: "n".into(),
        domain: domain.into(),
        op_type: op.into(),
        overload: String::new(),
        version,
        inputs: vec![Some(0), Some(1)],
        outputs: vec![Some(2)],
        attributes: vec![],
    }
}

// An operator out of scope comes back with its domain, its name and its version.
#[test]
fn operator_out_of_scope_is_named_with_domain_and_version() {
    let err = resolve(&node("Resize", "", 13)).unwrap_err();
    assert_eq!(
        err,
        SchemaError::NotFound { domain: String::new(), name: "Resize".into(), version: 13 }
    );
    assert_eq!(
        err.to_string(),
        format!(
            "operator {}:Resize of opset 13 is not supported",
            teseladb_names::ONNX_DOMAIN_STANDARD
        )
    );
    let err = resolve(&node("BeamSearch", ONNX_DOMAIN_CONTRIB, 1)).unwrap_err();
    assert!(err.to_string().contains("BeamSearch"));
    assert_eq!(resolve(&node("Add", "", 13)).unwrap().schema.since_version, 13);
}

#[test]
fn verify_checks_counts_values_and_attributes() {
    let add = resolve(&node("Add", "", 14)).unwrap().schema;
    assert_eq!(add.verify(&node("Add", "", 14)), Ok(()));
    let mut n = node("Add", "", 14);
    n.inputs.push(Some(3));
    assert!(matches!(add.verify(&n), Err(SchemaError::Count { count: 3, .. })));
    let mut n = node("Add", "", 14);
    n.inputs[1] = None;
    assert!(matches!(add.verify(&n), Err(SchemaError::MissingSingle { index: 1, .. })));
    let mut n = node("Add", "", 14);
    n.attributes.push(Attribute { name: "axis".into(), value: AttrValue::Int(1) });
    assert!(matches!(add.verify(&n), Err(SchemaError::UnknownAttribute { .. })));
    n.attributes[0].name = "__internal".into();
    assert_eq!(add.verify(&n), Ok(()));

    let softmax = resolve(&node("Softmax", "", 13)).unwrap().schema;
    let mut n = node("Softmax", "", 13);
    n.inputs.pop();
    n.attributes.push(Attribute { name: "axis".into(), value: AttrValue::Float(1.0) });
    assert!(matches!(
        softmax.verify(&n),
        Err(SchemaError::AttributeType { expected: AttrType::Int, actual: AttrType::Float, .. })
    ));
    n.attributes[0].value = AttrValue::Int(1);
    n.attributes.push(Attribute { name: "axis".into(), value: AttrValue::Int(0) });
    assert!(matches!(softmax.verify(&n), Err(SchemaError::DuplicateAttribute { .. })));

    let cast = resolve(&node("Cast", "", 13)).unwrap().schema;
    let mut n = node("Cast", "", 13);
    n.inputs.pop();
    assert_eq!(cast.verify(&n), Err(SchemaError::MissingAttribute { name: "to".into() }));

    let split = resolve(&node("Split", "", 18)).unwrap().schema;
    let mut n = node("Split", "", 18);
    n.outputs = vec![Some(2), Some(3), Some(4)];
    assert_eq!(split.verify(&n), Ok(()));
}

#[test]
fn deprecated_version_is_refused() {
    let s = OpSchema { name: "Old", deprecated: true, since_version: 3, ..EMPTY };
    assert_eq!(
        s.verify(&node("Old", "", 3)),
        Err(SchemaError::Deprecated { name: "Old".into(), since: 3 })
    );
}

// The version of the binary's set of operators, and the lowest that runs a model.
#[test]
fn operator_set_version_of_the_binary() {
    assert_eq!(OPERATOR_SET_VERSION, 1);
    let graph = Graph { nodes: vec![node("Add", "", 14)], ..Graph::default() };
    let model = Model {
        opsets: vec![Opset { domain: String::new(), version: 14 }],
        graph,
        functions: vec![],
    };
    assert_eq!(min_operator_set(&model), Ok(1));
    let graph = Graph { nodes: vec![node("Resize", "", 14)], ..Graph::default() };
    let model = Model { opsets: vec![], graph, functions: vec![] };
    assert!(matches!(min_operator_set(&model), Err(SchemaError::NotFound { .. })));
}
