//! JSON written for a person to read: one value on each line, two spaces deeper for each level.

use teseladb_json::{Object, Value, WriteError, parse, to_string, to_string_pretty};

fn object(entries: &[(&str, Value)]) -> Value {
    let mut made = Object::new();
    for (key, value) in entries {
        made.insert(*key, value.clone());
    }
    Value::Object(made)
}

#[test]
fn each_value_of_an_object_and_of_an_array_has_its_line_two_spaces_deeper() {
    let plan = Value::Array(vec![object(&[(
        "Plan",
        object(&[
            ("Node Type", Value::from("Limit")),
            ("Fetch", Value::from(10_u64)),
            ("Skip", Value::Null),
            ("Plans", Value::Array(vec![object(&[("Relation Name", Value::from("orders"))])])),
            ("Output", Value::Array(vec![Value::from("id"), Value::from("city")])),
        ]),
    )])]);
    let expected = r#"[
  {
    "Plan": {
      "Node Type": "Limit",
      "Fetch": 10,
      "Skip": null,
      "Plans": [
        {
          "Relation Name": "orders"
        }
      ],
      "Output": [
        "id",
        "city"
      ]
    }
  }
]"#;
    assert_eq!(to_string_pretty(&plan).expect("no number that cannot be written"), expected);
}

#[test]
fn what_is_empty_stays_on_one_line_and_a_value_alone_is_as_it_is_written_compact() {
    assert_eq!(to_string_pretty(&Value::Array(vec![])).as_deref(), Ok("[]"));
    assert_eq!(to_string_pretty(&object(&[])).as_deref(), Ok("{}"));
    assert_eq!(
        to_string_pretty(&object(&[("a", Value::Array(vec![]))])).as_deref(),
        Ok("{\n  \"a\": []\n}")
    );
    for value in [
        Value::Null,
        Value::Bool(true),
        Value::from(-3_i64),
        Value::from(1.5),
        Value::from("a \"text\"\n"),
    ] {
        assert_eq!(to_string_pretty(&value), to_string(&value));
    }
}

#[test]
fn what_is_written_for_a_person_reads_back_as_the_same_value() {
    let value = object(&[
        ("texts", Value::Array(vec![Value::from("tab\there"), Value::from("ñ"), Value::from("")])),
        (
            "nested",
            object(&[(
                "deep",
                Value::Array(vec![Value::Array(vec![Value::from(1_u64)]), object(&[])]),
            )]),
        ),
        ("number", Value::from(0.1)),
    ]);
    let text = to_string_pretty(&value).expect("no number that cannot be written");
    assert_eq!(parse(text.as_bytes()).expect("JSON"), value);
    let not_a_number = Value::Number(teseladb_json::Number::Float(f64::NAN));
    assert_eq!(to_string_pretty(&Value::Array(vec![not_a_number])), Err(WriteError::NonFinite));
}
