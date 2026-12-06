//! Standalone native Rust CLI for Axiomatic (`cli.py` parity, zero Python/PyO3 dependencies).

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufWriter, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use axiomatic_core::allowlist::{compute_scan_diff, save_allowlist};
use axiomatic_core::axiomatic_math::verify_axiomatic_design;
use axiomatic_core::frdp_spec::load_fr_dp_spec;
use axiomatic_core::json_writer::{generate_fr_dp_skeleton, write_scan_json};
use axiomatic_core::pipeline::run_full_scan;
use axiomatic_core::render_html::render_html_dashboard;
use axiomatic_core::render_terminal::{
    render_axiomatic_verdict_terminal, render_diff_terminal, render_scan_terminal,
};
use axiomatic_core::rounding::fmt_py_float;
use axiomatic_core::scan_types::{ScanConfig, ScanResult};
use clap::{Args, Parser, Subcommand, ValueEnum};

const AGENTS_MD_SNIPPET: &str = "## Architecture Quality Gate (`axiomatic`)

- Run `axiomatic scan .` to check deterministic 4-axis architectural health (MIT Axiomatic Design DSM lower-triangularity, Harvard Propagation Cost, Robert Martin SDP, and Parnas/Ousterhout Module Depth & Connascence).
- Every architectural issue MUST be fixed from **first principles** — never silence warnings with mechanical wrappers or cosmetic file moves:
  - **Upper-triangle feedback / SCC (`axiomatic-dsm`)**: Determine the intended dependency direction (lower-triangular DAG). Break cycles via Dependency Inversion (Protocol/Interface/Port), extract a shared leaf Design Rule, or lift orchestration into a higher Coordinator.
  - **Stability Inversion (`martin-sdp`)**: Stable widely-depended modules (`low I`) must never depend on volatile unstable modules (`high I`). Invert the arrow using an abstraction owned by the stable module.
  - **God / Shallow Modules & Connascence (`module-depth`, `structural-hotspot`, `connascence`)**: Split unrelated FRs into independent DPs, separate pure domain logic (Functional Core) from I/O (Imperative Shell), hide private helpers behind 2-5 deep facade operations, and downgrade strong Connascence (globals, >=6 positional params, wildcard imports).
- Before refactoring, capture a baseline (`axiomatic scan . --json-out before.json`); after refactoring, prove objective improvement with `axiomatic scan . --json-out after.json && axiomatic diff before.json after.json`.
- For major features or architecture reviews, map Functional Requirements (FRs) to real code modules (DPs) and verify ground-truth decoupling with `axiomatic verify fr_dp.json --repo .`.
";

#[derive(Copy, Clone, Debug, ValueEnum)]
enum DeslopMode {
    Auto,
    On,
    Off,
}

impl DeslopMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }
}

#[derive(Args, Debug)]
struct ScanCommonArgs {
    /// Path to target repository (default: .)
    #[arg(default_value = ".")]
    path: PathBuf,
    /// Module DP granularity: auto | file | dir | depth:N (default: auto)
    #[arg(long, default_value = "auto")]
    level: String,
    /// Filter language(s) (repeatable): py, ts, js, go, rust, java, kt, cs, c, cpp, swift, rb, php
    #[arg(long = "lang", action = clap::ArgAction::Append)]
    languages: Vec<String>,
    /// Include test files in DSM graph
    #[arg(long)]
    include_tests: bool,
    /// Additional glob pattern(s) to exclude (repeatable)
    #[arg(long, action = clap::ArgAction::Append)]
    exclude: Vec<String>,
    /// Bypass incremental file extraction cache
    #[arg(long)]
    no_cache: bool,
    /// Optional integration with `deslop-please` if installed (default: auto)
    #[arg(long, value_enum, default_value_t = DeslopMode::Auto)]
    with_deslop: DeslopMode,
    /// Path to baseline allowlist JSON
    #[arg(long)]
    allow: Option<PathBuf>,
    /// Write current actions to allowlist JSON
    #[arg(long)]
    update_allow: Option<PathBuf>,
    /// Disable ANSI colors
    #[arg(long)]
    no_color: bool,
}

impl ScanCommonArgs {
    fn to_config(&self) -> ScanConfig {
        ScanConfig {
            level: self.level.clone(),
            languages: if self.languages.is_empty() {
                None
            } else {
                Some(self.languages.clone())
            },
            include_tests: self.include_tests,
            exclude_patterns: self.exclude.clone(),
            with_deslop: self.with_deslop.as_str().to_string(),
            allowlist_path: self.allow.clone(),
            use_cache: !self.no_cache,
        }
    }
}

