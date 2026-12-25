use crate::config::ServiceRule;
use serde_json::{Value, json};
use sqlx::{Row, mysql::MySqlRow};
use std::collections::{BTreeMap, BTreeSet};

/// Match exact values in memory. Ambiguous matches never identify a service.
pub fn service(rules: &[ServiceRule], user: Option<&str>, host: Option<&str>) -> Option<String> {
    let mut names = rules
        .iter()
        .filter(|rule| {
            rule.user.as_deref().is_none_or(|u| Some(u) == user)
                && rule.host.as_deref().is_none_or(|h| Some(h) == host)
        })
        .map(|rule| &rule.name);
    let first = names.next()?;
    names.all(|n| n == first).then(|| first.clone())
}
pub fn mapping(row: &MySqlRow, idx: usize, rules: &[ServiceRule]) -> sqlx::Result<Option<String>> {
    if rules.is_empty() {
        return Ok(None);
    }
    Ok(service(rules, row.try_get(idx)?, row.try_get(idx + 1)?))
}
pub fn summarize(out: &mut Value, mut mapped: BTreeMap<u64, String>, enabled: bool) {
    let mut connections = BTreeSet::new();
    for row in out["connections"].as_array().into_iter().flatten() {
        if let Some(id) = row[0].as_u64() {
            connections.insert(id);
        }
    }
    let mut by_object = BTreeMap::<(&str, &str), BTreeSet<&str>>::new();
    for key in ["granted", "pending"] {
        for lock in out[key].as_array().into_iter().flatten() {
            if let Some(id) = lock["connection"].as_u64() {
                connections.insert(id);
                if let Some(label) = lock["service"].as_str() {
                    mapped.insert(id, label.to_owned());
                    if key == "pending" {
                        by_object
                            .entry((
                                lock["schema"].as_str().unwrap_or(""),
                                lock["table"].as_str().unwrap_or(""),
                            ))
                            .or_default()
                            .insert(label);
                    }
                }
            }
        }
    }
    for row in out["transactions"].as_array().into_iter().flatten() {
        if let Some(id) = row[0].as_u64() {
            connections.insert(id);
            if let Some(name) = row[3].as_str() {
                mapped.insert(id, name.to_string());
            }
        }
    }
    if by_object.values().any(|s| s.len() > 1) && out["severity"] != "Emergency" {
        out["severity"] = json!("Critical");
    }
    let mut counts = BTreeMap::<&str, usize>::new();
    for name in mapped.values() {
        *counts.entry(name).or_default() += 1;
    }
    let state = if !enabled {
        "disabled"
    } else if connections.is_empty() {
        "no_targets"
    } else if mapped.is_empty() {
        "unmatched"
    } else if mapped.len() < connections.len() {
        "partial"
    } else {
        "available"
    };
    out["service_mapping"] = json!({"status":state,"counts":counts,"connections":mapped,"unmatched":connections.len().saturating_sub(mapped.len())});
}

