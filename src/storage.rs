use crate::config::Config;
use anyhow::{Context, Result, ensure};
use jiff::Timestamp;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
};

pub fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("output path")?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}
fn digest(mut r: impl io::Read) -> Result<Vec<u8>> {
    let mut hash = Sha256::new();
    let mut buf = [0u8; 32768];
    loop {
        match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hash.update(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(hash.finalize().to_vec())
}
fn compress(p: &Path) -> Result<()> {
    let dst = p.with_extension("jsonl.zst");
    let size = p.metadata()?.len();
    if !dst.try_exists()? {
        let mut temp = tempfile::NamedTempFile::new_in(p.parent().context("parent")?)?;
        zstd::stream::copy_encode(File::open(p)?, &mut temp, 3)?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(&dst)?;
    }
    ensure!(
        !dst.is_symlink()
            && digest(File::open(p)?)?
                == digest(std::io::Read::take(
                    zstd::Decoder::new(File::open(&dst)?)?,
                    size.saturating_add(1)
                ))?,
        "archive verification failed"
    );
    fs::remove_file(p)?;
    Ok(())
}
fn size(dir: &Path, depth: u8) -> Result<u64> {
    ensure!(depth < 10, "unexpected storage nesting");
    let mut n = 0u64;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_file() {
            n = n.saturating_add(entry.metadata()?.len());
        } else if kind.is_dir()
            && !(depth == 0 && entry.file_name().to_string_lossy().starts_with("instance-"))
        {
            n = n.saturating_add(size(&entry.path(), depth + 1)?);
        }
    }
    Ok(n)
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pressure {
    Normal,
    Warning,
    Critical,
}
pub fn pressure(cfg: &Config) -> Result<Pressure> {
    Ok(usage(cfg)?.0)
}
pub fn usage(cfg: &Config) -> Result<(Pressure, u64)> {
    let s = &cfg.storage;
    let mut free = 100;
    let mut used = 0u64;
    let mut paths = vec![];
    for dir in [&cfg.service.data_dir, &cfg.service.log_dir] {
        let p = dir.canonicalize()?;
        let total = fs2::total_space(&p)?;
        ensure!(total > 0, "unknown volume size");
        free = free.min(fs2::available_space(&p)?.saturating_mul(100) / total);
        paths.push(p);
    }
    paths.sort();
    for (n, p) in paths.iter().enumerate() {
        if n == 0 || !p.starts_with(&paths[0]) {
            used = used.saturating_add(size(p, 0)?);
        }
    }
    Ok((classify(free, used, s), used))
}
fn classify(free: u64, used: u64, s: &crate::config::Storage) -> Pressure {
    let budget = s.max_storage_gb << 30;
    if free < s.disk_critical_percent || used >= budget {
        Pressure::Critical
    } else if free < s.disk_warning_percent || used >= budget * 9 / 10 {
        Pressure::Warning
    } else {
        Pressure::Normal
    }
}
pub fn maintain(c: &Config, db: &Connection, dry: bool) -> Result<()> {
    let now = Timestamp::now().as_second();
    let s = &c.storage;
    let cutoff = |days: u32| now - i64::from(days) * 86400;
    let today = Timestamp::now().strftime("%Y-%m-%d").to_string();
    // Only files confirmed by the export transaction are owned by this service.
    let mut stmt = db.prepare("SELECT path,day,closed,bytes,stamp FROM segments s WHERE closed=1 OR NOT EXISTS(SELECT 1 FROM export e WHERE e.day=s.day)")?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, bool>(2)?,
                r.get::<_, i64>(3)? as u64,
                r.get::<_, i64>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (name, day, closed, bytes, stamp) in rows {
        if !closed && day.trim_start_matches("locks-") >= today.as_str() {
            continue;
        }
        ensure!(
            name.ends_with(".jsonl")
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.'),
            "invalid segment"
        );
        let p = c.service.log_dir.join(&name);
        let z = p.with_extension("jsonl.zst");
        let expire = stamp
            < cutoff(if day.starts_with("locks-") {
                s.lock_retention_days
            } else {
                s.slow_log_retention_days
            });
        ensure!(!p.is_symlink() && !z.is_symlink(), "unexpected symlink");
        if p.try_exists()? {
            ensure!(p.metadata()?.len() == bytes, "unexpected segment length");
        }
        if expire {
            println!("expire {name}");
            if !dry {
                // If a source exists, a matching name alone does not prove ownership of a sidecar.
                if p.try_exists()? {
                    if z.try_exists()? {
                        compress(&p)?;
                        fs::remove_file(z)?;
                    } else {
                        fs::remove_file(p)?;
                    }
                } else if z.try_exists()? {
                    fs::remove_file(z)?;
                }
                db.execute("DELETE FROM segments WHERE path=?", [name])?;
            }
        } else if p.try_exists()? && s.compress {
            println!("compress {name}");
            if !dry && fs2::available_space(&c.service.log_dir)? > bytes.saturating_mul(2) + 1048576
            {
                compress(&p)?;
            }
        }
    }
    let mut q =
        db.prepare("SELECT id FROM incidents WHERE ended IS NOT NULL AND ended<? AND dirty=0")?;
    let ids = q
        .query_map([cutoff(s.incident_retention_days)], |r| {
            r.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in ids {
        ensure!(crate::archive::valid(&id), "invalid incident");
        println!("expire incident {id}");
        if dry {
            continue;
        }
        let dir = c.service.data_dir.join("incidents").join(&id);
        ensure!(
            !dir.is_symlink() && !c.service.data_dir.join("incidents").is_symlink(),
            "unexpected incident symlink"
        );
        if dir.try_exists()? {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                if entry.file_type()?.is_file()
                    && crate::archive::FILES.contains(&entry.file_name().to_string_lossy().as_ref())
                {
                    fs::remove_file(entry.path())?;
                }
            }
            if fs::read_dir(&dir)?.next().is_none() {
                fs::remove_dir(dir)?;
            }
        }
        let tx = db.unchecked_transaction()?;
        tx.execute("DELETE FROM frames WHERE incident=?", [&id])?;
        tx.execute("DELETE FROM incidents WHERE id=?", [&id])?;
        tx.commit()?;
    }
    let reports = c.service.data_dir.join("reports");
    if reports.is_dir() && !reports.is_symlink() {
        let mut q = db.prepare("SELECT day,checksum FROM reports WHERE generated<?")?;
        let days = q
            .query_map([cutoff(s.report_retention_days)], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (day, sum) in days {
            ensure!(
                day.bytes().all(|v| v.is_ascii_digit() || v == b'-'),
                "invalid report name"
            );
            let path = reports.join(format!("{day}.md"));
            if path.is_symlink() {
                continue;
            }
            if path.is_file() && crate::cloud::hash(&fs::read(&path)?) == sum {
                println!("expire report {day}");
                if !dry {
                    fs::remove_file(path)?;
                    db.execute("DELETE FROM reports WHERE day=?", [day])?;
                }
            }
        }
    }
    if !dry {
        db.execute(
            "DELETE FROM cloud_points WHERE t<?",
            [cutoff(s.incident_retention_days + 1)],
        )?;
        db.execute(
            "DELETE FROM cloud_checks WHERE t<?",
            [cutoff(s.incident_retention_days + 1)],
        )?;
        db.execute(
            "DELETE FROM history WHERE collected<?",
            params![cutoff(s.slow_log_retention_days)],
        )?;
        db.execute(
            "DELETE FROM notification_log WHERE t<?",
            [cutoff(s.report_retention_days)],
        )?;
        db.execute(
            "DELETE FROM model_usage WHERE generated<?",
            [cutoff(s.report_retention_days)],
        )?;
        db.execute(
            "DELETE FROM model_reviews WHERE reviewed<?",
            [cutoff(s.report_retention_days)],
        )?;
        db.execute("DELETE FROM incident_delivery WHERE incident NOT IN (SELECT id FROM incidents) AND alert NOT IN (SELECT id FROM alerts)",[])?;
        db.execute(
            "DELETE FROM schedule_delays WHERE t<?",
            [cutoff(s.report_retention_days)],
        )?;
        db.execute(
            "DELETE FROM gaps WHERE closed<?",
            [cutoff(s.report_retention_days)],
        )?;
        db.execute(
            "DELETE FROM model_calls WHERE started<?",
            [cutoff(s.report_retention_days)],
        )?;
        db.execute(
            "DELETE FROM analysis_results WHERE updated_at<?",
            [cutoff(s.report_retention_days)],
        )?;
        db.execute(
            "DELETE FROM ticks WHERE t<?",
            [cutoff(s.report_retention_days)],
        )?;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disk_thresholds() {
        let s = crate::config::Storage::default();
        assert_eq!(classify(4, 0, &s), Pressure::Critical);
        assert_eq!(classify(9, 0, &s), Pressure::Warning);
        assert_eq!(classify(50, 20 << 30, &s), Pressure::Critical);
        assert_eq!(classify(50, 0, &s), Pressure::Normal);
    }
    #[test]
    fn never_remove_unverified_source() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("day.jsonl");
        fs::write(&p, b"source").unwrap();
        fs::write(p.with_extension("jsonl.zst"), b"bad").unwrap();
        assert!(compress(&p).is_err());
        assert!(p.exists());
    }
}