#[derive(Parser, Debug)]
#[command(
    name = "axiomatic",
    version = env!("CARGO_PKG_VERSION"),
    about = "Deterministic 4-Axis Codebase Architecture Analyzer & MIT Axiomatic Design Optimizer"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Run 4-Axis deterministic static codebase scan (DSM + SDP + Playbook)
    Scan {
        #[command(flatten)]
        common: ScanCommonArgs,
        /// Hide ASCII DSM matrix
        #[arg(long)]
        no_matrix: bool,
        /// Omit dense NxN matrix and visibility_matrix arrays from --json-out
        #[arg(long)]
        no_matrices: bool,
        /// Write full scan JSON to path
        #[arg(long)]
        json_out: Option<PathBuf>,
        /// Write interactive HTML dashboard to path
        #[arg(long)]
        html_out: Option<PathBuf>,
        /// Exit non-zero (1) if DSM is COUPLED (upper-triangle edges > 0)
        #[arg(long)]
        fail_on_coupled: bool,
        /// CI quality gate: exit non-zero (1) if health score < threshold
        #[arg(long, allow_hyphen_values = true)]
        min_health: Option<f64>,
    },
    /// Generate standalone interactive HTML 4-Axis Dashboard
    Report {
        #[command(flatten)]
        common: ScanCommonArgs,
        /// HTML output path
        #[arg(short = 'o', long, default_value = "axiomatic-report.html")]
        output: PathBuf,
        /// Optional FR x DP JSON to embed in dashboard
        #[arg(long)]
        matrix: Option<PathBuf>,
    },
    /// Verify an MIT Axiomatic Design FR x DP matrix (with optional ground-truth code penetration!)
    Verify {
        /// Path to FR x DP JSON specification
        matrix_file: PathBuf,
        /// Optional repo path for [A_eff] = bool(A * (I+D)*) check
        #[arg(long)]
        repo: Option<PathBuf>,
        /// Module granularity when --repo is given
        #[arg(long, default_value = "auto")]
        level: String,
        /// Filter language(s) when --repo is given (match scan/skeleton flags)
        #[arg(long = "lang", action = clap::ArgAction::Append)]
        languages: Vec<String>,
        /// Include test files when --repo is given
        #[arg(long)]
        include_tests: bool,
        /// Bypass incremental file extraction cache
        #[arg(long)]
        no_cache: bool,
        /// Additional glob pattern(s) to exclude when --repo is given
        #[arg(long, action = clap::ArgAction::Append)]
        exclude: Vec<String>,
        /// Write verdict JSON to path
        #[arg(long)]
        json_out: Option<PathBuf>,
        /// Exit 1 if matrix is not lower-triangular
        #[arg(long)]
        fail_on_coupled: bool,
        /// Disable ANSI colors
        #[arg(long)]
        no_color: bool,
    },
    /// Generate a pre-populated FR x DP JSON template grounded in real discovered code DPs
    Skeleton {
        #[command(flatten)]
        common: ScanCommonArgs,
        /// Write JSON template to path (default: stdout)
        #[arg(short = 'o', long)]
        output: Option<PathBuf>,
    },
    /// Compare before/after scan JSONs to verify refactoring improvement
    Diff {
        /// Before scan JSON
        before: PathBuf,
        /// After scan JSON
        after: PathBuf,
        /// Exit 1 if architecture regressed
        #[arg(long)]
        fail_on_regression: bool,
        /// Disable ANSI colors
        #[arg(long)]
        no_color: bool,
    },
    /// Print (or append) recommended AGENTS.md architecture instructions
    InitAgents {
        /// Append snippet to given AGENTS.md file
        #[arg(long)]
        append: Option<PathBuf>,
    },
}

fn write_text_safe(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
    }
    fs::write(path, content).map_err(|e| format!("{}: {e}", path.display()))
}

fn write_scan_json_file(path: &Path, result: &ScanResult, include_matrices: bool) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
    }
    let file = File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut writer = BufWriter::with_capacity(256 * 1024, file);
    write_scan_json(&mut writer, result, include_matrices)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    writer.flush().map_err(|e| format!("{}: {e}", path.display()))
}

