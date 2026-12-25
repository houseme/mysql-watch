use std::{fs, path::Path, process::Command};
fn run(dir: &Path, args: &[&str], success: bool) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_mysql-watch"))
        .current_dir(dir)
        .args(["--config", "config.toml"])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(out.status.success(), success, "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}
fn fixture() -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    fs::write(
        t.path().join("config.toml"),
        include_str!("../config/file.example.toml").replace("../", "./"),
    )
    .unwrap();
    fs::create_dir(t.path().join("examples")).unwrap();
    t
}
#[test]
fn restart_gap_and_restore() {
    let tmp = fixture();
    let d = tmp.path();
    let once = ["once", "--no-notify"];
    run(d, &once, false);
    assert!(run(d, &["gaps"], true).contains("io"));
    fs::write(
        d.join("examples/slow.log"),
        include_str!("../examples/slow.log"),
    )
    .unwrap();
    run(d, &once, true);
    assert!(run(d, &["gaps"], true).contains("\"attempts\":2"));
    run(d, &["backup", "snapshot"], true);
    run(d, &["verify-backup", "snapshot"], true);
    run(d, &["restore", "snapshot"], false);
    for n in ["data", "logs"] {
        fs::rename(d.join(n), d.join(format!("prev-{n}"))).unwrap();
    }
    run(d, &["restore", "snapshot"], true);
    run(d, &once, false);
    run(d, &["resume-restored"], true);
    assert!(run(d, &once, true).contains("new slow events: 0"));
    fs::write(d.join("snapshot/logs/bad"), "bad").unwrap();
    run(d, &["verify-backup", "snapshot"], false);
}
#[test]
fn rotations_catch_up() {
    let tmp = fixture();
    let d = tmp.path();
    let once = ["once", "--no-notify"];
    let path = d.join("examples/slow.log");
    fs::write(&path, include_str!("../examples/slow.log")).unwrap();
    run(d, &once, true);
    fs::rename(&path, d.join("examples/slow.log.2")).unwrap();
    fs::write(
        d.join("examples/slow.log.1"),
        include_str!("../examples/second.log"),
    )
    .unwrap();
    fs::write(&path, include_str!("../examples/slow.log")).unwrap();
    for _ in 0..5 {
        run(d, &once, true);
    }
    let db = rusqlite::Connection::open(d.join("data/state.sqlite3")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM history", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        5
    );
}

#[test]
fn review_is_scoped_to_current_model_result() {
    let tmp = fixture();
    let d = tmp.path();
    fs::write(
        d.join("examples/slow.log"),
        include_str!("../examples/slow.log"),
    )
    .unwrap();
    run(d, &["once", "--no-notify"], true);
    run(d, &["report", "--date", "2026-12-23"], true);
    let db = rusqlite::Connection::open(d.join("data/state.sqlite3")).unwrap();
    db.execute("UPDATE analysis_results SET model='fixture',model_at=123,model_conclusion='sample' WHERE period='2026-12-23'",[]).unwrap();
    run(
        d,
        &["review", "2026-12-23", "accepted", "--cost-micros", "510"],
        true,
    );
    let record = run(d, &["reviews"], true);
    assert!(record.contains("accepted") && record.contains("510"));
    run(d, &["review", "2026-12-23", "uncertain"], true);
    let revised = run(d, &["reviews"], true);
    assert!(revised.contains("uncertain") && revised.contains("510") && revised.contains("sample"));
    db.execute("UPDATE analysis_results SET model_at=124", [])
        .unwrap();
    assert!(!run(d, &["reviews"], true).contains("accepted"));
}

#[test]
fn backup_requires_stopped_writer_and_resume_checks_identity() {
    let temp = fixture();
    let d = temp.path();
    fs::write(
        d.join("examples/slow.log"),
        include_str!("../examples/slow.log"),
    )
    .unwrap();
    run(d, &["once", "--no-notify"], true);
    let f = fs::OpenOptions::new()
        .write(true)
        .open(d.join("data/watch.lock"))
        .unwrap();
    f.try_lock().unwrap();
    run(d, &["backup", "backup"], false);
    assert!(!d.join("backup").exists());
    drop(f);
    run(d, &["backup", "backup"], true);
    for name in ["data", "logs"] {
        fs::rename(d.join(name), d.join(format!("old-{name}"))).unwrap();
    }
    run(d, &["restore", "backup"], true);
    let config = d.join("config.toml");
    let raw = fs::read_to_string(&config).unwrap();
    fs::write(&config, raw.replace("local-demo", "other")).unwrap();
    run(d, &["resume-restored"], false);
    assert!(d.join("data/.restore-hold").exists());
    fs::write(&config, raw).unwrap();
    run(d, &["resume-restored"], true);
}
