//! Exact Python-parity rounding, formatting, POSIX path normalization, tree distance, and UTC clock (Layer 0).

use std::time::{SystemTime, UNIX_EPOCH};

/// Exact Python `round(val, digits)` (IEEE-754 decimal ties-to-even).
pub fn round_py(val: f64, digits: usize) -> f64 {
    if !val.is_finite() {
        return val;
    }
    let scale = match digits {
        0 => 1.0,
        1 => 10.0,
        2 => 100.0,
        3 => 1_000.0,
        4 => 10_000.0,
        _ => 10f64.powi(digits as i32),
    };
    let scaled = val * scale;
    let frac_from_half = (scaled - scaled.floor() - 0.5).abs();
    let res = if frac_from_half > 1e-9 {
        scaled.round_ties_even() / scale
    } else {
        format!("{val:.digits$}").parse::<f64>().unwrap_or(0.0)
    };
    if res == 0.0 {
        0.0
    } else {
        res
    }
}

/// Exact Python `round(total_ones / (n * n), 4)` (IEEE-754 decimal ties-to-even).
pub fn round_propagation_cost(total_ones: u64, n: usize) -> f64 {
    if n == 0 {
        return 0.0;
    }
    let denom = (n as f64) * (n as f64);
    let val = (total_ones as f64) / denom;
    let scaled = val * 10_000.0;
    let frac_from_half = (scaled - scaled.floor() - 0.5).abs();
    if frac_from_half > 1e-9 {
        return scaled.round_ties_even() / 10_000.0;
    }
    format!("{val:.4}").parse::<f64>().unwrap_or(0.0)
}

/// Format an `f64` like Python `str(float)` (always keeping `.0` for whole numbers).
pub fn fmt_py_float(val: f64) -> String {
    let s = format!("{val}");
    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
        format!("{s}.0")
    } else {
        s
    }
}

/// Format an unsigned integer with thousands commas (Python `f"{n:,}"`).
pub fn fmt_with_commas(n: usize) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let len = bytes.len();
    if len <= 3 {
        return s;
    }
    let mut out = String::with_capacity(len + (len - 1) / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

fn split_tree_parts(mod_id: &str) -> Vec<&str> {
    if !mod_id.contains(':') && !mod_id.contains('.') {
        return mod_id.split('/').filter(|p| !p.is_empty()).collect();
    }
    let mut parts = Vec::new();
    let bytes = mod_id.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    let mut start = 0usize;
    while i < n {
        if matches!(bytes[i], b'/' | b':' | b'.') {
            if i > start {
                parts.push(&mod_id[start..i]);
            }
            while i < n && matches!(bytes[i], b'/' | b':' | b'.') {
                i += 1;
            }
            start = i;
        } else {
            i += 1;
        }
    }
    if start < n {
        parts.push(&mod_id[start..n]);
    }
    parts
}

/// Structural hierarchy distance between two module identifiers (`models.tree_distance`).
pub fn tree_distance(mod_a: &str, mod_b: &str) -> usize {
    if mod_a == mod_b {
        return 0;
    }
    let parts_a = split_tree_parts(mod_a);
    let parts_b = split_tree_parts(mod_b);
    let mut common = 0usize;
    for (a, b) in parts_a.iter().zip(parts_b.iter()) {
        if a == b {
            common += 1;
        } else {
            break;
        }
    }
    let dist = (parts_a.len() - common) + (parts_b.len() - common);
    dist.max(1)
}

/// Current UTC timestamp formatted as `YYYY-MM-DDTHH:MM:SSZ` (Howard Hinnant civil-from-days).
pub fn utc_timestamp_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Exact Python `posixpath.normpath` semantics.
pub fn posix_normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let initial_slashes = if path.starts_with('/') {
        if path.starts_with("//") && !path.starts_with("///") {
            2
        } else {
            1
        }
    } else {
        0
    };
    let mut new_comps: Vec<&str> = Vec::new();
    for comp in path.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp != ".."
            || (initial_slashes == 0 && new_comps.is_empty())
            || new_comps.last().is_some_and(|&c| c == "..")
        {
            new_comps.push(comp);
        } else if !new_comps.is_empty() {
            new_comps.pop();
        }
    }
    let mut out = String::with_capacity(path.len());
    for _ in 0..initial_slashes {
        out.push('/');
    }
    out.push_str(&new_comps.join("/"));
    if out.is_empty() {
        ".".to_string()
    } else {
        out
    }
}

/// Split bare filename into `(stem, suffix)` matching `PurePath(name).stem` / `.suffix`.
pub fn split_stem_suffix(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && i < name.len() - 1 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::{fmt_py_float, fmt_with_commas, posix_normpath, round_py, split_stem_suffix, tree_distance};

    #[test]
    fn rounding_and_tree_distance_match_python() {
        assert_eq!(round_py(2.675, 2), 2.67);
        assert_eq!(round_py(0.12345, 4), 0.1235);
        assert_eq!(round_py(0.12344, 4), 0.1234);
        assert_eq!(round_py(-0.0, 2), 0.0);
        assert_eq!(fmt_py_float(100.0), "100.0");
        assert_eq!(fmt_py_float(98.5), "98.5");
        assert_eq!(fmt_with_commas(1234567), "1,234,567");
        assert_eq!(tree_distance("a/b/c", "a/b/d"), 2);
        assert_eq!(tree_distance("a/b", "a/b"), 0);
        assert_eq!(tree_distance("a::b.c", "a/b/d"), 2);
        assert_eq!(posix_normpath("a/b/../c/./d"), "a/c/d");
        assert_eq!(posix_normpath("./foo"), "foo");
        assert_eq!(posix_normpath(""), ".");
        assert_eq!(split_stem_suffix("foo.py"), ("foo", ".py"));
        assert_eq!(split_stem_suffix(".gitignore"), (".gitignore", ""));
    }
}
