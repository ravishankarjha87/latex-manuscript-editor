use crate::lock::TexLockGuard;
use crate::project::{
    compiled_pdf_path, load_or_init_config, safe_resolve_project_path, save_project_config,
    EDITOR_CACHE_DIR, LAST_GOOD_PDF_NAME,
};
use latex_manuscript_shared::{
    BibBackend, CompileResult, Diagnostic, DiagnosticCategory, DiagnosticSeverity, PdfSyncTarget,
    TexEngine,
};
use regex::Regex;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use thiserror::Error;

const COMPILE_TIMEOUT: Duration = Duration::from_secs(180);
const BWRAP_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CAPTURE_BYTES: usize = 4 * 1024 * 1024;
const MAX_RETURNED_LOG_BYTES: usize = 256 * 1024;

static BWRAP_AVAILABLE_CACHE: OnceLock<bool> = OnceLock::new();

#[derive(Debug, Error)]
pub enum CompilerError {
    #[error("Project error: {0}")]
    Project(#[from] crate::project::ProjectError),
    #[error("Lock error: {0}")]
    Lock(#[from] crate::lock::LockError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

fn append_bwrap_system_binds(cmd: &mut Command, extra_ro_dirs: &[&Path]) {
    cmd.args(["--ro-bind", "/usr", "/usr"]);

    // Mirror the host's /bin, /sbin, /lib, /lib64 layout (symlink vs directory) so
    // shebangs like `#!/usr/bin/env perl` and `/bin/sh` work across Arch, Debian, and Fedora.
    for top in ["/bin", "/sbin", "/lib", "/lib64"] {
        let p = Path::new(top);
        if let Ok(meta) = fs::symlink_metadata(p) {
            if meta.file_type().is_symlink() {
                if let Ok(target) = fs::read_link(p) {
                    cmd.arg("--symlink");
                    cmd.arg(target);
                    cmd.arg(top);
                }
            } else if meta.is_dir() {
                cmd.args(["--ro-bind", top, top]);
            }
        }
    }

    for ro_path in [
        "/etc/ld.so.cache",
        "/etc/fonts",
        "/etc/texmf",
        "/etc/localtime",
        "/etc/alternatives",
        "/var/lib/texmf",
        "/var/cache/fontconfig",
    ] {
        if Path::new(ro_path).exists() {
            cmd.args(["--ro-bind", ro_path, ro_path]);
        }
    }

    for extra in extra_ro_dirs {
        if extra.exists() && !extra.starts_with("/usr") {
            cmd.arg("--ro-bind");
            cmd.arg(extra);
            cmd.arg(extra);
        }
    }

    cmd.args(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]);
}

/// Checks whether Bubblewrap (`bwrap`) is installed, permitted to create namespaces,
/// and able to execute `/bin/sh` and `perl` (required by `latexmk`).
pub fn probe_bwrap_available() -> bool {
    *BWRAP_AVAILABLE_CACHE.get_or_init(|| {
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
        #[cfg(target_os = "linux")]
        {
            let mut cmd = Command::new("bwrap");
            cmd.arg("--unshare-net");
            append_bwrap_system_binds(&mut cmd, &[]);
            cmd.args(["/bin/sh", "-c", "command -v perl >/dev/null"]);
            match crate::run_command_managed(cmd, BWRAP_PROBE_TIMEOUT, 4096) {
                Ok(out) => out.status.is_some_and(|s| s.success()),
                Err(_) => false,
            }
        }
    })
}

fn find_executable(bin_dir: Option<&Path>, name: &str) -> Option<PathBuf> {
    crate::find_binary_in_path(bin_dir, name)
}

/// Compiles the project's configured main `.tex` file using `latexmk` under
/// network/filesystem isolation and without shell escape.
pub fn compile_project(
    project_dir: &Path,
    tex_bin_dir: Option<&Path>,
    app_managed_tex_root: Option<&Path>,
    lock_path: &Path,
) -> Result<CompileResult, CompilerError> {
    let started = Instant::now();
    let _lock = TexLockGuard::acquire_build(lock_path)?;

    let mut cfg = load_or_init_config(project_dir)?;
    let main_path = safe_resolve_project_path(project_dir, &cfg.main_file)?;
    if !main_path.is_file() {
        return Ok(CompileResult {
            success: false,
            engine: cfg.engine,
            bib_backend: cfg.bib_backend,
            isolation_mode: "pre-check".to_string(),
            shell_escape_enabled: false,
            pdf_updated: false,
            has_pdf: compiled_pdf_path(project_dir, &cfg).is_some(),
            diagnostics: vec![Diagnostic {
                file: Some(cfg.main_file.clone()),
                line: None,
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::General,
                message: format!("Main TeX file '{}' does not exist.", cfg.main_file),
                hint: Some("Select an existing .tex file as Main in the project tree.".to_string()),
            }],
            raw_log: format!("Error: Main TeX file '{}' not found.", cfg.main_file),
            duration_ms: started.elapsed().as_millis() as u64,
        });
    }

    // Verify required tools exist before invoking latexmk
    let latexmk_bin = find_executable(tex_bin_dir, "latexmk");
    let engine_bin = find_executable(tex_bin_dir, cfg.engine.as_str());
    let bib_bin = find_executable(tex_bin_dir, cfg.bib_backend.as_str());

    let mut pre_diagnostics = Vec::new();
    if latexmk_bin.is_none() {
        pre_diagnostics.push(Diagnostic {
            file: None,
            line: None,
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::ExternalToolRequired,
            message: "Required build tool 'latexmk' was not found.".to_string(),
            hint: Some("Install TeX Live (latexmk) or configure your TeX Live path in Settings.".to_string()),
        });
    }
    if engine_bin.is_none() {
        pre_diagnostics.push(Diagnostic {
            file: None,
            line: None,
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::ExternalToolRequired,
            message: format!("Selected TeX engine '{}' was not found.", cfg.engine.as_str()),
            hint: Some(format!("Install '{}' via TeX Live or switch engine.", cfg.engine.display_name())),
        });
    }
    if bib_bin.is_none() {
        pre_diagnostics.push(Diagnostic {
            file: None,
            line: None,
            severity: DiagnosticSeverity::Warning,
            category: DiagnosticCategory::ExternalToolRequired,
            message: format!(
                "Selected bibliography tool '{}' was not found; citations may remain unresolved.",
                cfg.bib_backend.as_str()
            ),
            hint: Some(format!("Install '{}' or switch bibliography backend.", cfg.bib_backend.as_str())),
        });
    }

    if latexmk_bin.is_none() || engine_bin.is_none() {
        return Ok(CompileResult {
            success: false,
            engine: cfg.engine,
            bib_backend: cfg.bib_backend,
            isolation_mode: "pre-check".to_string(),
            shell_escape_enabled: false,
            pdf_updated: false,
            has_pdf: compiled_pdf_path(project_dir, &cfg).is_some(),
            diagnostics: pre_diagnostics,
            raw_log: "Compilation aborted: required TeX Live executables are missing.".to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
        });
    }

    let canon_project = crate::strip_windows_verbatim_prefix(&fs::canonicalize(project_dir)?);

    // Prepare isolated texmf.cnf & cache dir
    let cache_dir = canon_project.join(EDITOR_CACHE_DIR);
    fs::create_dir_all(&cache_dir)?;
    let texmf_cnf_dir = cache_dir.join("texmf-cnf");
    fs::create_dir_all(&texmf_cnf_dir)?;
    let texmf_cnf = texmf_cnf_dir.join("texmf.cnf");
    fs::write(
        &texmf_cnf,
        "openout_any = p\nopenin_any = p\nshell_escape = f\nshell_escape_commands =\n",
    )?;

    let isolated_home = cache_dir.join("tex-home");
    fs::create_dir_all(&isolated_home)?;

    let main_rel_path = Path::new(&cfg.main_file);
    let main_pdf_rel = main_rel_path.with_extension("pdf");
    let main_pdf_abs = canon_project.join(&main_pdf_rel);
    let last_good_abs = cache_dir.join(LAST_GOOD_PDF_NAME);

    // Ensure any pre-existing good PDF is preserved before building
    if main_pdf_abs.is_file() && !last_good_abs.exists() {
        let _ = fs::copy(&main_pdf_abs, &last_good_abs);
    }

    let engine_cmd = format!(
        "{} -interaction=nonstopmode -halt-on-error -file-line-error -synctex=1 -no-shell-escape %O %S",
        cfg.engine.as_str()
    );

    let mut latexmk_args: Vec<String> = Vec::new();
    match cfg.engine {
        TexEngine::PdfLaTeX => {
            latexmk_args.push("-pdf".to_string());
            latexmk_args.push(format!("-pdflatex={engine_cmd}"));
        }
        TexEngine::XeLaTeX => {
            latexmk_args.push("-xelatex".to_string());
            latexmk_args.push(format!("-xelatex={engine_cmd}"));
        }
        TexEngine::LuaLaTeX => {
            latexmk_args.push("-lualatex".to_string());
            latexmk_args.push(format!("-lualatex={engine_cmd}"));
        }
    }

    // Configure bibliography tool explicitly
    latexmk_args.push("-bibtex".to_string());
    match cfg.bib_backend {
        BibBackend::Biber => {
            latexmk_args.push("-e".to_string());
            latexmk_args.push("$biber='biber --validate-datamodel %O %S';".to_string());
        }
        BibBackend::BibTeX => {
            latexmk_args.push("-e".to_string());
            latexmk_args.push("$bibtex='bibtex %O %S';".to_string());
        }
    }
    latexmk_args.push("-f-".to_string());
    latexmk_args.push(cfg.main_file.clone());

    let mut effective_path_parts: Vec<PathBuf> = Vec::new();
    if let Some(dir) = tex_bin_dir {
        if !dir.as_os_str().is_empty() {
            effective_path_parts.push(dir.to_path_buf());
        }
    }
    #[cfg(windows)]
    {
        if let Some(host_path) = env::var_os("PATH") {
            effective_path_parts.extend(env::split_paths(&host_path));
        }
    }
    #[cfg(not(windows))]
    {
        effective_path_parts.push(PathBuf::from("/usr/local/bin"));
        effective_path_parts.push(PathBuf::from("/usr/bin"));
        effective_path_parts.push(PathBuf::from("/bin"));
        if Path::new("/usr/bin/vendor_perl").exists() {
            effective_path_parts.push(PathBuf::from("/usr/bin/vendor_perl"));
        }
    }
    let effective_path = env::join_paths(effective_path_parts)
        .unwrap_or_else(|_| std::ffi::OsString::from("/usr/bin:/bin"));

    let kpathsea_sep = if cfg!(windows) { ';' } else { ':' };
    let texmfcnf_val = format!("{}{}", texmf_cnf_dir.display(), kpathsea_sep);
    let use_bwrap = probe_bwrap_available();
    let isolation_mode = if use_bwrap {
        "bubblewrap (network disabled, filesystem restricted to project + TeX distribution, no-shell-escape)"
            .to_string()
    } else {
        "TeX-restricted (openin_any=p, openout_any=p, no-shell-escape, network env stripped)"
            .to_string()
    };

    let mut cmd = if use_bwrap {
        let mut c = Command::new("bwrap");
        c.args(["--unshare-net", "--die-with-parent"]);
        let mut extra_ro: Vec<&Path> = Vec::new();
        if let Some(tl_root) = app_managed_tex_root {
            extra_ro.push(tl_root);
        }
        if tex_bin_dir.is_some_and(|d| d.starts_with("/opt")) && Path::new("/opt").exists() {
            extra_ro.push(Path::new("/opt"));
        }
        append_bwrap_system_binds(&mut c, &extra_ro);
        c.arg("--bind");
        c.arg(&canon_project);
        c.arg(&canon_project);
        c.arg("--chdir");
        c.arg(&canon_project);
        c.arg(latexmk_bin.as_ref().unwrap());
        c.args(&latexmk_args);
        c
    } else {
        let mut c = Command::new(latexmk_bin.as_ref().unwrap());
        c.current_dir(&canon_project);
        c.args(&latexmk_args);
        c
    };

    // Strip proxy/network variables and apply restricted TeX environment
    for var in [
        "http_proxy",
        "https_proxy",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "all_proxy",
        "FTP_PROXY",
        "ftp_proxy",
    ] {
        cmd.env_remove(var);
    }
    cmd.env("PATH", &effective_path);
    cmd.env("TEXMFCNF", &texmfcnf_val);
    cmd.env("HOME", &isolated_home);
    cmd.env("USERPROFILE", &isolated_home);
    cmd.env(
        "TEXINPUTS",
        format!("{canon_str}//{kpathsea_sep}", canon_str = canon_project.display()),
    );
    cmd.env(
        "BIBINPUTS",
        format!("{canon_str}//{kpathsea_sep}", canon_str = canon_project.display()),
    );
    cmd.env(
        "BSTINPUTS",
        format!("{canon_str}//{kpathsea_sep}", canon_str = canon_project.display()),
    );
    cmd.env("NO_NETWORK", "1");
    crate::configure_background_command(&mut cmd);

    let output = crate::run_command_managed(cmd, COMPILE_TIMEOUT, MAX_CAPTURE_BYTES)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    // Also include the main .log / .blg file content if available for rich diagnostics
    let tex_log_path = canon_project.join(main_rel_path.with_extension("log"));
    let tex_log_text = read_text_capped(&tex_log_path, MAX_CAPTURE_BYTES);
    let blg_path = canon_project.join(main_rel_path.with_extension("blg"));
    let blg_text = read_text_capped(&blg_path, 512 * 1024);

    let combined_log = format!(
        "=== Isolation: {isolation_mode} ===\n\n{stdout}\n{stderr}\n--- TeX Log ---\n{tex_log_text}\n{blg_text}"
    );

    let exit_ok = output.status.is_some_and(|s| s.success()) && !output.timed_out && !output.aborted_for_shutdown;
    let success = exit_ok && main_pdf_abs.is_file();
    let mut pdf_updated = false;
    if success {
        fs::copy(&main_pdf_abs, &last_good_abs)?;
        cfg.last_good_pdf_rel = Some(main_pdf_rel.to_string_lossy().replace('\\', "/"));
        save_project_config(project_dir, &cfg)?;
        pdf_updated = true;
    }

    let mut diagnostics = pre_diagnostics;
    if output.timed_out {
        diagnostics.push(Diagnostic {
            file: Some(cfg.main_file.clone()),
            line: None,
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::General,
            message: format!(
                "Compilation timed out after {} seconds and was terminated.",
                COMPILE_TIMEOUT.as_secs()
            ),
            hint: Some(
                "Check for infinite TeX macro loops or unresponsive packages, then recompile."
                    .to_string(),
            ),
        });
    }
    diagnostics.extend(parse_compile_log(&combined_log, &canon_project));
    if !success && diagnostics.is_empty() {
        diagnostics.extend(fallback_failure_diagnostics(
            &stdout,
            &stderr,
            output.status.and_then(|s| s.code()),
            &isolation_mode,
        ));
    }

    let has_pdf = last_good_abs.is_file() || main_pdf_abs.is_file();

    Ok(CompileResult {
        success,
        engine: cfg.engine,
        bib_backend: cfg.bib_backend,
        isolation_mode,
        shell_escape_enabled: false,
        pdf_updated,
        has_pdf,
        diagnostics,
        raw_log: truncate_log_tail(&combined_log, MAX_RETURNED_LOG_BYTES),
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

fn read_text_capped(path: &Path, max_bytes: usize) -> String {
    let Ok(bytes) = fs::read(path) else {
        return String::new();
    };
    if bytes.len() <= max_bytes {
        return String::from_utf8_lossy(&bytes).into_owned();
    }
    let slice = &bytes[bytes.len() - max_bytes..];
    format!(
        "[... earlier log truncated ({} bytes omitted) ...]\n{}",
        bytes.len() - max_bytes,
        String::from_utf8_lossy(slice)
    )
}

fn truncate_log_tail(log: &str, max_bytes: usize) -> String {
    if log.len() <= max_bytes {
        return log.to_string();
    }
    let mut start = log.len() - max_bytes;
    while start < log.len() && !log.is_char_boundary(start) {
        start += 1;
    }
    format!(
        "[... earlier compiler output truncated ({start} bytes omitted) ...]\n{}",
        &log[start..]
    )
}

/// Parses TeX, latexmk, and Biber/BibTeX output into clickable diagnostics,
/// highlighting missing packages, missing fonts, and required external helper tools.
pub fn parse_compile_log(log: &str, project_root: &Path) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let mut seen = HashSet::new();

    let file_line_re =
        Regex::new(r"^\.?/?([^\s:]+\.(?:tex|sty|cls|bib|ltx)):(\d+):\s*(.+)$").unwrap();
    let missing_pkg_re = Regex::new(r"File `([^']+)' not found").unwrap();
    let missing_font_re =
        Regex::new(r#"(?:The font "([^"]+)" cannot be found|Font [^=]+=\s*([^\s]+)\s+not loadable)"#)
            .unwrap();
    let line_num_re = Regex::new(r"^l\.(\d+)\s*(.*)$").unwrap();

    let lines: Vec<&str> = log.lines().collect();
    let mut last_file: Option<String> = None;

    for (idx, raw_line) in lines.iter().enumerate() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with("=== Isolation:")
            || line.starts_with("Running '")
            || line.starts_with("Latexmk:")
            || line.starts_with("Rule '")
            || line.starts_with("Rc files read:")
        {
            continue;
        }

        // Track open .tex files from TeX's `(./sections/foo.tex` output
        if let Some(pos) = line.rfind("(./") {
            let tail = &line[pos + 3..];
            let end = tail
                .find(|c: char| c.is_whitespace() || c == ')')
                .unwrap_or(tail.len());
            let candidate = &tail[..end];
            if candidate.ends_with(".tex")
                || candidate.ends_with(".cls")
                || candidate.ends_with(".sty")
            {
                last_file = Some(normalize_rel_file(candidate, project_root));
            }
        }

        // 1. Missing package
        if let Some(cap) = missing_pkg_re.captures(line) {
            let pkg_file = cap[1].to_string();
            let line_num = find_nearby_line_number(&lines, idx, &line_num_re);
            push_unique(
                &mut diagnostics,
                &mut seen,
                Diagnostic {
                    file: last_file.clone(),
                    line: line_num,
                    severity: DiagnosticSeverity::Error,
                    category: DiagnosticCategory::MissingPackage,
                    message: format!("Missing LaTeX package or file: '{pkg_file}'"),
                    hint: Some(format!(
                        "Install the TeX Live package providing '{pkg_file}' (or add it locally to your project folder)."
                    )),
                },
            );
            continue;
        }

        // 2. Missing font
        if let Some(cap) = missing_font_re.captures(line) {
            let font_name = cap
                .get(1)
                .or_else(|| cap.get(2))
                .map(|m| m.as_str())
                .unwrap_or("unknown");
            let line_num = find_nearby_line_number(&lines, idx, &line_num_re);
            push_unique(
                &mut diagnostics,
                &mut seen,
                Diagnostic {
                    file: last_file.clone(),
                    line: line_num,
                    severity: DiagnosticSeverity::Error,
                    category: DiagnosticCategory::MissingFont,
                    message: format!("Missing font '{font_name}'"),
                    hint: Some(
                        "Install the system/TeX font or switch between pdfLaTeX and XeLaTeX/LuaLaTeX for fontspec fonts."
                            .to_string(),
                    ),
                },
            );
            continue;
        }

        // 3. External helper tool / shell-escape dependency (only on real TeX error/warning lines,
        // never on normal command lines like `-no-shell-escape`)
        let is_shell_escape_error = (line.contains("shell-escape") || line.contains("shell escape"))
            && !line.contains("-no-shell-escape")
            && (line.contains("Error")
                || line.starts_with('!')
                || line.contains("disabled")
                || line.contains("must invoke")
                || line.contains("flag"));
        let is_helper_error = (line.contains("pygmentize")
            || line.contains("Inkscape")
            || line.contains("inkscape")
            || line.contains("gnuplot")
            || line.contains("asymptote"))
            && (line.contains("Error")
                || line.starts_with('!')
                || line.contains("not found")
                || line.contains("You must have")
                || line.contains("must invoke"));
        if is_shell_escape_error || is_helper_error {
            let mut helpers = Vec::new();
            if line.contains("minted") || line.contains("pygmentize") {
                helpers.push("pygmentize (Python Pygments)");
            }
            if line.contains("svg") || line.contains("Inkscape") || line.contains("inkscape") {
                helpers.push("inkscape");
            }
            if line.contains("gnuplot") {
                helpers.push("gnuplot");
            }
            if line.contains("asy") || line.contains("asymptote") {
                helpers.push("asy (Asymptote)");
            }
            let helper_desc = if helpers.is_empty() {
                "an external helper command (blocked because shell escape is disabled by default)"
                    .to_string()
            } else {
                format!(
                    "external helper: {} (blocked because shell escape is disabled by default)",
                    helpers.join(", ")
                )
            };
            push_unique(
                &mut diagnostics,
                &mut seen,
                Diagnostic {
                    file: last_file.clone(),
                    line: find_nearby_line_number(&lines, idx, &line_num_re),
                    severity: DiagnosticSeverity::Error,
                    category: DiagnosticCategory::ExternalToolRequired,
                    message: format!("External dependency required: {line}"),
                    hint: Some(format!("Detected {helper_desc}.")),
                },
            );
            continue;
        }

        // 4. -file-line-error standard format
        if let Some(cap) = file_line_re.captures(line) {
            let file = normalize_rel_file(&cap[1], project_root);
            let ln = cap[2].parse::<u32>().ok();
            let msg = cap[3].trim().to_string();
            last_file = Some(file.clone());
            push_unique(
                &mut diagnostics,
                &mut seen,
                Diagnostic {
                    file: Some(file),
                    line: ln,
                    severity: DiagnosticSeverity::Error,
                    category: DiagnosticCategory::Syntax,
                    message: msg,
                    hint: None,
                },
            );
            continue;
        }

        // 5. Generic TeX error line `! ...`
        if let Some(rest) = line.strip_prefix("! ") {
            let line_num = find_nearby_line_number(&lines, idx, &line_num_re);
            push_unique(
                &mut diagnostics,
                &mut seen,
                Diagnostic {
                    file: last_file.clone(),
                    line: line_num,
                    severity: DiagnosticSeverity::Error,
                    category: DiagnosticCategory::Syntax,
                    message: rest.to_string(),
                    hint: None,
                },
            );
            continue;
        }

        // 6. Biber / BibTeX diagnostics
        if line.starts_with("ERROR -") || line.starts_with("WARN -") {
            let severity = if line.starts_with("ERROR -") {
                DiagnosticSeverity::Error
            } else {
                DiagnosticSeverity::Warning
            };
            push_unique(
                &mut diagnostics,
                &mut seen,
                Diagnostic {
                    file: None,
                    line: None,
                    severity,
                    category: DiagnosticCategory::Bibliography,
                    message: line.to_string(),
                    hint: None,
                },
            );
        }
    }

    diagnostics
}

fn fallback_failure_diagnostics(
    stdout: &str,
    stderr: &str,
    exit_code: Option<i32>,
    isolation_mode: &str,
) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for line in stderr.lines().chain(stdout.lines()) {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("=== Isolation:")
            || trimmed.starts_with("Rc files read:")
            || trimmed.starts_with("Latexmk: This is Latexmk")
            || trimmed.starts_with("Latexmk: applying rule")
            || trimmed.starts_with("Rule '")
            || trimmed.starts_with("------------")
        {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        let looks_like_error = lower.contains("error")
            || lower.contains("fail")
            || lower.contains("fatal")
            || lower.contains("cannot")
            || lower.contains("can't")
            || lower.contains("not found")
            || lower.contains("no such file")
            || lower.contains("permission denied")
            || lower.starts_with("bwrap:")
            || lower.starts_with("sh:")
            || lower.starts_with("latexmk:");
        if looks_like_error {
            push_unique(
                &mut out,
                &mut seen,
                Diagnostic {
                    file: None,
                    line: None,
                    severity: DiagnosticSeverity::Error,
                    category: DiagnosticCategory::Syntax,
                    message: trimmed.to_string(),
                    hint: Some("Open the Raw Log tab for full process output.".to_string()),
                },
            );
            if out.len() >= 5 {
                break;
            }
        }
    }

    if out.is_empty() {
        out.push(Diagnostic {
            file: None,
            line: None,
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Syntax,
            message: format!(
                "Compilation exited with status {} under {isolation_mode} without emitting TeX log diagnostics.",
                exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "signal".to_string())
            ),
            hint: Some("Inspect the Raw Log tab to see raw stdout/stderr from latexmk.".to_string()),
        });
    }

    out
}

fn find_nearby_line_number(lines: &[&str], start: usize, re: &Regex) -> Option<u32> {
    let end = (start + 8).min(lines.len());
    for l in &lines[start..end] {
        if let Some(cap) = re.captures(l.trim()) {
            if let Ok(n) = cap[1].parse::<u32>() {
                return Some(n);
            }
        }
    }
    None
}

fn normalize_rel_file(raw: &str, project_root: &Path) -> String {
    let trimmed = raw.trim_start_matches("./");
    let p = Path::new(trimmed);
    if p.is_absolute() {
        if let Ok(rel) = p.strip_prefix(project_root) {
            return rel.to_string_lossy().replace('\\', "/");
        }
    }
    trimmed.replace('\\', "/")
}

fn push_unique(
    list: &mut Vec<Diagnostic>,
    seen: &mut HashSet<String>,
    diag: Diagnostic,
) {
    let key = format!(
        "{:?}:{:?}:{:?}:{}",
        diag.file, diag.line, diag.category, diag.message
    );
    if seen.insert(key) {
        list.push(diag);
    }
}

fn normalize_text_for_sync_match(raw: &str) -> String {
    // Strip LaTeX line comments (unescaped %), braces, common commands, and extra whitespace
    let mut no_comment = String::with_capacity(raw.len());
    let mut prev_bs = false;
    for ch in raw.chars() {
        if ch == '%' && !prev_bs {
            break;
        }
        prev_bs = ch == '\\' && !prev_bs;
        no_comment.push(ch);
    }

    let mut cleaned = String::with_capacity(no_comment.len());
    let mut chars = no_comment.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            // Skip command name like \textbf, \emph, \cite, etc. (keep brace contents)
            let mut cmd_name = String::new();
            while let Some(&nc) = chars.peek() {
                if nc.is_ascii_alphabetic() {
                    cmd_name.push(nc);
                    chars.next();
                } else {
                    break;
                }
            }
            if cmd_name.is_empty() {
                // Escaped punctuation (e.g. \%, \&, \_)
                if let Some(esc) = chars.next() {
                    cleaned.push(esc);
                }
            } else {
                cleaned.push(' ');
            }
        } else if matches!(c, '{' | '}' | '$' | '~' | '[' | ']' | '&') {
            cleaned.push(' ');
        } else if c.is_alphanumeric() || c == '-' || c == '\'' || c == '.' || c == ',' {
            for lc in c.to_lowercase() {
                cleaned.push(lc);
            }
        } else {
            cleaned.push(' ');
        }
    }
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn resolve_synctex_input_rel(raw_input: &str, canon_project: &Path) -> Option<String> {
    let trimmed = raw_input.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return None;
    }
    let p = Path::new(&trimmed);
    let rel = if p.is_absolute() {
        let stripped = crate::strip_windows_verbatim_prefix(p);
        let canon_inp = fs::canonicalize(&stripped).unwrap_or(stripped);
        canon_inp
            .strip_prefix(canon_project)
            .ok()?
            .to_string_lossy()
            .replace('\\', "/")
    } else {
        trimmed.trim_start_matches("./").to_string()
    };
    if let Ok(resolved) = safe_resolve_project_path(canon_project, &rel) {
        if resolved.is_file() {
            return Some(rel);
        }
    }
    None
}

fn score_line_against_query(norm_line: &str, norm_query: &str, query_words: &[&str]) -> usize {
    if norm_line.is_empty() || norm_query.is_empty() {
        return 0;
    }
    if norm_query.len() >= 4 && norm_line.contains(norm_query) {
        return 10_000 + norm_query.len();
    }
    if query_words.is_empty() {
        return 0;
    }
    let line_words: HashSet<&str> = norm_line.split_whitespace().collect();
    let matched = query_words
        .iter()
        .filter(|w| w.len() >= 2 && line_words.contains(**w))
        .count();
    if matched == 0 {
        return 0;
    }
    if query_words.len() == 1 {
        let w = query_words[0];
        if w.len() >= 4 && line_words.contains(w) {
            return 500 + w.len();
        }
        return 0;
    }
    let coverage = (matched * 1000) / query_words.len();
    if matched >= 2 || coverage >= 500 {
        coverage + matched * 50
    } else {
        0
    }
}

fn refine_line_in_file(
    file_path: &Path,
    synctex_line: u32,
    selected_text: &str,
) -> Option<u32> {
    let norm_query = normalize_text_for_sync_match(selected_text);
    if norm_query.len() < 3 {
        return None;
    }
    let content = fs::read_to_string(file_path).ok()?;
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return None;
    }
    let query_words: Vec<&str> = norm_query.split_whitespace().collect();
    let idx0 = (synctex_line as usize).saturating_sub(1);
    let lo = idx0.saturating_sub(10);
    let hi = (idx0 + 11).min(lines.len());