// Never emit a token copied from SQL. Even digest text can contain identifiers,
// comments or literals depending on server version and statement class.
fn shape(text: &str) -> String {
    const SAFE: &[&str] = &[
        "SELECT",
        "UPDATE",
        "INSERT",
        "REPLACE",
        "INTO",
        "FROM",
        "DELETE",
        "JOIN",
        "WHERE",
        "SET",
        "VALUES",
        "ORDER",
        "BY",
        "GROUP",
        "LIMIT",
        "AND",
        "OR",
        "ON",
        "AS",
        "LEFT",
        "RIGHT",
        "INNER",
        "OUTER",
        "FOR",
        "CALL",
        "ALTER",
        "CREATE",
        "DROP",
        "TABLE",
        "INDEX",
        "TRUNCATE",
        "LOCK",
        "TABLES",
        "UNLOCK",
        "BEGIN",
        "START",
        "TRANSACTION",
        "COMMIT",
        "ROLLBACK",
        "SAVEPOINT",
        "SHOW",
        "USE",
        "EXPLAIN",
        "DISTINCT",
        "COUNT",
        "*",
        "(",
        ")",
        "=",
        "<",
        ">",
        ",",
        "?",
        ";",
    ];
    text.split_whitespace()
        .take(64)
        .map(|word| {
            SAFE.iter()
                .copied()
                .find(|s| word.eq_ignore_ascii_case(s))
                .unwrap_or("?")
        })
        .collect::<Vec<_>>()
        .join(" ")
}
pub fn statement(r: MySqlRow) -> sqlx::Result<Value> {
    let digest = r
        .try_get::<Option<&str>, _>(2)?
        .filter(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()));
    let template = r.try_get::<Option<&str>, _>(3)?.map(shape);
    Ok(
        json!({"thread":r.try_get::<u64,_>(0)?,"event_id":r.try_get::<u64,_>(1)?,"digest":digest,"template":template,
 "duration_ms":r.try_get::<Option<u64>,_>(4)?.map(|v|v as f64/1e9),
 "rows_examined":r.try_get::<u64,_>(5)?,"rows_affected":r.try_get::<u64,_>(6)?}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_sql_literals() {
        let t =
            shape("SELECT `private` FROM `users` WHERE uid = '秘密' AND token = 123 /* secret */");
        assert_eq!(t, "SELECT ? FROM ? WHERE ? = ? AND ? = ? ? ? ?");
    }
    #[test]
    fn ambiguous_mapping() {
        let mut rules = vec![ServiceRule {
            name: "a".into(),
            user: Some("u".into()),
            host: None,
        }];
        assert_eq!(service(&rules, Some("u"), None).as_deref(), Some("a"));
        rules.push(ServiceRule {
            name: "b".into(),
            user: None,
            host: Some("h".into()),
        });
        assert_eq!(service(&rules, Some("u"), Some("h")), None);
        let mut v = json!({"severity":"Info","pending":[{"connection":1,"schema":"a","table":"b","service":"foo"},{"connection":2,"schema":"a","table":"b","service":"bar"}]});
        summarize(&mut v, BTreeMap::new(), true);
        assert_eq!(v["severity"], "Critical");
        assert_eq!(v["service_mapping"]["counts"]["foo"], 1);
    }
}

pub fn history_context(frame: &Value) -> Value {
    let Some(thread) = frame["history_thread"].as_u64() else {
        return Value::Null;
    };
    let mut ids = std::collections::BTreeSet::new();
    for (n, t) in frame["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        if t == thread
            && let Some(id) = frame["connections"][n][0].as_u64()
        {
            ids.insert(id);
        }
    }
    let mut conflicts = false;
    let pairs = ["pending", "granted"]
        .into_iter()
        .flat_map(|key| frame[key].as_array().into_iter().flatten())
        .map(|r| (&r["thread"], &r["connection"]))
        .chain(
            frame["transactions"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| (&r[4], &r[0])),
        )
        .filter_map(|(t, id)| Some((t.as_u64()?, id.as_u64()?)))
        .collect::<Vec<_>>();
    for &(t, id) in &pairs {
        if t == thread {
            ids.insert(id);
        }
    }
    for &(t, id) in &pairs {
        if t != thread && ids.contains(&id) {
            conflicts = true;
        }
    }
    for (n, t) in frame["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        if t != thread
            && frame["connections"][n][0]
                .as_u64()
                .is_some_and(|id| ids.contains(&id))
        {
            conflicts = true;
        }
    }
    let linked = ids.len() == 1
        && !conflicts
        && frame["node"].is_string()
        && frame["generation"].is_string()
        && frame["generation_changed"] != true
        && frame["truncated"] != true
        && frame["incomplete"] != true
        && frame["query_failed"] != true;
    json!({"thread":thread,"connection":if linked{ids.first().copied()}else{None},"node":frame["node"],"generation":frame["generation"],"status":if linked{"same_sample"}else{"unknown"}})
}
#[test]
fn reused_connection_is_not_joined() {
    let mut sample = json!({"history_thread":11,"threads":[11],"connections":[[17,30]],"generation":"g","node":"n"});
    assert_eq!(history_context(&sample)["connection"], 17);
    sample["transactions"] = json!([[17, 30, 1, null, 12]]);
    assert!(history_context(&sample)["connection"].is_null());
    sample["transactions"] = json!([]);
    sample["generation_changed"] = true.into();
    assert_eq!(history_context(&sample)["status"], "unknown");
}
