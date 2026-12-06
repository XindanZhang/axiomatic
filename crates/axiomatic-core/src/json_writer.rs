//! Streamed JSON writer for ScanResult (zero NxN RAM expansion) and compact HTML payload encoder.

use std::io::{self, Write};
use std::path::Path;
use std::sync::OnceLock;

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_json::{json, Value};

use crate::dsm_types::ModuleMetrics;
use crate::frdp_types::AxiomaticVerdict;
use crate::scan_types::{LazyMatrices, ScanResult};

fn byte_to_csv_table() -> &'static [&'static str; 256] {
    static TABLE: OnceLock<[&'static str; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut arr = [""; 256];
        for (b, slot) in arr.iter_mut().enumerate() {
            let mut s = String::with_capacity(16);
            for bit in 0..8 {
                s.push(if (b >> bit) & 1 != 0 { '1' } else { '0' });
                s.push(',');
            }
            *slot = Box::leak(s.into_boxed_str());
        }
        arr
    })
}

struct IndentWriter<'a, W: Write> {
    inner: &'a mut W,
}

impl<W: Write> Write for IndentWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut start = 0usize;
        for (i, &b) in buf.iter().enumerate() {
            if b == b'\n' {
                self.inner.write_all(&buf[start..=i])?;
                self.inner.write_all(b"  ")?;
                start = i + 1;
            }
        }
        if start < buf.len() {
            self.inner.write_all(&buf[start..])?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn write_pretty_field<W: Write, T: Serialize + ?Sized>(
    w: &mut W,
    key: &str,
    val: &T,
    comma: bool,
) -> io::Result<()> {
    write!(w, "  \"{key}\": ")?;
    let mut iw = IndentWriter { inner: w };
    serde_json::to_writer_pretty(&mut iw, val)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if comma {
        w.write_all(b",\n")
    } else {
        w.write_all(b"\n")
    }
}

struct OrderedModulesMap<'a>(&'a ScanResult);

impl Serialize for OrderedModulesMap<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.ordered_modules.len()))?;
        for m in &self.0.ordered_modules {
            if let Some(mm) = self.0.modules.get(m) {
                map.serialize_entry(m, mm)?;
            }
        }
        map.end()
    }
}

fn write_modules_map<W: Write>(w: &mut W, result: &ScanResult) -> io::Result<()> {
    write_pretty_field(w, "modules", &OrderedModulesMap(result), true)
}

fn write_direct_matrix<W: Write>(w: &mut W, matrices: &LazyMatrices) -> io::Result<()> {
    let n = matrices.n;
    w.write_all(b"  \"matrix\": ")?;
    if n == 0 {
        return w.write_all(b"[],\n");
    }
    let mut zero_row = Vec::with_capacity(n * 2);
    for c in 0..n {
        if c > 0 {
            zero_row.push(b',');
        }
        zero_row.push(b'0');
    }
    w.write_all(b"[\n")?;
    let mut row_buf = Vec::with_capacity(n * 2 + 16);
    for (r, sparse_row) in matrices.direct_rows.iter().enumerate() {
        w.write_all(b"    [")?;
        if sparse_row.is_empty() {
            w.write_all(&zero_row)?;
        } else {
            row_buf.clear();
            let mut pos = 0usize;
            for &(col, weight) in sparse_row {
                let off = col * 2;
                row_buf.extend_from_slice(&zero_row[pos..off]);
                let _ = write!(&mut row_buf, "{weight}");
                pos = off + 1;
            }
            row_buf.extend_from_slice(&zero_row[pos..]);
            w.write_all(&row_buf)?;
        }
        if r + 1 < n {
            w.write_all(b"],\n")?;
        } else {
            w.write_all(b"]\n")?;
        }
    }
    w.write_all(b"  ],\n")
}

fn write_visibility_matrix<W: Write>(w: &mut W, matrices: &LazyMatrices) -> io::Result<()> {
    let n = matrices.n;
    w.write_all(b"  \"visibility_matrix\": ")?;
    if n == 0 {
        return w.write_all(b"[],\n");
    }
    let table = byte_to_csv_table();
    let n_bytes = n.div_ceil(8);
    let csv_len = n * 2 - 1;
    let mut row_buf = Vec::with_capacity(n_bytes * 16);
    let mut last_comp: Option<usize> = None;

    w.write_all(b"[\n")?;
    for (r, &cid) in matrices.row_comp.iter().enumerate() {
        if last_comp != Some(cid) {
            row_buf.clear();
            let words = matrices.dep_masks.row(cid);
            for b_idx in 0..n_bytes {
                let word = words[b_idx >> 3];
                let byte = ((word >> ((b_idx & 7) * 8)) & 0xFF) as usize;
                row_buf.extend_from_slice(table[byte].as_bytes());
            }
            row_buf.truncate(csv_len);
            last_comp = Some(cid);
        }
        w.write_all(b"    [")?;
        w.write_all(&row_buf)?;
        if r + 1 < n {
            w.write_all(b"],\n")?;
        } else {
            w.write_all(b"]\n")?;
        }
    }
    w.write_all(b"  ],\n")
}

