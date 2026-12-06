//! Baseline debt allowlist (`.axiomatic.allow.json`) and before/after scan diffing (`allowlist.py`).

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use crate::scan_types::{RefactoringAction, ScanDiff};

/// Load suppressed action IDs from a JSON allowlist file.
pub fn load_allowlist(path: &Path) -> Result<HashSet<String>, String> {
    if !path.is_file() {
        return Ok(HashSet::new());
    }
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let data: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let mut out = HashSet::new();
    match data {
        Value::Array(arr) => {
            for item in arr {
                out.insert(value_to_string(&item));
            }
        }
        Value::Object(map) => {
            if let Some(Value::Array(arr)) = map.get("allowed_action_ids") {
                for item in arr {
                    out.insert(value_to_string(item));
                }
            }
        }
        _ => {}
    }
    Ok(out)
}

fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Persist current action IDs (plus any already-suppressed baseline IDs) to allowlist JSON.
pub fn save_allowlist(
    path: &Path,
    actions: &[RefactoringAction],
    preserve_ids: &[String],
) -> Result<(), String> {
    let mut all_ids: BTreeSet<String> = preserve_ids.iter().cloned().collect();
    for a in actions {
        all_ids.insert(a.id.clone());
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
    }
    let entries: Vec<Value> = actions
        .iter()
        .map(|a| {
            json!({
                "id": a.id,
                "axis": a.axis,
                "severity": a.severity,
                "title": a.title,
            })
        })
        .collect();
    let payload = json!({
        "schema": "axiomatic-allowlist/v1",
        "allowed_action_ids": all_ids.into_iter().collect::<Vec<_>>(),
        "entries": entries,
    });
    let mut text = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
    text.push('\n');
    fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Filter actions against allowlist IDs, renumbering remaining priorities 1..=N.
pub fn filter_actions_with_allowlist(
    actions: Vec<RefactoringAction>,
    allowed_ids: &HashSet<String>,
) -> (Vec<RefactoringAction>, Vec<String>) {
    let mut kept = Vec::with_capacity(actions.len());
    let mut suppressed = Vec::new();
    for mut a in actions {
        if allowed_ids.contains(&a.id) {
            suppressed.push(a.id);
        } else {
            a.priority = kept.len() + 1;
            kept.push(a);
        }
    }
    (kept, suppressed)
}

fn req_obj<'a>(v: &'a Value, key: &str) -> Result<&'a serde_json::Map<String, Value>, String> {
    v.get(key)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("missing or invalid key '{key}'"))
}

fn req_f64(m: &serde_json::Map<String, Value>, key: &str) -> Result<f64, String> {
    m.get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("missing or invalid float key '{key}'"))
}

fn req_usize(m: &serde_json::Map<String, Value>, key: &str) -> Result<usize, String> {
    m.get(key)
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .ok_or_else(|| format!("missing or invalid integer key '{key}'"))
}

fn req_str(m: &serde_json::Map<String, Value>, key: &str) -> Result<String, String> {
    m.get(key)
        .map(value_to_string)
        .ok_or_else(|| format!("missing key '{key}'"))
}

fn extract_action_ids(v: &Value) -> Result<HashSet<String>, String> {
    let mut out = HashSet::new();
    if let Some(arr) = v.get("actions").and_then(Value::as_array) {
        for item in arr {
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing key 'id' in action".to_string())?;
            out.insert(id.to_string());
        }
    }
    Ok(out)
}

/// Compare two serialized `ScanResult` JSON payloads (`allowlist.compute_scan_diff`).
pub fn compute_scan_diff(before_json: &Value, after_json: &Value) -> Result<ScanDiff, String> {
    let sb = req_obj(before_json, "summary")?;
    let sa = req_obj(after_json, "summary")?;

    let ids_b = extract_action_ids(before_json)?;
    let ids_a = extract_action_ids(after_json)?;
    let mut resolved: Vec<String> = ids_b.difference(&ids_a).cloned().collect();
    resolved.sort();
    let mut added: Vec<String> = ids_a.difference(&ids_b).cloned().collect();
    added.sort();

    let hb = req_f64(sb, "health_score")?;
    let ha = req_f64(sa, "health_score")?;
    let pcb = req_f64(sb, "propagation_cost")?;
    let pca = req_f64(sa, "propagation_cost")?;
    let ub = req_usize(sb, "upper_triangle_edges")?;
    let ua = req_usize(sa, "upper_triangle_edges")?;
    let cycb = sb.get("modules_in_cycles").and_then(Value::as_u64).unwrap_or(0) as usize;
    let cyca = sa.get("modules_in_cycles").and_then(Value::as_u64).unwrap_or(0) as usize;

    let verdict = if ua > ub || cyca > cycb || ha < hb - 0.5 || pca > pcb + 0.01 {
        "REGRESSED"
    } else if ha > hb + 0.1 || ua < ub || cyca < cycb || pca < pcb - 0.005 {
        "IMPROVED"
    } else {
        "UNCHANGED"
    };

    Ok(ScanDiff {
        health_before: hb,
        health_after: ha,
        grade_before: req_str(sb, "grade")?,
        grade_after: req_str(sa, "grade")?,
        classification_before: req_str(sb, "matrix_classification")?,
        classification_after: req_str(sa, "matrix_classification")?,
        propagation_cost_before: pcb,
        propagation_cost_after: pca,
        upper_edges_before: ub,
        upper_edges_after: ua,
        sccs_before: req_usize(sb, "scc_count")?,
        sccs_after: req_usize(sa, "scc_count")?,
        sdp_before: req_usize(sb, "sdp_violations")?,
        sdp_after: req_usize(sa, "sdp_violations")?,
        shallow_before: req_usize(sb, "shallow_modules")?,
        shallow_after: req_usize(sa, "shallow_modules")?,
        resolved_actions: resolved,
        new_actions: added,
        verdict: verdict.to_string(),
    })
}