fn maybe_update_allowlist(path: Option<&Path>, result: &ScanResult) -> Result<(), String> {
    let Some(allow_path) = path else {
        return Ok(());
    };
    save_allowlist(allow_path, &result.actions, &result.suppressed_action_ids)?;
    let mut total_ids: HashSet<&str> = result
        .suppressed_action_ids
        .iter()
        .map(String::as_str)
        .collect();
    for a in &result.actions {
        total_ids.insert(a.id.as_str());
    }
    println!(
        "Updated allowlist at {} ({} action IDs)",
        allow_path.display(),
        total_ids.len()
    );
    Ok(())
}

fn cmd_init_agents(append: Option<&Path>) -> u8 {
    if let Some(path) = append {
        let existing = if path.is_file() {
            match fs::read_to_string(path) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("axiomatic error: {}: {e}", path.display());
                    return 2;
                }
            }
        } else {
            String::new()
        };
        let sep = if !existing.is_empty() && !existing.ends_with("\n\n") {
            "\n\n"
        } else {
            ""
        };
        let content = format!("{existing}{sep}{AGENTS_MD_SNIPPET}");
        if let Err(e) = write_text_safe(path, &content) {
            eprintln!("axiomatic error: {e}");
            return 2;
        }
        println!("Appended axiomatic guidelines to {}", path.display());
    } else {
        println!("{AGENTS_MD_SNIPPET}");
    }
    0
}

fn cmd_diff(before: &Path, after: &Path, fail_on_regression: bool, use_color: bool) -> u8 {
    let load = |p: &Path| -> Result<serde_json::Value, String> {
        let txt = fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
        serde_json::from_str(&txt).map_err(|e| e.to_string())
    };
    let diff = match (load(before), load(after)) {
        (Ok(b), Ok(a)) => match compute_scan_diff(&b, &a) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("axiomatic error: {e}");
                return 2;
            }
        },
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("axiomatic error: {e}");
            return 2;
        }
    };
    println!("{}", render_diff_terminal(&diff, use_color));
    u8::from(fail_on_regression && diff.verdict == "REGRESSED")
}

struct VerifyCmdOpts<'a> {
    matrix_file: &'a Path,
    repo: Option<&'a Path>,
    level: &'a str,
    languages: &'a [String],
    include_tests: bool,
    no_cache: bool,
    exclude: &'a [String],
    json_out: Option<&'a Path>,
    fail_on_coupled: bool,
    use_color: bool,
}

fn cmd_verify(opts: &VerifyCmdOpts<'_>) -> u8 {
    let spec = match load_fr_dp_spec(opts.matrix_file) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("axiomatic error: {e}");
            return 2;
        }
    };
    let scan_res = if let Some(repo) = opts.repo {
        let cfg = ScanConfig {
            level: opts.level.to_string(),
            languages: if opts.languages.is_empty() {
                None
            } else {
                Some(opts.languages.to_vec())
            },
            include_tests: opts.include_tests,
            exclude_patterns: opts.exclude.to_vec(),
            with_deslop: "off".to_string(),
            allowlist_path: None,
            use_cache: !opts.no_cache,
        };
        match run_full_scan(repo, &cfg) {
            Ok(r) => Some(r),
            Err(e) => {
                eprintln!("axiomatic error: {e}");
                return 2;
            }
        }
    } else {
        None
    };

    let verdict = verify_axiomatic_design(&spec, scan_res.as_ref());
    println!("{}", render_axiomatic_verdict_terminal(&verdict, opts.use_color));
    if let Some(json_path) = opts.json_out {
        match serde_json::to_string_pretty(&verdict) {
            Ok(mut txt) => {
                txt.push('\n');
                if let Err(e) = write_text_safe(json_path, &txt) {
                    eprintln!("axiomatic error: {e}");
                    return 2;
                }
            }
            Err(e) => {
                eprintln!("axiomatic error: {e}");
                return 2;
            }
        }
    }
    let target = verdict.effective.as_ref().unwrap_or(&verdict.conceptual);
    u8::from(opts.fail_on_coupled && !target.is_lower_triangular)
}

