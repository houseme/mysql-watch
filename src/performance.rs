//! Offline evaluation only. No connection to the monitored instance.
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fs, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Experiment {
    environment: String,
    workload: String,
    version: String,
    phases: [Sample; 4],
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sample {
    phase: String,
    enabled: bool,
    start: u64,
    seconds: u64,
    cpu_percent: f64,
    tps: f64,
    p95_ms: f64,
    p99_ms: f64,
    monitor_connections: u32,
    business_table_reads: u64,
    business_table_writes: u64,
    added_errors: u64,
    added_lock_waits: u64,
    config_changes: u64,
}
fn delta(a: &Sample, b: &Sample) -> [f64; 4] {
    [
        b.cpu_percent - a.cpu_percent,
        100. * (1. - b.tps / a.tps),
        100. * (b.p95_ms / a.p95_ms - 1.),
        100. * (b.p99_ms / a.p99_ms - 1.),
    ]
}
fn changes(a: &Sample, b: &Sample, baseline: bool) -> Result<Value> {
    let values = delta(a, b);
    let mut errors = Vec::new();
    for ((name, value), limit) in ["cpu_pp", "tps_loss_pct", "p95_growth_pct", "p99_growth_pct"]
        .into_iter()
        .zip(values)
        .zip([0.5, 1., 1., 2.])
    {
        ensure!(value.is_finite(), "invalid measurement ratio");
        let magnitude = if baseline { value.abs() } else { value };
        if magnitude > limit + 1e-9 {
            errors.push(name);
        }
    }
    if !baseline {
        for (name, failed) in [
            ("monitor_connections", b.monitor_connections > 1),
            ("business_table_reads", b.business_table_reads > 0),
            ("business_table_writes", b.business_table_writes > 0),
            ("added_errors", b.added_errors > 0),
            ("added_lock_waits", b.added_lock_waits > 0),
            ("config_changes", b.config_changes > 0),
        ] {
            if failed {
                errors.push(name);
            }
        }
    }
    Ok(
        json!({"reference":a.phase,"phase":b.phase,"cpu_pp":values[0],"tps_loss_pct":values[1],"p95_growth_pct":values[2],"p99_growth_pct":values[3],"violations":errors,"passed":errors.is_empty()}),
    )
}
fn assess(input: Experiment) -> Result<Value> {
    ensure!(
        [&input.environment, &input.workload, &input.version]
            .iter()
            .all(|s| !s.trim().is_empty()),
        "missing experiment metadata"
    );
    let mut end = 0;
    for (p, name) in input.phases.iter().zip(["A1", "B1", "B2", "A2"]) {
        ensure!(
            p.phase == name && p.enabled == name.starts_with('B'),
            "unexpected phase: expected {name}"
        );
        ensure!(
            p.seconds >= 1800 && p.seconds == input.phases[0].seconds && p.start >= end,
            "{name}: use non-overlapping equal windows of at least 1800 seconds"
        );
        end = p
            .start
            .checked_add(p.seconds)
            .ok_or_else(|| anyhow::anyhow!("invalid time"))?;
        ensure!(
            (0.0..=100.0).contains(&p.cpu_percent)
                && p.tps > 0.
                && p.p95_ms > 0.
                && p.p99_ms >= p.p95_ms,
            "{name}: invalid measurement"
        );
        if !p.enabled {
            ensure!(
                p.monitor_connections == 0
                    && p.business_table_reads == 0
                    && p.business_table_writes == 0
                    && p.added_errors == 0
                    && p.added_lock_waits == 0
                    && p.config_changes == 0,
                "{name}: monitoring activity during baseline"
            );
        }
    }
    let [a1, b1, b2, a2] = &input.phases;
    let drift = changes(a1, a2, true)?;
    let mut result = json!({"environment":input.environment,"workload":input.workload,"version":input.version,"baseline":drift,"verdict":"retest"});
    if drift["passed"] == true {
        let pairs = [changes(a1, b1, false)?, changes(a2, b2, false)?];
        result["verdict"] = if pairs.iter().all(|v| v["passed"] == true) {
            "pass"
        } else {
            "fail"
        }
        .into();
        result["comparisons"] = json!(pairs);
    }
    Ok(result)
}
pub fn run(path: &Path) -> Result<()> {
    ensure!(fs::metadata(path)?.len() <= 65536, "input exceeds 64 KiB");
    let report = assess(serde_json::from_slice(&fs::read(path)?)?)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    ensure!(report["verdict"] == "pass", "performance gate not passed");
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    fn example() -> Experiment {
        serde_json::from_str(include_str!("../examples/performance.json")).unwrap()
    }
    #[test]
    fn unstable_baseline_has_no_attribution() {
        let mut input = example();
        input.phases[3].tps = 980.;
        let report = assess(input).unwrap();
        assert_eq!(report["verdict"], "retest");
        assert!(report.get("comparisons").is_none());
    }
    #[test]
    fn strict_thresholds_and_both_windows() {
        assert_eq!(assess(example()).unwrap()["verdict"], "pass");
        for i in [1, 2] {
            let mut input = example();
            input.phases[i].added_errors = 1;
            input.phases[i].p99_ms = 21.;
            let v = assess(input).unwrap();
            assert_eq!(v["verdict"], "fail");
            assert_eq!(
                v["comparisons"][i - 1]["violations"],
                json!(["p99_growth_pct", "added_errors"])
            );
        }
    }
    #[test]
    fn incomplete_or_overlapping_input_rejected() {
        let mut input = example();
        input.phases[1].start = input.phases[0].start;
        assert!(assess(input).is_err());
        let mut input = example();
        input.phases[0].tps = 0.;
        assert!(assess(input).is_err());
    }
}
