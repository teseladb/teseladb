use crate::testing::{ask, kit};

#[test]
fn a_node_says_what_it_is() {
    let (mut kit, _) = kit();
    let s = &mut kit.session;
    let time = "2025-12-31 00:00:00+00";
    assert_eq!(ask(s, "pg_control_system", &[]), format!("1905|202610061|7|{time}"));
    // What a server of the reference that was just made says.
    let sizes = "8|8192|131072|8192|16777216|64|32|1996|2048|t|1|t";
    assert_eq!(ask(s, "pg_control_init", &[]), sizes);
    assert_eq!(ask(s, "pg_control_recovery", &[]), "0/00000000|0|0/00000000|0/00000000|f");
    assert_eq!(
        ask(s, "pg_control_checkpoint", &[]),
        format!(
            "1/02000028|1/02000000|000000010000000100000002|1|1|t|f|2:750|16384|1|0|731|1|0|1|1|0|0|{time}"
        )
    );
}
