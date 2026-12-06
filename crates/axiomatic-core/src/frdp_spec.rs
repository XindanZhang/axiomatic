//! Loader for MIT Axiomatic Design FR x DP JSON specifications (sparse `cells` or dense `matrix`).

use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::frdp_types::{DpItem, FrDpCell, FrDpMatrixSpec, FrItem};

fn val_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn parse_frs(data: &serde_json::Map<String, Value>) -> Result<Vec<FrItem>, String> {
    let mut frs = Vec::new();
    let Some(arr) = data.get("frs").and_then(Value::as_array) else {
        return Ok(frs);
    };
    for item in arr {
        if let Some(s) = item.as_str() {
            frs.push(FrItem {
                id: s.to_string(),
                name: s.to_string(),
                description: String::new(),
                parent: None,
            });
        } else if let Some(obj) = item.as_object() {
            let id = obj
                .get("id")
                .map(val_to_string)
                .ok_or_else(|| "missing key 'id' in fr item".to_string())?;
            let name = obj.get("name").map(val_to_string).unwrap_or_else(|| id.clone());
            let description = obj.get("description").map(val_to_string).unwrap_or_default();
            let parent = obj
                .get("parent")
                .filter(|v| !v.is_null())
                .map(val_to_string);
            frs.push(FrItem {
                id,
                name,
                description,
                parent,
            });
        } else {
            return Err("invalid FR item in specification".to_string());
        }
    }
    Ok(frs)
}

fn parse_dps(data: &serde_json::Map<String, Value>) -> Result<Vec<DpItem>, String> {
    let mut dps = Vec::new();
    let Some(arr) = data.get("dps").and_then(Value::as_array) else {
        return Ok(dps);
    };
    for item in arr {
        if let Some(s) = item.as_str() {
            dps.push(DpItem {
                id: s.to_string(),
                name: s.to_string(),
                description: String::new(),
                code_modules: Vec::new(),
            });
        } else if let Some(obj) = item.as_object() {
            let id = obj
                .get("id")
                .map(val_to_string)
                .ok_or_else(|| "missing key 'id' in dp item".to_string())?;
            let name = obj.get("name").map(val_to_string).unwrap_or_else(|| id.clone());
            let description = obj.get("description").map(val_to_string).unwrap_or_default();
            let mods_val = obj.get("code_modules").or_else(|| obj.get("modules"));
            let code_modules = mods_val
                .and_then(Value::as_array)
                .map(|a| a.iter().map(val_to_string).collect())
                .unwrap_or_default();
            dps.push(DpItem {
                id,
                name,
                description,
                code_modules,
            });
        } else {
            return Err("invalid DP item in specification".to_string());
        }
    }
    Ok(dps)
}

fn parse_cells(
    data: &serde_json::Map<String, Value>,
    frs: &[FrItem],
    dps: &[DpItem],
) -> Result<Vec<FrDpCell>, String> {
    let mut cells = Vec::new();
    if let Some(arr) = data.get("cells").and_then(Value::as_array) {
        for c in arr {
            let obj = c
                .as_object()
                .ok_or_else(|| "cell entry must be an object".to_string())?;
            let w = obj
                .get("weight")
                .map(|v| {
                    v.as_f64()
                        .ok_or_else(|| "cell weight must be numeric".to_string())
                })
                .transpose()?
                .unwrap_or(1.0);
            if w != 0.0 {
                let fr_id = obj
                    .get("fr")
                    .map(val_to_string)
                    .ok_or_else(|| "missing key 'fr' in cell".to_string())?;
                let dp_id = obj
                    .get("dp")
                    .map(val_to_string)
                    .ok_or_else(|| "missing key 'dp' in cell".to_string())?;
                let evidence = obj.get("evidence").map(val_to_string).unwrap_or_default();
                cells.push(FrDpCell {
                    fr_id,
                    dp_id,
                    weight: w,
                    evidence,
                });
            }
        }
    } else if let Some(rows) = data.get("matrix").and_then(Value::as_array) {
        for (i, row_val) in rows.iter().take(frs.len()).enumerate() {
            if let Some(row) = row_val.as_array() {
                for (j, val) in row.iter().take(dps.len()).enumerate() {
                    let active_w = match val {
                        Value::Bool(true) => Some(1.0),
                        Value::String(s) if s == "X" || s == "x" => Some(1.0),
                        Value::Number(n) => n.as_f64().filter(|&x| x != 0.0),
                        _ => None,
                    };
                    if let Some(w) = active_w {
                        cells.push(FrDpCell {
                            fr_id: frs[i].id.clone(),
                            dp_id: dps[j].id.clone(),
                            weight: w,
                            evidence: String::new(),
                        });
                    }
                }
            }
        }
    }
    Ok(cells)
}

/// Load an FR x DP matrix specification JSON file (sparse `cells` or dense `matrix`).
pub fn load_fr_dp_spec(path: &Path) -> Result<FrDpMatrixSpec, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let root: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let data = root
        .as_object()
        .ok_or_else(|| "FR x DP specification must be a JSON object".to_string())?;

    let frs = parse_frs(data)?;
    let dps = parse_dps(data)?;
    let cells = parse_cells(data, &frs, &dps)?;
    let default_proj = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("project")
        .to_string();
    let project = data
        .get("project")
        .map(val_to_string)
        .unwrap_or(default_proj);
    let notes = data.get("notes").map(val_to_string).unwrap_or_default();

    Ok(FrDpMatrixSpec {
        project,
        frs,
        dps,
        cells,
        notes,
    })
}
