use std::{fs, path::Path, process::Command};
use tempfile::tempdir;
fn config(dir: &Path) {
    let cfg = include_str!("../config/mysql-watch.example.toml")
        .replace("cloud-only", "file")
        .replace("../", "./")
        .replace("instance_id = \"cdb-example\"", "slow_file = \"slow.log\"");
    fs::write(dir.join("watch.toml"), cfg).unwrap();
}
fn once(dir: &Path) -> bool {
    Command::new(env!("CARGO_BIN_EXE_mysql-watch"))
        .current_dir(dir)
        .args(["--config", "watch.toml", "once", "--no-notify"])
        .output()
        .unwrap()
        .status
        .success()
}
const ROW: &str = "# Time: 2026-12-23T00:00:00Z\n# User@Host: sensitive\n# Query_time: 2.125 Lock_time: 0.1 Rows_sent: 0 Rows_examined: 9\nSET timestamp=1797984000;\nCALL sp_activity_info('secret');\n";
#[test]
fn partial_tail_restart_redaction_and_truncation() {
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    config(d);
    let p = d.join("slow.log");
    fs::write(&p, format!("{ROW}{}", ROW.trim_end())).unwrap();
    assert!(once(d));
    let file = fs::read_dir(d.join("logs"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(fs::read_to_string(&file).unwrap().lines().count(), 1);
    fs::write(&p, ROW.repeat(2)).unwrap();
    assert!(once(d));
    assert!(once(d));
    let text = fs::read_to_string(&file).unwrap();
    assert_eq!(text.lines().count(), 2);
    assert_eq!(
        text.contains("sp_activity_info"),
        cfg!(feature = "legacy-profile")
    );
    assert!(text.contains("2125"));
    assert!(!text.contains("secret") && !text.contains("sensitive"));
    fs::write(&p, ROW).unwrap();
    assert!(!once(d));
}
#[test]
fn cloud_cannot_enable_probe() {
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    fs::write(
        d.join("watch.toml"),
        include_str!("../config/mysql-watch.example.toml").replacen(
            "enabled = false",
            "enabled = true",
            1,
        ),
    )
    .unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_mysql-watch"))
        .current_dir(d)
        .args(["--config", "watch.toml", "check-config"])
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("hybrid"));
}

#[test]
fn old_history_not_returned_under_new_instance() {
    let t = tempdir().unwrap();
    let d = t.path();
    config(d);
    fs::write(d.join("slow.log"), ROW).unwrap();
    assert!(once(d));
    let cfg = d.join("watch.toml");
    fs::write(
        &cfg,
        fs::read_to_string(&cfg)
            .unwrap()
            .replace("game-primary", "different"),
    )
    .unwrap();
    for args in [
        vec!["status"],
        vec!["slow"],
        vec!["cleanup", "--dry-run"],
        vec!["report"],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_mysql-watch"))
            .current_dir(d)
            .args(["--config", "watch.toml"])
            .args(args)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("source mismatch"));
    }
}

#[test]
fn malformed_file_never_reports_success() {
    let t = tempdir().unwrap();
    let d = t.path();
    config(d);
    fs::write(d.join("slow.log"), "unexpected input\n").unwrap();
    assert!(!once(d));
    fs::write(d.join("slow.log"), ROW).unwrap();
    assert!(once(d));
}
