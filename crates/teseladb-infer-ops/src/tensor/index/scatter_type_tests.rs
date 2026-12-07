//! ScatterElements refuses updates of another type than the data in the kernel, and a scalar data by its axis
//! (026 T374).

use crate::tests::support::OpTester;

fn refusal(t: &mut OpTester) -> String {
    t.outputs().expect_err("a refusal")
}

#[test]
fn updates_of_another_type_are_refused() {
    let mut t = OpTester::with_opset("ScatterElements", 18);
    t.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    t.add_input::<i64>(&[1], &[0]);
    t.add_input::<f64>(&[1], &[5.0]);
    t.add_output::<f32>(&[3], &[0.0; 3]);
    assert!(refusal(&mut t).contains("data type is different from updates type"));
}

#[test]
fn scalar_data_is_refused_by_its_axis() {
    let mut t = OpTester::with_opset("ScatterElements", 18);
    t.add_input::<f32>(&[], &[1.0]);
    t.add_input::<i64>(&[], &[0]);
    t.add_input::<f32>(&[], &[5.0]);
    t.add_output::<f32>(&[], &[0.0]);
    assert!(refusal(&mut t).contains("is not in valid range"));
}
