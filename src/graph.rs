use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, Deserialize, Clone)]
pub struct Lock {
    pub schema: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    pub table: String,
    pub thread: Option<u64>,
    pub connection: Option<u64>,
    pub mode: String,
    pub idle: Option<bool>,
    pub seconds: Option<u64>,
}
impl Lock {
    pub fn object(&self) -> (&str, &str) {
        (&self.schema, &self.table)
    }
}
pub type Edge = (Option<u64>, Option<u64>);

/// Keep observed engine edges separate from inferred MDL conflicts. A common
/// thread may appear on several objects, but is only joined within this sample.
pub fn attach(
    v: &mut Value,
    pending: &[Lock],
    held: &[Lock],
    data: &[Edge],
    critical_tables: &[String],
) {
    let mut counts = BTreeMap::<_, BTreeSet<_>>::new();
    let mut candidates = Vec::new();
    let mut queue = Vec::new();
    let mut links = BTreeMap::<u64, BTreeSet<u64>>::new();
    for &(a, b) in data {
        let (Some(a), Some(b)) = (a, b) else { continue };
        links.entry(a).or_default().insert(b);
    }
    for wait in pending {
        let Some(a) = wait.thread else { continue };
        counts.entry(wait.object()).or_default().insert(a);
        // A pending exclusive request may explain later readers; state age is
        // not a queue position, so these edges are hypotheses, never L3/L4.
        if wait.mode != "EXCLUSIVE" {
            for prior in pending
                .iter()
                .filter(|l| l.object() == wait.object() && l.mode == "EXCLUSIVE")
            {
                if let (Some(b), Some(age), Some(older)) =
                    (prior.thread, wait.seconds, prior.seconds)
                    && a != b
                    && older > age
                {
                    if queue.len() >= 128 {
                        v["truncated"] = json!(true);
                        break;
                    }
                    queue.push(json!({"waiter":a,"prior_request":b,"schema":wait.schema,"table":wait.table}));
                    links.entry(a).or_default().insert(b);
                }
            }
        }
        for owner in held.iter().filter(|o| o.object() == wait.object()) {
            let Some(b) = owner.thread else { continue };
            if a == b {
                continue;
            }
            // Only assert candidate conflicts for known incompatible modes.
            if wait.mode == "EXCLUSIVE"
                || owner.mode == "EXCLUSIVE"
                || matches!(
                    (wait.mode.as_str(), owner.mode.as_str()),
                    ("SHARED_NO_WRITE", "SHARED_WRITE")
                        | ("SHARED_WRITE", "SHARED_NO_WRITE")
                        | ("SHARED_READ_ONLY", "SHARED_WRITE")
                        | ("SHARED_WRITE", "SHARED_READ_ONLY")
                )
            {
                if candidates.len() >= 256 {
                    v["truncated"] = json!(true);
                    break;
                }
                links.entry(a).or_default().insert(b);
                candidates.push(json!({"waiter":a,"holder":b,"schema":wait.schema,"table":wait.table,"evidence":"L3"}));
            }
        }
    }
    let mut affected = BTreeMap::<u64, BTreeSet<u64>>::new();
    let mut cycles = BTreeSet::new();
    for start in links.keys().copied() {
        let mut stack = vec![start];
        let mut visited = BTreeSet::new();
        while let Some(id) = stack.pop() {
            if !visited.insert(id) {
                continue;
            }
            if let Some(next) = links.get(&id) {
                for &b in next {
                    if b == start {
                        cycles.insert(start);
                    } else {
                        affected.entry(b).or_default().insert(start);
                    }
                    stack.push(b);
                }
            }
        }
    }
    let roots: Vec<_> = affected
        .iter()
        .filter(|(id, _)| !links.contains_key(id))
        .map(|(id, ids)| json!({"thread":id,"affected":ids.len()}))
        .collect();
    let mut worst = 0;
    let mut tables = vec![];
    for ((schema, table), threads) in counts {
        let n = threads.len();
        let critical = critical_tables
            .iter()
            .any(|v| v.split_once('.') == Some((schema, table)));
        let longest = pending
            .iter()
            .filter(|l| l.object() == (schema, table))
            .filter_map(|l| l.seconds)
            .max()
            .unwrap_or(0);
        #[cfg(feature = "legacy-profile")]
        if critical && schema == "cwt25_game" && table == "user_activity_info" {
            v["activity_waiters"] = json!(n);
        }
        let rank = if n >= 10 || critical && (n >= 5 || longest >= 30) {
            3
        } else if n >= 3 || critical && longest >= 10 {
            2
        } else if critical && longest >= 3 {
            1
        } else {
            0
        };
        worst = worst.max(rank);
        tables.push(json!({"schema":schema,"table":table,"waiters":n,"seconds":longest,"priority":critical}));
    }
    if pending.iter().any(|l| l.mode == "EXCLUSIVE") || affected.values().any(|s| s.len() >= 3) {
        worst = worst.max(2);
    }
    if worst == 3 {
        v["severity"] = json!("Emergency");
    } else if worst == 2 && v["severity"] != "Emergency" {
        v["severity"] = json!("Critical");
    } else if (worst == 1 || !data.is_empty()) && v["severity"] == "Info" {
        v["severity"] = json!("Warning");
    }
    v["tables"] = json!(tables);
    v["graph"] = json!({"queue_hypotheses":queue,"mdl_candidates":candidates,"data_edges":data,"data_evidence":"L4","candidate_roots":roots,"cycles":cycles});
}
#[cfg(test)]
mod tests {
    use super::*;
    fn l(schema: &str, table: &str, id: u64, mode: &str) -> Lock {
        Lock {
            schema: schema.into(),
            service: None,
            table: table.into(),
            thread: Some(id),
            connection: None,
            mode: mode.into(),
            idle: None,
            seconds: None,
        }
    }
    #[test]
    fn cross_table_chain_and_cycles() {
        let mut v = json!({"severity":"Info"});
        let waits = [
            l("game", "a", 1, "EXCLUSIVE"),
            l("game", "b", 2, "EXCLUSIVE"),
        ];
        let holds = [
            l("game", "a", 2, "SHARED_READ"),
            l("other", "a", 4, "SHARED_READ"),
            l("game", "b", 3, "SHARED_READ"),
        ];
        attach(&mut v, &waits, &holds, &[(Some(5), Some(1))], &[]);
        assert_eq!(
            v["graph"]["candidate_roots"],
            json!([{"thread":3,"affected":3}])
        );
        assert_eq!(v["graph"]["mdl_candidates"].as_array().unwrap().len(), 2);
        attach(&mut v, &waits, &holds, &[(Some(3), Some(1))], &[]);
        assert_eq!(v["graph"]["cycles"], json!([1, 2, 3]));
    }
    #[test]
    fn priority_is_schema_specific() {
        let mut v = json!({"severity":"Info"});
        let mut wait = l("prod", "orders", 1, "SHARED_WRITE");
        wait.seconds = Some(32);
        attach(
            &mut v,
            std::slice::from_ref(&wait),
            &[],
            &[],
            &["dev.orders".into()],
        );
        assert_ne!(v["severity"], "Emergency");
        attach(&mut v, &[wait], &[], &[], &["prod.orders".into()]);
        assert_eq!(v["severity"], "Emergency");
    }
    #[test]
    fn compatible_not_blockers() {
        let mut v = json!({});
        attach(
            &mut v,
            &[l("a", "b", 1, "SHARED_READ")],
            &[l("a", "b", 2, "SHARED_READ")],
            &[],
            &[],
        );
        assert_eq!(v["graph"]["mdl_candidates"], json!([]));
    }
}
