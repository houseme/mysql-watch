use rusqlite::Connection;
use std::{fs, path::Path, process::Command};
use tempfile::tempdir;

const SAMPLE: &str = include_str!("../examples/slow.log");
fn fleet(d: &Path) {
    let cfg = include_str!("../config/file.example.toml")
        .replace("../", "./")
        .replace("examples/slow.log", "a.log")
        .replace("local-demo", "east");
    fs::write(
        d.join("watch.toml"),
        format!("{cfg}\n[[instances]]\nname='west'\nmode='file'\nslow_file='b.log'\n[[rules]]\nname='sample'\nprocedure='sp_activity_info'\nwarning_ms=1000\ncritical_ms=10000\n"),
    )
    .unwrap();
    fs::write(d.join("a.log"), SAMPLE).unwrap();
    fs::write(d.join("b.log"), SAMPLE).unwrap();
}
fn cli(d: &Path, args: &[&str], ok: bool) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_mysql-watch"))
        .current_dir(d)
        .args(["--config", "watch.toml"])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(out.status.success(), ok, "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}
#[test]
fn fleet_history_archive_and_isolation() {
    let t = tempdir().unwrap();
    let d = t.path();
    fleet(d);
    let a = cli(d, &["once", "--no-notify"], true);
    assert_eq!(a.matches("new slow events: 2").count(), 2);
    assert_eq!(
        cli(d, &["once", "--no-notify"], true)
            .matches("new slow events: 0")
            .count(),
        2
    );
    let events = cli(
        d,
        &[
            "slow",
            "--instance",
            "east",
            "--date",
            "2026-12-23",
            "--min-ms",
            "5000",
        ],
        true,
    );
    assert_eq!(events.matches("query_time_ms").count(), 1);
    assert!(!events.contains("west"));
    let top = cli(
        d,
        &[
            "top",
            "--date",
            "2026-12-23",
            "--procedure",
            "sp_activity_info",
        ],
        true,
    );
    assert_eq!(top.matches("2125.0").count(), 4);
    let r = cli(d, &["report", "--date", "2026-12-23"], true);
    assert_eq!(r.matches("P95 12750.0").count(), 2);
    let root = d.join("data/instance-east");
    let dir = fs::read_dir(root.join("incidents"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let id = dir.file_name().unwrap().to_str().unwrap();
    let body = fs::read_to_string(dir.join("statements.jsonl")).unwrap();
    assert!(!body.contains("synthetic sample"));
    assert!(body.contains("12750"));
    assert!(dir.join("manifest.json").exists() && dir.join("summary.md").exists());
    assert!(cli(d, &["timeline", "--incident", id], true).contains("12750"));
    fs::rename(d.join("a.log"), d.join("a.log.1")).unwrap();
    fs::write(d.join("a.log"), SAMPLE).unwrap();
    cli(d, &["once", "--no-notify"], true);
    assert!(cli(d, &["once", "--no-notify"], true).contains("new slow events: 2"));
    fs::remove_file(d.join("b.log")).unwrap();
    let out = cli(d, &["once", "--no-notify"], false);
    assert!(out.contains("[east]") && out.contains("new slow events: 0"));
    let west = d.join("data/instance-west");
    assert!(west.join("state.sqlite3").exists());
}
#[test]
fn rotate_compress_cleanup_keeps_current_and_unmanaged() {
    let t = tempdir().unwrap();
    let d = t.path();
    fleet(d);
    let path = d.join("watch.toml");
    fs::write(
        &path,
        format!(
            "{}\n[storage]\nrotation_size_mb=1\n",
            fs::read_to_string(&path).unwrap()
        ),
    )
    .unwrap();
    fs::write(d.join("a.log"), SAMPLE.repeat(2400)).unwrap();
    let args = ["once", "--instance", "east", "--no-notify"];
    for _ in 0..5 {
        cli(d, &args, true);
    }
    let dir = d.join("logs/instance-east");
    let db = Connection::open(d.join("data/instance-east/state.sqlite3")).unwrap();
    let mut lines = 0;
    let mut zstd = 0;
    for f in fs::read_dir(&dir).unwrap() {
        let p = f.unwrap().path();
        let bytes = if p.extension().unwrap() == "zst" {
            zstd += 1;
            zstd::decode_all(fs::File::open(p).unwrap()).unwrap()
        } else {
            fs::read(p).unwrap()
        };
        lines += String::from_utf8(bytes).unwrap().lines().count();
    }
    assert_eq!(lines, 4800);
    assert!(zstd >= 1);
    fs::write(dir.join("unmanaged.jsonl"), "private").unwrap();
    db.execute("UPDATE segments SET stamp=0", []).unwrap();
    let preview = cli(d, &["cleanup", "--instance", "east", "--dry-run"], true);
    assert!(preview.contains("expire"));
    assert!(
        fs::read_dir(&dir)
            .unwrap()
            .any(|e| e.unwrap().path().extension().unwrap() == "zst")
    );
    cli(d, &["cleanup", "--instance", "east"], true);
    assert_eq!(
        fs::read_to_string(dir.join("unmanaged.jsonl")).unwrap(),
        "private"
    );
    assert!(
        fs::read_dir(&dir)
            .unwrap()
            .all(|e| e.unwrap().path().extension().unwrap() != "zst")
    );
    assert!(cli(d, &args, true).contains("new slow events: 0"));
}
#[test]
fn quota_prevents_ingestion_without_advancing() {
    let t = tempdir().unwrap();
    let d = t.path();
    fleet(d);
    let path = d.join("watch.toml");
    fs::write(
        &path,
        format!(
            "{}\n[storage]\nmax_storage_gb=1\n",
            fs::read_to_string(&path).unwrap()
        ),
    )
    .unwrap();
    let dir = d.join("logs/instance-east");
    fs::create_dir_all(&dir).unwrap();
    let fill = dir.join("reserved");
    fs::File::create(&fill).unwrap().set_len(1 << 30).unwrap();
    cli(d, &["once", "--no-notify"], false);
    assert!(cli(d, &["--instance", "east", "status"], true).contains("Critical"));
    fs::remove_file(fill).unwrap();
    assert!(
        cli(d, &["--instance", "east", "once", "--no-notify"], true).contains("new slow events: 2")
    );
}
#[test]
fn duplicate_instances_fail_early() {
    let t = tempdir().unwrap();
    let d = t.path();
    fleet(d);
    let path = d.join("watch.toml");
    fs::write(
        &path,
        fs::read_to_string(&path).unwrap().replace("west", "EAST"),
    )
    .unwrap();
    cli(d, &["check-config"], false);
    assert!(!d.join("data").exists());
}

#[test]
fn archive_contains_only_service_alias_and_real_gaps() {
    let t = tempdir().unwrap();
    let d = t.path();
    fleet(d);
    let cfg = d.join("watch.toml");
    fs::write(&cfg,format!("{}\n[[instances.services]]\nname='GameService'\nuser='sensitive_user'\nhost='192.0.2.40'\n",fs::read_to_string(&cfg).unwrap())).unwrap();
    fs::write(d.join("b.log"),SAMPLE.replace("# Query_time:","# User@Host: sensitive_user[authenticated] @ client [192.0.2.40]  Id: 3\n# Query_time:")).unwrap();
    cli(d, &["once", "--instance", "west", "--no-notify"], true);
    let dir = fs::read_dir(d.join("data/instance-west/incidents"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let v: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(
        v["unavailable"],
        serde_json::json!(["statement_history", "cloud_metrics"])
    );
    assert_eq!(v["service_events"]["GameService"], 2);
    for f in fs::read_dir(dir).unwrap() {
        let text = fs::read_to_string(f.unwrap().path()).unwrap();
        assert!(!text.contains("sensitive_user") && !text.contains("192.0.2.40"));
    }
}
#[test]
fn health_never_binds_public_address() {
    let t = tempdir().unwrap();
    let d = t.path();
    fleet(d);
    let p = d.join("watch.toml");
    fs::write(
        &p,
        format!(
            "{}\n[health]\nenabled=true\nlisten='0.0.0.0:19180'\n",
            fs::read_to_string(&p).unwrap()
        ),
    )
    .unwrap();
    cli(d, &["check-config"], false);
}

#[test]
fn procedure_override_and_hourly_cutoff() {
    let t = tempdir().unwrap();
    let d = t.path();
    fleet(d);
    let p = d.join("watch.toml");
    fs::write(&p,format!("{}\n[[rules]]\nname='priority'\nprocedure='sp_safe_fixture'\nwarning_ms=500\ncritical_ms=2000\n",fs::read_to_string(&p).unwrap())).unwrap();
    fs::write(
        d.join("a.log"),
        SAMPLE
            .split("# Time:")
            .nth(1)
            .map(|x| format!("# Time:{x}"))
            .unwrap()
            .replace("sp_activity_info", "sp_safe_fixture"),
    )
    .unwrap();
    cli(d, &["once", "--no-notify", "--instance", "east"], true);
    let list = cli(d, &["incidents", "--instance", "east"], true);
    assert!(list.contains("MW-"));
    let report = cli(
        d,
        &[
            "report",
            "--instance",
            "east",
            "--date",
            "2026-12-23",
            "--hour",
            "8",
        ],
        true,
    );
    assert!(report.contains("sp_safe_fixture") && report.contains("慢日志 1 条"));
    assert!(
        d.join("data/instance-east/reports/2026-12-23-08.md")
            .is_file()
    );
}

#[test]
fn expiry_does_not_delete_conflicting_compressed_file() {
    let t = tempdir().unwrap();
    let d = t.path();
    fleet(d);
    cli(d, &["once", "--instance", "east", "--no-notify"], true);
    let db = Connection::open(d.join("data/instance-east/state.sqlite3")).unwrap();
    let name: String = db
        .query_row(
            "SELECT path FROM segments WHERE day NOT LIKE 'locks-%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    db.execute("UPDATE segments SET stamp=0,closed=1", [])
        .unwrap();
    let path = d.join("logs/instance-east").join(name);
    let conflict = path.with_extension("jsonl.zst");
    fs::write(&conflict, b"unmanaged").unwrap();
    cli(d, &["cleanup", "--instance", "east"], false);
    assert!(path.is_file());
    assert_eq!(fs::read(conflict).unwrap(), b"unmanaged");
}

#[test]
fn offline_overview_is_anonymous_and_never_overwrites() {
    let t = tempdir().unwrap();
    let d = t.path();
    fleet(d);
    cli(d, &["once", "--no-notify"], true);
    let args = ["overview", "--days", "1", "--end", "2026-12-23"];
    let text = cli(d, &args, true);
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json["instances"][0]["slow"], 2);
    assert_eq!(json["instances"][1]["slow"], 2);
    assert_eq!(json["instances"][0]["over_30s"], 0);
    let export = [
        "overview",
        "--days",
        "1",
        "--end",
        "2026-12-23",
        "--html",
        "review.html",
    ];
    cli(d, &export, true);
    let html = fs::read_to_string(d.join("review.html")).unwrap();
    for forbidden in [
        "east",
        "west",
        "sp_activity_info",
        "SELECT",
        "MW-",
        "<script",
        "@ROWS@",
    ] {
        assert!(!text.contains(forbidden) && !html.contains(forbidden));
    }
    cli(d, &export, false);
    assert_eq!(html, fs::read_to_string(d.join("review.html")).unwrap());
    cli(d, &["overview", "--days", "0"], false);
}

#[test]
fn require_single_review_target_before_opening_stores() {
    let tmp = tempdir().unwrap();
    fleet(tmp.path());
    let result = Command::new(env!("CARGO_BIN_EXE_mysql-watch"))
        .current_dir(tmp.path())
        .args(["--config", "watch.toml", "review", "2026-12-23", "accepted"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("select one instance for review"));
}