/// Stream a `ScanResult` as pretty-printed JSON (matching `ScanResult.iter_json(indent=2)`).
pub fn write_scan_json<W: Write>(
    w: &mut W,
    result: &ScanResult,
    include_matrices: bool,
) -> io::Result<()> {
    w.write_all(b"{\n")?;
    write_pretty_field(w, "repo_root", &result.repo_root, true)?;
    write_pretty_field(w, "timestamp", &result.timestamp, true)?;
    write_pretty_field(w, "summary", &result.summary, true)?;
    write_pretty_field(w, "ordered_modules", &result.ordered_modules, true)?;
    if include_matrices {
        write_direct_matrix(w, &result.matrices)?;
        write_visibility_matrix(w, &result.matrices)?;
    }
    write_modules_map(w, result)?;
    write_pretty_field(w, "edges", &result.edges, true)?;
    write_pretty_field(w, "coupled_blocks", &result.coupled_blocks, true)?;
    write_pretty_field(w, "smells", &result.smells, true)?;
    write_pretty_field(w, "what_if_cuts", &result.what_if_cuts, true)?;
    write_pretty_field(w, "actions", &result.actions, true)?;
    write_pretty_field(w, "zero_cycle_plan", &result.zero_cycle_plan, true)?;
    write_pretty_field(w, "external_findings", &result.external_findings, true)?;
    write_pretty_field(w, "suppressed_action_ids", &result.suppressed_action_ids, false)?;
    w.write_all(b"}\n")
}

/// Serialize slimmed `(scan, verdict)` payload to XSS-safe compact JSON for HTML embedding.
pub fn encode_html_payload_json(
    result: &ScanResult,
    verdict: Option<&AxiomaticVerdict>,
) -> Result<String, String> {
    let mut modules_map = serde_json::Map::with_capacity(result.ordered_modules.len());
    for m in &result.ordered_modules {
        if let Some(mm) = result.modules.get(m) {
            modules_map.insert(
                m.clone(),
                serde_json::to_value(mm).map_err(|e| e.to_string())?,
            );
        }
    }
    let scan_val = json!({
        "repo_root": result.repo_root,
        "timestamp": result.timestamp,
        "summary": result.summary,
        "ordered_modules": result.ordered_modules,
        "modules": modules_map,
        "edges": result.edges,
        "coupled_blocks": result.coupled_blocks,
        "smells": result.smells,
        "what_if_cuts": result.what_if_cuts,
        "actions": result.actions,
        "zero_cycle_plan": result.zero_cycle_plan,
        "external_findings": result.external_findings,
        "suppressed_action_ids": result.suppressed_action_ids,
    });
    let payload = json!({
        "scan": scan_val,
        "verdict": verdict,
    });
    let compact = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    Ok(compact
        .replace('<', "\\u003c")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029"))
}

/// Generate a pre-populated FR x DP JSON template grounded in discovered DPs (`pipeline.generate_fr_dp_skeleton`).
pub fn generate_fr_dp_skeleton(result: &ScanResult) -> Value {
    let mut dps = Vec::with_capacity(result.ordered_modules.len());
    let mut frs = Vec::with_capacity(result.ordered_modules.len());
    let mut cells = Vec::with_capacity(result.ordered_modules.len());

    for (idx, mod_id) in result.ordered_modules.iter().enumerate() {
        let num = idx + 1;
        let dp_id = format!("DP{num}");
        let fr_id = format!("FR{num}");
        let mm: Option<&ModuleMetrics> = result.modules.get(mod_id);
        let desc = match mm {
            Some(m) => format!(
                "Role={}, Layer={}, {} LOC, Ca={}, Ce={}",
                m.role, m.layer, m.loc, m.fan_in, m.fan_out
            ),
            None => String::new(),
        };
        let ev = mm
            .and_then(|m| m.files.first())
            .cloned()
            .unwrap_or_else(|| mod_id.clone());

        dps.push(json!({
            "id": dp_id,
            "name": mod_id,
            "description": desc,
            "code_modules": [mod_id],
        }));
        frs.push(json!({
            "id": fr_id,
            "name": format!("<Describe Functional Requirement served by {mod_id}>"),
            "description": "",
        }));
        cells.push(json!({
            "fr": fr_id,
            "dp": dp_id,
            "evidence": ev,
        }));
    }

    let proj = Path::new(&result.repo_root)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();

    json!({
        "project": proj,
        "notes": "Fill in true business Functional Requirements (FRs) and every DP that affects each FR. Then run: axiomatic verify <this_file.json> --repo <repo_path> to test both conceptual [A] and code-verified effective [A_eff] = bool(A * (I + D)*).",
        "frs": frs,
        "dps": dps,
        "cells": cells,
    })
}