    let mut best: Option<(usize, u32)> = None;
    for i in lo..hi {
        let norm_line = normalize_text_for_sync_match(lines[i]);
        let score = score_line_against_query(&norm_line, &norm_query, &query_words);
        if score > 0 {
            let dist = idx0.abs_diff(i);
            let adj_score = score.saturating_sub(dist * 5);
            if best.is_none_or(|(bs, _)| adj_score > bs) {
                best = Some((adj_score, (i + 1) as u32));
            }
        }
    }
    best.map(|(_, ln)| ln)
}

fn search_project_tex_for_text(
    canon_project: &Path,
    main_file: &str,
    selected_text: &str,
) -> Option<PdfSyncTarget> {
    let norm_query = normalize_text_for_sync_match(selected_text);
    if norm_query.len() < 2 {
        return None;
    }
    let query_words: Vec<&str> = norm_query.split_whitespace().collect();
    let entries = crate::project::list_project_files(canon_project).ok()?;
    let mut tex_paths: Vec<String> = entries
        .into_iter()
        .filter(|e| !e.is_dir && matches!(e.kind, latex_manuscript_shared::FileKind::Tex))
        .map(|e| e.path)
        .collect();
    tex_paths.sort_by_key(|p| if p == main_file { 0 } else { 1 });

    let mut best: Option<(usize, String, u32)> = None;
    for rel in tex_paths {
        let Ok(abs) = safe_resolve_project_path(canon_project, &rel) else {
            continue;
        };
        let Ok(content) = fs::read_to_string(&abs) else {
            continue;
        };
        let lines: Vec<&str> = content.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            let norm_line = normalize_text_for_sync_match(line);
            if norm_line.is_empty() {
                continue;
            }
            let score = score_line_against_query(&norm_line, &norm_query, &query_words);
            if score > 0 && best.as_ref().is_none_or(|(bs, _, _)| score > *bs) {
                best = Some((score, rel.clone(), (i + 1) as u32));
            }
            if i + 1 < lines.len() {
                let norm_next = normalize_text_for_sync_match(lines[i + 1]);
                if !norm_next.is_empty() {
                    let joined = format!("{norm_line} {norm_next}");
                    let pair_score =
                        score_line_against_query(&joined, &norm_query, &query_words)
                            .saturating_sub(1);
                    if pair_score > 0 && best.as_ref().is_none_or(|(bs, _, _)| pair_score > *bs) {
                        best = Some((pair_score, rel.clone(), (i + 1) as u32));
                    }
                }
            }
        }
    }

    best.map(|(_, file, line)| PdfSyncTarget {
        file,
        line,
        column: None,
        matched_text: Some(selected_text.trim().to_string()),
        method: "text-search".to_string(),
    })
}

