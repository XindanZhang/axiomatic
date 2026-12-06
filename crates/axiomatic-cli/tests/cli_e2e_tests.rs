//! End-to-end subprocess CLI tests for the standalone pure-Rust `axiomatic` binary.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_axiomatic")
}

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let d = std::env::temp_dir().join(format!("axiomatic-cli-{tag}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&d).expect("mkdir");
    d
}

fn write_f(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    if let Some(par) = p.parent() {
        fs::create_dir_all(par).expect("mkdir parent");
    }
    fs::write(p, body).expect("write");
}

fn run_cli(args: &[&str]) -> Output {
    Command::new(bin_path()).args(args).output().expect("spawn axiomatic")
}

#[test]
fn cli_version_and_removed_html_commands_are_rejected() {
    let ver = run_cli(&["--version"]);
    assert_eq!(ver.status.code(), Some(0));
    let out = String::from_utf8_lossy(&ver.stdout);
    assert!(out.contains("axiomatic"), "unexpected --version output: {out}");

    // `report` subcommand and `--html-out` were dropped in the pure-Rust slimdown
    let rep = run_cli(&["report", "."]);
    assert_ne!(rep.status.code(), Some(0));
    let html_flag = run_cli(&["scan", ".", "--html-out", "/tmp/out.html"]);
    assert_ne!(html_flag.status.code(), Some(0));
}

#[test]
fn cli_self_audit_passes_100_health_decoupled_gate() {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let out = Command::new(bin_path())
        .args([
            "scan",
            workspace_root.to_str().unwrap(),
            "--no-cache",
            "--level",
            "file",
            "--with-deslop",
            "off",
            "--fail-on-coupled",
            "--min-health",
            "100",
        ])
        .output()
        .expect("run self-audit");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "self-audit failed!\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(stdout.contains("100.0/100"));
    assert!(stdout.contains("DECOUPLED"));
}

#[test]
fn cli_full_workflow_scan_skeleton_verify_diff_allowlist_and_init_agents() {
    let dir = temp_dir("workflow");
    let repo = dir.join("repo");
    write_f(&repo, "a.py", "import b\ndef fa(): return b.fb()\n");
    write_f(&repo, "b.py", "import a\ndef fb(): return a.fa()\n");
    write_f(&repo, "leaf.py", "def ok(): return 1\n");

    let before_json = dir.join("before.json");
    let after_json = dir.join("after.json");
    let skel_json = dir.join("fr_dp.json");
    let allow_json = dir.join(".axiomatic.allow.json");
    let agents_md = dir.join("AGENTS.md");

    // 1. Scan coupled repo with --json-out --no-matrices --update-allow --fail-on-coupled
    let s1 = run_cli(&[
        "scan",
        repo.to_str().unwrap(),
        "--no-cache",
        "--level",
        "file",
        "--with-deslop",
        "off",
        "--json-out",
        before_json.to_str().unwrap(),
        "--no-matrices",
        "--update-allow",
        allow_json.to_str().unwrap(),
        "--fail-on-coupled",
    ]);
    assert_eq!(s1.status.code(), Some(1), "coupled repo must exit 1 with --fail-on-coupled");
    let j1: serde_json::Value = serde_json::from_str(&fs::read_to_string(&before_json).unwrap()).unwrap();
    assert!(j1.get("matrix").is_none(), "--no-matrices must omit dense matrix");
    assert_eq!(j1["summary"]["matrix_classification"], "COUPLED");

    // 2. Allowlist suppresses baseline actions and --update-allow is idempotent
    let s_allow = run_cli(&[
        "scan",
        repo.to_str().unwrap(),
        "--no-cache",
        "--level",
        "file",
        "--with-deslop",
        "off",
        "--allow",
        allow_json.to_str().unwrap(),
        "--update-allow",
        allow_json.to_str().unwrap(),
    ]);
    assert_eq!(s_allow.status.code(), Some(0));
    let allow_out = String::from_utf8_lossy(&s_allow.stdout);
    assert!(allow_out.contains("Allowlist suppressed"));

    // 3. Skeleton + Verify (with code penetration)
    let sk = run_cli(&[
        "skeleton",
        repo.to_str().unwrap(),
        "--level",
        "file",
        "--no-cache",
        "-o",
        skel_json.to_str().unwrap(),
    ]);
    assert_eq!(sk.status.code(), Some(0));
    let vf = run_cli(&[
        "verify",
        skel_json.to_str().unwrap(),
        "--repo",
        repo.to_str().unwrap(),
        "--level",
        "file",
        "--no-cache",
        "--fail-on-coupled",
    ]);
    assert_eq!(vf.status.code(), Some(1), "code-penetrated coupled matrix must exit 1");

    // 4. Break cycle, re-scan, and verify `diff --fail-on-regression` reports IMPROVED
    write_f(&repo, "b.py", "def fb(): return 2\n");
    let s2 = run_cli(&[
        "scan",
        repo.to_str().unwrap(),
        "--no-cache",
        "--level",
        "file",
        "--with-deslop",
        "off",
        "--json-out",
        after_json.to_str().unwrap(),
        "--no-matrices",
        "--fail-on-coupled",
        "--min-health",
        "-1.0",
    ]);
    assert_eq!(s2.status.code(), Some(0), "clean repo with negative min-health must pass");

    let d_imp = run_cli(&[
        "diff",
        before_json.to_str().unwrap(),
        after_json.to_str().unwrap(),
        "--fail-on-regression",
    ]);
    assert_eq!(d_imp.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&d_imp.stdout).contains("IMPROVED"));

    let d_reg = run_cli(&[
        "diff",
        after_json.to_str().unwrap(),
        before_json.to_str().unwrap(),
        "--fail-on-regression",
    ]);
    assert_eq!(d_reg.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&d_reg.stdout).contains("REGRESSED"));

    // 5. init-agents --append is idempotent
    let ia1 = run_cli(&["init-agents", "--append", agents_md.to_str().unwrap()]);
    assert_eq!(ia1.status.code(), Some(0));
    let first_text = fs::read_to_string(&agents_md).unwrap();
    let ia2 = run_cli(&["init-agents", "--append", agents_md.to_str().unwrap()]);
    assert_eq!(ia2.status.code(), Some(0));
    assert_eq!(fs::read_to_string(&agents_md).unwrap(), first_text);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_error_paths_and_exclude_globs_return_clean_exit_codes() {
    let dir = temp_dir("errs");
    let missing = dir.join("does-not-exist");
    let r1 = run_cli(&["scan", missing.to_str().unwrap(), "--no-cache"]);
    assert_eq!(r1.status.code(), Some(2));

    let bad_json = dir.join("bad.json");
    fs::write(&bad_json, "{ not valid json").unwrap();
    let r2 = run_cli(&["verify", bad_json.to_str().unwrap()]);
    assert_eq!(r2.status.code(), Some(2));
    let r3 = run_cli(&["diff", bad_json.to_str().unwrap(), bad_json.to_str().unwrap()]);
    assert_eq!(r3.status.code(), Some(2));

    // Bracket-glob --exclude must never panic
    let repo = dir.join("globrepo");
    write_f(&repo, "keep.py", "def ok(): return 1\n");
    write_f(&repo, "a.py", "def skip(): return 2\n");
    let r4 = run_cli(&[
        "scan",
        repo.to_str().unwrap(),
        "--no-cache",
        "--with-deslop",
        "off",
        "--exclude",
        "[a&&b].py",
        "--exclude",
        "[z-a].py",
    ]);
    assert_eq!(r4.status.code(), Some(0));

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn cli_deslop_bridge_drains_large_pipe_output_without_deadlock() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("deslop-pipe");
    let bin_dir = dir.join("fakebin");
    let repo = dir.join("repo");
    fs::create_dir_all(&bin_dir).unwrap();
    write_f(&repo, "app.py", "def ok(): return 1\n");

    let fake = bin_dir.join("deslop-please");
    fs::write(
        &fake,
        concat!(
            "#!/bin/sh\n",
            "python3 -c '",
            "import sys\n",
            "sys.stderr.write(\"\\x1b[31merror[field-leak]: leaked state\\x1b[0m\\n  --> app.py:1\\n\" * 3000)\n",
            "sys.stdout.write(\"warning[time-in-test]: sleep call\\n  --> app.py:1\\n\" * 3000)\n",
            "'\n",
        ),
    )
    .unwrap();
    let mut perms = fs::metadata(&fake).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake, perms).unwrap();

    let path_env = format!("{}:{}", bin_dir.display(), std::env::var("PATH").unwrap_or_default());
    let json_out = dir.join("out.json");
    let res = Command::new(bin_path())
        .args([
            "scan",
            repo.to_str().unwrap(),
            "--no-cache",
            "--with-deslop",
            "on",
            "--json-out",
            json_out.to_str().unwrap(),
            "--no-matrices",
        ])
        .env("PATH", path_env)
        .output()
        .expect("run with fake deslop");
    assert_eq!(res.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&res.stderr));
    let payload: serde_json::Value = serde_json::from_str(&fs::read_to_string(&json_out).unwrap()).unwrap();
    let ext = payload["external_findings"].as_array().unwrap();
    assert!(ext.len() >= 6000, "expected >=6000 bridged findings, got {}", ext.len());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_corrupt_and_truncated_cache_file_recovers_cleanly() {
    let dir = temp_dir("cache-corrupt");
    let repo = dir.join("repo");
    let cache_dir = dir.join("cache");
    write_f(&repo, "a.py", "import b\ndef fa(): return b.fb()\n");
    write_f(&repo, "b.py", "def fb(): return 1\n");

    let run_cached = || {
        Command::new(bin_path())
            .args(["scan", repo.to_str().unwrap(), "--level", "file", "--with-deslop", "off"])
            .env("AXIOMATIC_CACHE_DIR", &cache_dir)
            .output()
            .expect("run cached scan")
    };

    // 1. Initial scan creates exactly one real .bin cache file in AXIOMATIC_CACHE_DIR
    let r1 = run_cached();
    assert_eq!(r1.status.code(), Some(0));
    let bins: Vec<PathBuf> = fs::read_dir(&cache_dir)
        .expect("cache dir exists")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("bin"))
        .collect();
    assert_eq!(bins.len(), 1, "expected 1 cache .bin file in {}: {bins:?}", cache_dir.display());
    let cache_file = &bins[0];
    assert!(fs::read(cache_file).unwrap().starts_with(b"AXMC"));

    // 2. Overwrite cache file with garbage bytes -> must recover cleanly and rewrite valid AXMC cache
    fs::write(cache_file, b"CORRUPT_GARBAGE_BYTES").unwrap();
    let r2 = run_cached();
    assert_eq!(r2.status.code(), Some(0));
    assert!(fs::read(cache_file).unwrap().starts_with(b"AXMC"));

    // 3. Truncate cache file to 12 bytes -> must recover cleanly without panicking
    let full = fs::read(cache_file).unwrap();
    fs::write(cache_file, &full[..12.min(full.len())]).unwrap();
    let r3 = run_cached();
    assert_eq!(r3.status.code(), Some(0));
    assert!(fs::read(cache_file).unwrap().starts_with(b"AXMC"));

    let _ = fs::remove_dir_all(&dir);
}
