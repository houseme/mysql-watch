use crate::{Cmd, config::Config};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    path::{Path, PathBuf},
};
const HOLD: &str = ".restore-hold";
fn digest(path: &Path) -> Result<String> {
    let mut h = Sha256::new();
    let mut f = File::open(path)?;
    let mut buf = [0; 65536];
    loop {
        let n = std::io::Read::read(&mut f, &mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}
fn files(root: &Path, rel: &Path, list: &mut BTreeMap<PathBuf, String>) -> Result<()> {
    ensure!(rel.components().count() < 16, "unexpected nesting");
    for entry in fs::read_dir(root.join(rel))? {
        let e = entry?;
        let name = e.file_name();
        let child = rel.join(&name);
        let ty = e.file_type()?;
        ensure!(ty.is_dir() || ty.is_file(), "unexpected file type");
        if ty.is_dir() {
            files(root, &child, list)?;
        } else {
            list.insert(child, digest(&e.path())?);
        }
    }
    Ok(())
}
fn index(root: &Path) -> Result<BTreeMap<PathBuf, String>> {
    let mut result = BTreeMap::new();
    for name in ["data", "logs"] {
        ensure!(!root.join(name).is_symlink(), "symlink not supported");
        files(root, Path::new(name), &mut result)?;
    }
    Ok(result)
}
fn lock_sources(root: &Path, locks: &mut Vec<File>, depth: usize) -> Result<()> {
    ensure!(depth < 16 && !root.is_symlink(), "unexpected backup path");
    for entry in fs::read_dir(root)? {
        let e = entry?;
        let ty = e.file_type()?;
        ensure!(!ty.is_symlink(), "symlink not supported");
        if ty.is_dir() {
            lock_sources(&e.path(), locks, depth + 1)?;
        } else if e.file_name() == "watch.lock" {
            let f = File::options().write(true).open(e.path())?;
            f.try_lock().context("stop the collector before backup")?;
            locks.push(f);
        }
    }
    Ok(())
}

fn copy(src: &Path, dst: &Path) -> Result<()> {
    ensure!(!src.is_symlink(), "symlink not supported");
    fs::create_dir_all(dst)?;
    for item in fs::read_dir(src)? {
        let e = item?;
        let name = e.file_name();
        let path = e.path();
        let out = dst.join(&name);
        let ty = e.file_type()?;
        ensure!(!ty.is_symlink(), "symlink not supported");
        if ty.is_dir() {
            copy(&path, &out)?;
            continue;
        }
        ensure!(ty.is_file(), "unexpected file");
        ensure!(name != HOLD, "unexpected recovery marker");
        if name == "watch.lock" {
            continue;
        }
        if name.to_string_lossy().ends_with(".sqlite3-wal")
            || name.to_string_lossy().ends_with(".sqlite3-shm")
        {
            continue;
        }
        if path.extension().is_some_and(|x| x == "sqlite3") {
            let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            db.execute("VACUUM INTO ?1", [out.to_str().context("invalid path")?])?;
            if name == "web-access.sqlite3" {
                Connection::open(&out)?.execute("DELETE FROM sessions", [])?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&out, fs::Permissions::from_mode(0o600))?;
                }
            }
        } else {
            fs::copy(path, &out)?;
        }
        File::options().write(true).open(&out)?.sync_all()?;
    }
    Ok(())
}
fn verify(root: &Path) -> Result<()> {
    let expected: BTreeMap<PathBuf, String> =
        serde_json::from_slice(&fs::read(root.join("manifest.json"))?)?;
    ensure!(index(root)? == expected, "invalid backup checksums");
    ensure!(
        expected.keys().any(|p| p.ends_with("state.sqlite3")),
        "empty backup"
    );
    for p in expected
        .keys()
        .filter(|p| p.extension().is_some_and(|e| e == "sqlite3"))
    {
        let db = Connection::open_with_flags(root.join(p), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let result: String = db.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        ensure!(result == "ok", "invalid SQLite backup");
    }
    Ok(())
}
pub fn handle(cmd: &Cmd, c: &Config, selected: bool) -> Result<bool> {
    let d = &c.service.data_dir;
    let l = &c.service.log_dir;
    let marker = d.join(HOLD);
    match cmd {
        Cmd::VerifyBackup { directory } => verify(directory)?,
        Cmd::Backup { directory } => {
            ensure!(
                !selected && !directory.exists() && !marker.exists(),
                "choose a new directory and full deployment"
            );
            let parent = directory
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let tmp = tempfile::tempdir_in(parent)?;
            let dest = tmp.path().canonicalize()?;
            for source in [d, l] {
                ensure!(
                    !dest.starts_with(source.canonicalize()?),
                    "backup must be outside monitored roots"
                );
            }
            // Take every existing writer lock before reading backfill state or copying any file.
            let mut locks = vec![];
            lock_sources(d, &mut locks, 0)?;
            for cfg in c.clone().split()? {
                let db = crate::store::Store::open_existing(&cfg, false)?;
                ensure!(
                    !db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM state WHERE k='backfill')",
                        [],
                        |r| r.get::<_, bool>(0)
                    )?,
                    "finish backfill before backup"
                );
            }
            copy(d, &dest.join("data"))?;
            copy(l, &dest.join("logs"))?;
            let manifest = index(&dest)?;
            fs::write(
                dest.join("manifest.json"),
                serde_json::to_vec_pretty(&manifest)?,
            )?;
            verify(&dest)?;
            fs::rename(tmp.path(), directory)?;
        }
        Cmd::Restore { directory } => {
            ensure!(
                !selected && !d.try_exists()? && !l.try_exists()?,
                "restore only into absent data and log roots"
            );
            verify(directory)?;
            for dest in [d, l] {
                let parent = dest.parent().context("missing parent")?.canonicalize()?;
                ensure!(
                    !parent.starts_with(directory.canonicalize()?),
                    "restore location inside backup"
                );
            }
            fs::create_dir(d)?;
            fs::write(&marker, "incomplete")?;
            copy(&directory.join("data"), d)?;
            copy(&directory.join("logs"), l)?;
            for cfg in c.clone().split()? {
                crate::store::Store::open_existing(&cfg, false)?;
            }
            fs::write(marker, "verified")?;
        }
        Cmd::ResumeRestored => {
            ensure!(
                !selected && fs::read_to_string(&marker)? == "verified",
                "restore not verified"
            );
            for cfg in c.clone().split()? {
                crate::store::Store::open_existing(&cfg, false)?;
            }
            fs::remove_file(marker)?;
        }
        _ => {
            if marker.try_exists()? {
                ensure!(
                    matches!(
                        cmd,
                        Cmd::Status
                            | Cmd::Gaps
                            | Cmd::Delays
                            | Cmd::Slow(_)
                            | Cmd::Top(_)
                            | Cmd::Timeline { .. }
                            | Cmd::Blockers { .. }
                            | Cmd::Incidents { .. }
                            | Cmd::Overview(_)
                            | Cmd::CheckConfig
                    ),
                    "restored data isolated; verify destinations before resume-restored"
                );
            }
            return Ok(false);
        }
    }
    println!("operation completed");
    Ok(true)
}
