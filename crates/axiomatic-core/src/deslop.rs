//! Optional soft integration bridge for `deslop-please` (`deslop_bridge.py`).

use std::env;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use regex::Regex;

use crate::scan_types::ExternalFinding;

fn ansi_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").expect("valid regex"))
}

fn error_header_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(error|warning)\[([a-z0-9_-]+)\]:\s*(.+)$").expect("valid regex"))
}

fn loc_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*-->\s*(.+)$").expect("valid regex"))
}

fn map_deslop_lang(lang: &str) -> Option<&'static str> {
    match lang.trim().to_ascii_lowercase().as_str() {
        "rust" | "rs" => Some("rust"),
        "typescript" | "ts" | "javascript" | "js" => Some("typescript"),
        "go" | "golang" => Some("go"),
        "python" | "py" => Some("python"),
        _ => None,
    }
}

fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let cand = dir.join(binary);
        if cand.is_file() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = std::fs::metadata(&cand) {
                    if (meta.permissions().mode() & 0o111) == 0 {
                        continue;
                    }
                }
            }
            return Some(cand);
        }
    }
    None
}

/// Return true if `deslop-please` is currently installed and executable on `PATH`.
pub fn deslop_binary_available() -> bool {
    find_in_path("deslop-please").is_some()
}

fn spawn_pipe_drain<R: Read + Send + 'static>(pipe: Option<R>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    })
}

/// Run `deslop-please` if installed on `PATH` and parse diagnostics into `ExternalFinding`s.
pub fn run_deslop_bridge(
    repo_root: &Path,
    lang: Option<&str>,
    timeout_seconds: u64,
) -> (bool, Vec<ExternalFinding>) {
    let Some(binary) = find_in_path("deslop-please") else {
        return (false, Vec::new());
    };
    let mut cmd = Command::new(binary);
    if let Some(norm_lang) = lang.and_then(map_deslop_lang) {
        cmd.arg("--lang").arg(norm_lang);
    }
    cmd.current_dir(repo_root)
        .env("NO_COLOR", "1")
        .env_remove("FORCE_COLOR")
        .env_remove("CLICOLOR_FORCE")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let Ok(mut child) = cmd.spawn() else {
        return (false, Vec::new());
    };
    let out_reader = spawn_pipe_drain(child.stdout.take());
    let err_reader = spawn_pipe_drain(child.stderr.take());

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out = true;
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                timed_out = true;
                break;
            }
        }
    }
    let out_bytes = out_reader.join().unwrap_or_default();
    let err_bytes = err_reader.join().unwrap_or_default();
    if timed_out {
        return (false, Vec::new());
    }

    let stdout = String::from_utf8_lossy(&out_bytes);
    let stderr = String::from_utf8_lossy(&err_bytes);
    let combined_raw = format!("{stdout}\n{stderr}");
    let combined = ansi_re().replace_all(&combined_raw, "");

    let hdr_re = error_header_re();
    let loc_r = loc_re();
    let root_str = repo_root.to_string_lossy().to_string();

    let mut findings = Vec::new();
    let mut cur_sev: Option<String> = None;
    let mut cur_rule: Option<String> = None;
    let mut cur_msg: Option<String> = None;
    let mut cur_loc = String::new();

    let flush = |findings: &mut Vec<ExternalFinding>,
                 sev: &mut Option<String>,
                 rule: &mut Option<String>,
                 msg: &mut Option<String>,
                 loc: &mut String| {
        if let (Some(r), Some(m)) = (rule.take(), msg.take()) {
            findings.push(ExternalFinding {
                tool: "deslop-please".to_string(),
                rule: r,
                severity: sev.take().unwrap_or_else(|| "error".to_string()),
                location: if loc.is_empty() { root_str.clone() } else { loc.clone() },
                message: m.trim().to_string(),
            });
        }
        *sev = None;
        loc.clear();
    };

    for line in combined.lines() {
        if let Some(cap) = hdr_re.captures(line.trim()) {
            flush(&mut findings, &mut cur_sev, &mut cur_rule, &mut cur_msg, &mut cur_loc);
            cur_sev = Some(cap[1].to_string());
            cur_rule = Some(cap[2].to_string());
            cur_msg = Some(cap[3].to_string());
            continue;
        }
        if cur_rule.is_some() && cur_loc.is_empty() {
            if let Some(cap) = loc_r.captures(line) {
                cur_loc = cap[1].trim().to_string();
            }
        }
    }
    flush(&mut findings, &mut cur_sev, &mut cur_rule, &mut cur_msg, &mut cur_loc);
    (true, findings)
}
