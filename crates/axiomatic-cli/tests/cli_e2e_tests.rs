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

    // 1. Initial scan creates both extract cache (AXMC) and snapshot cache (AXMS)
    let r1 = run_cached();
    assert_eq!(r1.status.code(), Some(0));
    let bins: Vec<PathBuf> = fs::read_dir(&cache_dir)
        .expect("cache dir exists")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("bin"))
        .collect();
    let extract_bin = bins.iter().find(|p| p.file_name().unwrap().to_str().unwrap().starts_with("extract-")).expect("extract cache bin");
    let snap_bin = bins.iter().find(|p| p.file_name().unwrap().to_str().unwrap().starts_with("snapshot-")).expect("snapshot cache bin");
    assert!(fs::read(extract_bin).unwrap().starts_with(b"AXMC"));
    assert!(fs::read(snap_bin).unwrap().starts_with(b"AXMS"));

    // 2. Overwrite BOTH cache files with garbage -> must recover cleanly and rewrite valid headers
    fs::write(extract_bin, b"CORRUPT_GARBAGE_BYTES").unwrap();
    fs::write(snap_bin, b"CORRUPT_SNAP_GARBAGE").unwrap();
    let r2 = run_cached();
    assert_eq!(r2.status.code(), Some(0));
    assert!(fs::read(extract_bin).unwrap().starts_with(b"AXMC"));
    assert!(fs::read(snap_bin).unwrap().starts_with(b"AXMS"));

    // 3. Truncate BOTH cache files to 12 bytes -> must recover cleanly without panicking
    let f_ext = fs::read(extract_bin).unwrap();
    let f_snap = fs::read(snap_bin).unwrap();
    fs::write(extract_bin, &f_ext[..12.min(f_ext.len())]).unwrap();
    fs::write(snap_bin, &f_snap[..12.min(f_snap.len())]).unwrap();
    let r3 = run_cached();
    assert_eq!(r3.status.code(), Some(0));
    assert!(fs::read(extract_bin).unwrap().starts_with(b"AXMC"));
    assert!(fs::read(snap_bin).unwrap().starts_with(b"AXMS"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_snapshot_cache_invalidation_across_files_manifests_flags_allowlist_and_deslop() {
    let dir = temp_dir("snap-inval");
    let repo = dir.join("repo");
    let cache_dir = dir.join("cache");
    let out_json = dir.join("out.json");
    write_f(&repo, "tsconfig.json", r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["src/*"]}}}"#);
    write_f(&repo, "src/a.ts", "import { b } from '@lib/b';\nexport function a() { return b(); }\n");
    write_f(&repo, "src/b.ts", "export function b() { return 1; }\n");
    write_f(&repo, "src/extra_test.ts", "export function t() { return 2; }\n");

    let run_json = |extra_args: &[&str], extra_path: Option<&Path>| -> serde_json::Value {
        let mut cmd = Command::new(bin_path());
        cmd.args(["scan", repo.to_str().unwrap(), "--no-matrix", "--no-matrices", "--json-out", out_json.to_str().unwrap()])
            .args(extra_args)
            .env("AXIOMATIC_CACHE_DIR", &cache_dir);
        if let Some(p) = extra_path {
            let cur = std::env::var("PATH").unwrap_or_default();
            cmd.env("PATH", format!("{}:{cur}", p.display()));
        }
        let o = cmd.output().expect("run scan");
        assert!(matches!(o.status.code(), Some(0) | Some(1)), "stderr: {}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_str(&fs::read_to_string(&out_json).unwrap()).unwrap()
    };

    // 1. Initial warm populate + clean warm hit
    let j0 = run_json(&["--level", "file", "--with-deslop", "off"], None);
    let j0_hit = run_json(&["--level", "file", "--with-deslop", "off"], None);
    assert_eq!(j0["summary"], j0_hit["summary"]);
    assert_eq!(j0["summary"]["total_files"], 2);
    assert_eq!(j0["summary"]["total_edges"], 1);

    // 2. Edit 1 source file (introduce cycle b -> a) -> snapshot invalidates!
    std::thread::sleep(std::time::Duration::from_millis(20));
    write_f(&repo, "src/b.ts", "import { a } from './a';\nexport function b() { return a(); }\n");
    let j1 = run_json(&["--level", "file", "--with-deslop", "off"], None);
    assert_eq!(j1["summary"]["scc_count"], 1, "editing 1 file must invalidate snapshot");

    // 3. Add a source file -> invalidates!
    write_f(&repo, "src/c.ts", "export function c() { return 3; }\n");
    let j2 = run_json(&["--level", "file", "--with-deslop", "off"], None);
    assert_eq!(j2["summary"]["total_files"], 3);

    // 4. Delete that source file -> invalidates!
    fs::remove_file(repo.join("src/c.ts")).unwrap();
    let j3 = run_json(&["--level", "file", "--with-deslop", "off"], None);
    assert_eq!(j3["summary"]["total_files"], 2);

    // 5. Edit tsconfig.json (break @lib/* alias) AND extended tsconfig.base.json -> both invalidate!
    std::thread::sleep(std::time::Duration::from_millis(20));
    write_f(&repo, "tsconfig.base.json", r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["src/*"]}}}"#);
    write_f(&repo, "tsconfig.json", r#"{"extends":"./tsconfig.base.json"}"#);
    let j4_ext = run_json(&["--level", "file", "--with-deslop", "off"], None);
    assert_eq!(j4_ext["summary"]["scc_count"], 1, "tsconfig extends base must resolve @lib/*");
    std::thread::sleep(std::time::Duration::from_millis(20));
    write_f(&repo, "tsconfig.base.json", r#"{"compilerOptions":{"baseUrl":".","paths":{"@other/*":["src/*"]}}}"#);
    let j4 = run_json(&["--level", "file", "--with-deslop", "off"], None);
    assert_eq!(j4["summary"]["scc_count"], 0, "editing extended tsconfig.base.json must invalidate snapshot");

    // 6. Edit .gitignore to ignore src/b.ts -> invalidates!
    write_f(&repo, ".gitignore", "src/b.ts\n");
    let j5 = run_json(&["--level", "file", "--with-deslop", "off"], None);
    assert_eq!(j5["summary"]["total_files"], 1, "editing .gitignore must invalidate snapshot");
    fs::remove_file(repo.join(".gitignore")).unwrap();

    // 7. Flag changes: --include-tests, --exclude, --level dir, --lang python
    let j_tests = run_json(&["--level", "file", "--with-deslop", "off", "--include-tests"], None);
    assert_eq!(j_tests["summary"]["total_files"], 3);
    let j_excl = run_json(&["--level", "file", "--with-deslop", "off", "--exclude", "src/b.ts"], None);
    assert_eq!(j_excl["summary"]["total_files"], 1);
    let j_dir = run_json(&["--level", "dir", "--with-deslop", "off"], None);
    assert_eq!(j_dir["summary"]["granularity"], "dir");
    let j_py = run_json(&["--level", "file", "--with-deslop", "off", "--lang", "python"], None);
    assert_eq!(j_py["summary"]["total_files"], 0);

    // 8. Allowlist edit invalidates snapshot
    write_f(&repo, "src/b.ts", "import { a } from './a';\nexport function b() { return a(); }\n");
    write_f(&repo, "tsconfig.json", r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["src/*"]}}}"#);
    let allow_file = dir.join("allow.json");
    write_f(&dir, "allow.json", r#"{"version":1,"allowed_action_ids":[]}"#);
    let j_al0 = run_json(&["--level", "file", "--with-deslop", "off", "--allow", allow_file.to_str().unwrap()], None);
    let first_act = j_al0["actions"][0]["id"].as_str().unwrap().to_string();
    assert!(j_al0["suppressed_action_ids"].as_array().unwrap().is_empty());
    std::thread::sleep(std::time::Duration::from_millis(20));
    write_f(&dir, "allow.json", &format!(r#"{{"version":1,"allowed_action_ids":["{first_act}"]}}"#));
    let j_al1 = run_json(&["--level", "file", "--with-deslop", "off", "--allow", allow_file.to_str().unwrap()], None);
    assert_eq!(j_al1["suppressed_action_ids"].as_array().unwrap().len(), 1);

    // 9. --no-cache never populates a fresh cache directory
    let nocache_dir = dir.join("nocache");
    let _ = Command::new(bin_path())
        .args(["scan", repo.to_str().unwrap(), "--level", "file", "--no-cache", "--with-deslop", "off"])
        .env("AXIOMATIC_CACHE_DIR", &nocache_dir)
        .output()
        .expect("no-cache scan");
    assert!(!nocache_dir.exists(), "--no-cache must not create cache files");

    // 10. --with-deslop auto/on bypasses snapshot when deslop-please is present on PATH
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let fake_bin = dir.join("fakebin");
        fs::create_dir_all(&fake_bin).unwrap();
        let dp = fake_bin.join("deslop-please");
        fs::write(&dp, "#!/bin/sh\necho 'warning[live-rule]: fresh external finding'\necho '  --> src/a.ts:1:1'\n").unwrap();
        let mut perms = fs::metadata(&dp).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&dp, perms).unwrap();
        let j_deslop = run_json(&["--level", "file", "--with-deslop", "auto"], Some(&fake_bin));
        assert_eq!(j_deslop["external_findings"].as_array().unwrap().len(), 1);
    }

    // 11. Fast Section 1 terminal snapshot matches --no-cache stdout byte-for-byte (with matrix!)
    let out_cold = Command::new(bin_path())
        .args(["scan", repo.to_str().unwrap(), "--level", "file", "--no-cache", "--no-color", "--with-deslop", "off"])
        .output()
        .expect("cold terminal scan");
    let out_warm1 = Command::new(bin_path())
        .args(["scan", repo.to_str().unwrap(), "--level", "file", "--no-color", "--with-deslop", "off"])
        .env("AXIOMATIC_CACHE_DIR", &cache_dir)
        .output()
        .expect("warm populate terminal scan");
    let out_warm2 = Command::new(bin_path())
        .args(["scan", repo.to_str().unwrap(), "--level", "file", "--no-color", "--with-deslop", "off"])
        .env("AXIOMATIC_CACHE_DIR", &cache_dir)
        .output()
        .expect("warm fast-section terminal scan");
    assert_eq!(out_cold.stdout, out_warm1.stdout);
    assert_eq!(out_cold.stdout, out_warm2.stdout, "fast Section 1 snapshot stdout must match cold scan byte-for-byte");

    let _ = fs::remove_dir_all(&dir);
}
