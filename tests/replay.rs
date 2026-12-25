use std::process::Command;
#[test]
fn mdl_storm_is_one_redacted_incident() {
    let out = Command::new(env!("CARGO_BIN_EXE_mysql-watch"))
        .args(["replay", "examples/storm.json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["waiting"], 23);
    assert_eq!(v["idle"], 6);
    assert_eq!(v["severity"], "Emergency");
    assert_eq!(v["longest"], 460);
    assert_eq!(v["root"], "unknown");
    assert!(!text.contains("secret"));
}
