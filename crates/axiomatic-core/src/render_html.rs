//! Self-contained, zero-CDN interactive HTML 4-Axis Axiomatic Dashboard renderer (`render_html.py`).

use crate::frdp_types::AxiomaticVerdict;
use crate::json_writer::encode_html_payload_json;
use crate::scan_types::ScanResult;

const DASHBOARD_TEMPLATE: &str = include_str!("dashboard_template.html");

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Render the standalone interactive 4-axis HTML dashboard (identical structure to `render_html.py`).
pub fn render_html_dashboard(
    result: &ScanResult,
    verdict: Option<&AxiomaticVerdict>,
) -> Result<String, String> {
    let json_blob = encode_html_payload_json(result, verdict)?;
    let title = escape_html(&format!("Axiomatic 4-Axis Audit \u{2014} {}", result.repo_root));
    Ok(DASHBOARD_TEMPLATE
        .replace("__AXIOMATIC_TITLE__", &title)
        .replace("__AXIOMATIC_JSON__", &json_blob))
}