fn run_cli() -> u8 {
    let cli = Cli::parse();
    let is_tty = io::stdout().is_terminal();

    match cli.command {
        Commands::InitAgents { append } => cmd_init_agents(append.as_deref()),
        Commands::Diff {
            before,
            after,
            fail_on_regression,
            no_color,
        } => cmd_diff(&before, &after, fail_on_regression, is_tty && !no_color),
        Commands::Verify {
            matrix_file,
            repo,
            level,
            languages,
            include_tests,
            no_cache,
            exclude,
            json_out,
            fail_on_coupled,
            no_color,
        } => cmd_verify(&VerifyCmdOpts {
            matrix_file: &matrix_file,
            repo: repo.as_deref(),
            level: &level,
            languages: &languages,
            include_tests,
            no_cache,
            exclude: &exclude,
            json_out: json_out.as_deref(),
            fail_on_coupled,
            use_color: is_tty && !no_color,
        }),
        Commands::Skeleton { common, output } => {
            let result = match run_full_scan(&common.path, &common.to_config()) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("axiomatic error: {e}");
                    return 2;
                }
            };
            if let Err(e) = maybe_update_allowlist(common.update_allow.as_deref(), &result) {
                eprintln!("axiomatic error: {e}");
                return 2;
            }
            let skel = generate_fr_dp_skeleton(&result);
            let mut text = match serde_json::to_string_pretty(&skel) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("axiomatic error: {e}");
                    return 2;
                }
            };
            text.push('\n');
            if let Some(out_p) = output {
                if let Err(e) = write_text_safe(&out_p, &text) {
                    eprintln!("axiomatic error: {e}");
                    return 2;
                }
                let dp_len = skel.get("dps").and_then(|v| v.as_array()).map_or(0, Vec::len);
                println!("Wrote FR x DP skeleton ({dp_len} DPs) to {}", out_p.display());
            } else {
                println!("{text}");
            }
            0
        }
        Commands::Report {
            common,
            output,
            matrix,
        } => {
            let result = match run_full_scan(&common.path, &common.to_config()) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("axiomatic error: {e}");
                    return 2;
                }
            };
            if let Err(e) = maybe_update_allowlist(common.update_allow.as_deref(), &result) {
                eprintln!("axiomatic error: {e}");
                return 2;
            }
            let verdict = if let Some(mat_path) = matrix {
                let spec = match load_fr_dp_spec(&mat_path) {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("axiomatic error: {e}");
                        return 2;
                    }
                };
                Some(verify_axiomatic_design(&spec, Some(&result)))
            } else {
                None
            };
            let html = match render_html_dashboard(&result, verdict.as_ref()) {
                Ok(h) => h,
                Err(e) => {
                    eprintln!("axiomatic error: {e}");
                    return 2;
                }
            };
            if let Err(e) = write_text_safe(&output, &html) {
                eprintln!("axiomatic error: {e}");
                return 2;
            }
            let resolved = fs::canonicalize(&output).unwrap_or(output);
            println!(
                "Generated 4-Axis Axiomatic HTML dashboard -> {} [{} \u{00b7} {}/100 \u{00b7} {}]",
                resolved.display(),
                result.summary.grade,
                fmt_py_float(result.summary.health_score),
                result.summary.matrix_classification
            );
            0
        }
        Commands::Scan {
            common,
            no_matrix,
            no_matrices,
            json_out,
            html_out,
            fail_on_coupled,
            min_health,
        } => {
            let use_color = is_tty && !common.no_color;
            let result = match run_full_scan(&common.path, &common.to_config()) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("axiomatic error: {e}");
                    return 2;
                }
            };
            if let Err(e) = maybe_update_allowlist(common.update_allow.as_deref(), &result) {
                eprintln!("axiomatic error: {e}");
                return 2;
            }
            println!(
                "{}",
                render_scan_terminal(&result, use_color, !no_matrix, 12)
            );
            if let Some(json_p) = json_out {
                if let Err(e) = write_scan_json_file(&json_p, &result, !no_matrices) {
                    eprintln!("axiomatic error: {e}");
                    return 2;
                }
            }
            if let Some(html_p) = html_out {
                match render_html_dashboard(&result, None) {
                    Ok(html) => {
                        if let Err(e) = write_text_safe(&html_p, &html) {
                            eprintln!("axiomatic error: {e}");
                            return 2;
                        }
                    }
                    Err(e) => {
                        eprintln!("axiomatic error: {e}");
                        return 2;
                    }
                }
            }
            let failed = (fail_on_coupled && result.summary.matrix_classification == "COUPLED")
                || min_health.is_some_and(|min_h| result.summary.health_score < min_h);
            u8::from(failed)
        }
    }
}

fn main() -> ExitCode {
    ExitCode::from(run_cli())
}