/// Resolves a PDF page coordinate and/or selected PDF text back to the corresponding
/// `.tex` file and 1-based line number using SyncTeX first, with a source text-search fallback.
pub fn resolve_pdf_to_latex_source(
    project_dir: &Path,
    tex_bin_dir: Option<&Path>,
    page: u32,
    pdf_x_pt: f64,
    pdf_y_pt: f64,
    selected_text: &str,
) -> Result<Option<PdfSyncTarget>, CompilerError> {
    let canon_project = crate::strip_windows_verbatim_prefix(&fs::canonicalize(project_dir)?);
    let cfg = load_or_init_config(&canon_project)?;
    let main_pdf_rel = Path::new(&cfg.main_file).with_extension("pdf");
    let main_pdf_abs = canon_project.join(&main_pdf_rel);

    if page >= 1 && main_pdf_abs.is_file() {
        if let Some(synctex_bin) = find_executable(tex_bin_dir, "synctex") {
            let mut cmd = Command::new(synctex_bin);
            cmd.current_dir(&canon_project);
            cmd.args([
                "edit",
                "-o",
                &format!("{page}:{pdf_x_pt:.2}:{pdf_y_pt:.2}:{}", main_pdf_abs.display()),
            ]);
            crate::configure_background_command(&mut cmd);

            if let Ok(out) = crate::run_command_managed(cmd, Duration::from_secs(3), 64 * 1024) {
                if out.status.is_some_and(|s| s.success()) {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    let mut input_file: Option<String> = None;
                    let mut line_num: Option<u32> = None;
                    let mut col_num: Option<u32> = None;
                    for raw in stdout.lines() {
                        let line = raw.trim();
                        if let Some(val) = line.strip_prefix("Input:") {
                            input_file = resolve_synctex_input_rel(val, &canon_project);
                        } else if let Some(val) = line.strip_prefix("Line:") {
                            if let Ok(ln) = val.trim().parse::<u32>() {
                                if ln > 0 {
                                    line_num = Some(ln);
                                }
                            }
                        } else if let Some(val) = line.strip_prefix("Column:") {
                            if let Ok(c) = val.trim().parse::<i32>() {
                                if c > 0 {
                                    col_num = Some(c as u32);
                                }
                            }
                        }
                    }

                    if let (Some(rel), Some(ln)) = (input_file, line_num) {
                        let trimmed_sel = selected_text.trim();
                        if trimmed_sel.len() >= 4 {
                            let refined_local = safe_resolve_project_path(&canon_project, &rel)
                                .ok()
                                .and_then(|abs| refine_line_in_file(&abs, ln, trimmed_sel));
                            if let Some(matched_ln) = refined_local {
                                return Ok(Some(PdfSyncTarget {
                                    file: rel,
                                    line: matched_ln,
                                    column: col_num,
                                    matched_text: Some(trimmed_sel.to_string()),
                                    method: "synctex".to_string(),
                                }));
                            }
                            if let Some(text_hit) = search_project_tex_for_text(
                                &canon_project,
                                &cfg.main_file,
                                trimmed_sel,
                            ) {
                                return Ok(Some(text_hit));
                            }
                        }

                        return Ok(Some(PdfSyncTarget {
                            file: rel,
                            line: ln,
                            column: col_num,
                            matched_text: if trimmed_sel.is_empty() {
                                None
                            } else {
                                Some(trimmed_sel.to_string())
                            },
                            method: "synctex".to_string(),
                        }));
                    }
                }
            }
        }
    }

    Ok(search_project_tex_for_text(
        &canon_project,
        &cfg.main_file,
        selected_text,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::create_project_from_template;
    use tempfile::tempdir;

    #[test]
    fn parses_missing_package_font_and_external_helper_diagnostics() {
        let log = r#"
(./sections/methods.tex
! LaTeX Error: File `nonexistentpkg.sty' not found.
l.14 \usepackage{nonexistentpkg}
./main.tex:22: Package minted Error: You must invoke LaTeX with the -shell-escape flag (needs pygmentize).
! Package fontspec Error: The font "Missing Academic Serif" cannot be found.
l.8 \setmainfont{Missing Academic Serif}
"#;
        let diags = parse_compile_log(log, Path::new("/tmp/proj"));
        assert!(diags
            .iter()
            .any(|d| d.category == DiagnosticCategory::MissingPackage
                && d.file.as_deref() == Some("sections/methods.tex")
                && d.line == Some(14)));
        assert!(diags
            .iter()
            .any(|d| d.category == DiagnosticCategory::ExternalToolRequired
                && d.hint.as_deref().unwrap_or("").contains("pygmentize")));
        assert!(diags
            .iter()
            .any(|d| d.category == DiagnosticCategory::MissingFont));

        // Clean latexmk + lualatex output containing -no-shell-escape must produce ZERO errors
        let clean_lualatex_log = "=== Isolation: TeX-restricted (openin_any=p, openout_any=p, no-shell-escape) ===\n\
Latexmk: applying rule 'lualatex'...\n\
Running 'lualatex -interaction=nonstopmode -halt-on-error -file-line-error -no-shell-escape -recorder \"main.tex\"'\n\
 restricted system commands enabled.\n";
        let clean_diags = parse_compile_log(clean_lualatex_log, Path::new("/tmp/proj"));
        assert!(
            clean_diags.is_empty(),
            "Expected no diagnostics on clean lualatex run, got: {clean_diags:?}"
        );
    }

    #[test]
    fn real_latexmk_compiles_multi_file_template_and_preserves_pdf_on_failure() {
        let proj = tempdir().unwrap();
        let lock_dir = tempdir().unwrap();
        let lock_path = lock_dir.path().join("texlive.lock");

        create_project_from_template(proj.path(), "Verification Manuscript").unwrap();

        let res = compile_project(proj.path(), None, None, &lock_path).unwrap();
        assert!(
            res.success,
            "Expected template to compile cleanly with real latexmk/pdflatex/biber. Log:\n{}",
            res.raw_log
        );
        assert!(res.pdf_updated);
        assert!(res.has_pdf);
        assert!(!res.shell_escape_enabled);

        // Now introduce a syntax error and verify last good PDF remains available
        let intro_path = proj.path().join("sections/introduction.tex");
        let original = fs::read_to_string(&intro_path).unwrap();
        fs::write(&intro_path, format!("{original}\n\\undefinedcommandhere\n")).unwrap();

        let fail_res = compile_project(proj.path(), None, None, &lock_path).unwrap();
        assert!(!fail_res.success);
        assert!(!fail_res.pdf_updated);
        assert!(fail_res.has_pdf, "Last good PDF should remain available after failed build");
        assert!(!fail_res.diagnostics.is_empty());
    }

    #[test]
    fn fallback_failure_diagnostics_surfaces_bwrap_and_stderr_failures() {
        let diags = fallback_failure_diagnostics(
            "",
            "bwrap: execvp latexmk: No such file or directory\n",
            Some(1),
            "bubblewrap",
        );
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].severity, DiagnosticSeverity::Error);
        assert!(diags[0].message.contains("bwrap:"));

        // Even with empty stdout/stderr, non-zero exit must never produce empty diagnostics
        let silent_diags = fallback_failure_diagnostics("", "", Some(127), "bubblewrap");
        assert_eq!(silent_diags.len(), 1);
        assert!(silent_diags[0].message.contains("127"));
    }

    #[test]
    fn cas_sc_natbib_manuscript_compiles_with_lualatex_when_installed() {
        let has_cas_sc = Command::new("kpsewhich")
            .arg("cas-sc.cls")
            .output()
            .is_ok_and(|o| o.status.success());
        if !has_cas_sc {
            return;
        }

        let proj = tempdir().unwrap();
        let lock_dir = tempdir().unwrap();
        let lock_path = lock_dir.path().join("texlive.lock");

        fs::write(
            proj.path().join("main.tex"),
            "\\documentclass[a4paper,fleqn]{cas-sc}\n\\usepackage[numbers]{natbib}\n\\begin{document}\n\\title[mode=title]{Test Cas-SC Manuscript}\n\\author{Test Author}\n\\maketitle\nHello citation~\\cite{test2025}.\n\\bibliographystyle{cas-model2-names}\n\\bibliography{refs}\n\\end{document}\n",
        )
        .unwrap();
        fs::write(
            proj.path().join("refs.bib"),
            "@article{test2025, author={Doe, Jane}, title={Sample}, journal={Journal}, year={2025}}\n",
        )
        .unwrap();

        let mut cfg = crate::project::load_or_init_config(proj.path()).unwrap();
        cfg.engine = TexEngine::LuaLaTeX;
        cfg.bib_backend = BibBackend::BibTeX;
        cfg.main_file = "main.tex".to_string();
        crate::project::save_project_config(proj.path(), &cfg).unwrap();

        let res = compile_project(proj.path(), None, None, &lock_path).unwrap();
        assert!(
            res.success,
            "Expected cas-sc + natbib manuscript to compile under lualatex+bibtex. Log:\n{}",
            res.raw_log
        );
        assert!(res.has_pdf);
    }

    #[test]
    fn synctex_and_text_search_resolve_pdf_selection_back_to_tex_line() {
        let proj = tempdir().unwrap();
        let lock_dir = tempdir().unwrap();
        let lock_path = lock_dir.path().join("texlive.lock");

        create_project_from_template(proj.path(), "SyncTeX Verification").unwrap();
        let res = compile_project(proj.path(), None, None, &lock_path).unwrap();
        assert!(res.success, "Expected clean compile: {}", res.raw_log);

        // 1. Coordinate-only SyncTeX lookup (double-click without text)
        let coord_target = resolve_pdf_to_latex_source(
            proj.path(),
            None,
            1,
            140.0,
            450.0,
            "",
        )
        .unwrap()
        .expect("Expected coordinate SyncTeX target");
        assert!(coord_target.file.ends_with(".tex"));
        assert!(coord_target.line >= 1);

        // 2. Selected-text lookup locates exact file + line even if coordinates point elsewhere
        let target = resolve_pdf_to_latex_source(
            proj.path(),
            None,
            1,
            140.0,
            450.0,
            "deterministic convergence diagnostics",
        )
        .unwrap()
        .expect("Expected PDF-to-source sync target");
        assert_eq!(target.file, "sections/introduction.tex");
        assert_eq!(target.line, 4);

        // 3. Direct text-search fallback on an out-of-range coordinate
        let fallback = resolve_pdf_to_latex_source(
            proj.path(),
            None,
            999,
            0.0,
            0.0,
            "monotonic residual decay",
        )
        .unwrap()
        .expect("Expected text-search fallback target");
        assert_eq!(fallback.file, "sections/results.tex");
        assert_eq!(fallback.line, 4);
        assert_eq!(fallback.method, "text-search");
    }
}
