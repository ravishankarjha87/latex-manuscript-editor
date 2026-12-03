use crate::lock::TexLockGuard;
use crate::project::{
    compiled_pdf_path, load_or_init_config, safe_resolve_project_path, save_project_config,
    EDITOR_CACHE_DIR, LAST_GOOD_PDF_NAME,
};
use latex_manuscript_shared::{
    BibBackend, CompileResult, Diagnostic, DiagnosticCategory, DiagnosticSeverity, TexEngine,
};
use regex::Regex;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;
use thiserror::Error;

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
        match cmd.output() {
            Ok(out) => out.status.success(),
            Err(_) => false,
        }
    }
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
        "{} -interaction=nonstopmode -halt-on-error -file-line-error -no-shell-escape %O %S",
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

    let output = cmd.output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    // Also include the main .log / .blg file content if available for rich diagnostics
    let tex_log_path = canon_project.join(main_rel_path.with_extension("log"));
    let tex_log_text = fs::read_to_string(&tex_log_path).unwrap_or_default();
    let blg_path = canon_project.join(main_rel_path.with_extension("blg"));
    let blg_text = fs::read_to_string(&blg_path).unwrap_or_default();

    let combined_log = format!(
        "=== Isolation: {isolation_mode} ===\n\n{stdout}\n{stderr}\n--- TeX Log ---\n{tex_log_text}\n{blg_text}"
    );

    let success = output.status.success() && main_pdf_abs.is_file();
    let mut pdf_updated = false;
    if success {
        fs::copy(&main_pdf_abs, &last_good_abs)?;
        cfg.last_good_pdf_rel = Some(main_pdf_rel.to_string_lossy().replace('\\', "/"));
        save_project_config(project_dir, &cfg)?;
        pdf_updated = true;
    }

    let mut diagnostics = pre_diagnostics;
    diagnostics.extend(parse_compile_log(&combined_log, &canon_project));
    if !success && diagnostics.is_empty() {
        diagnostics.extend(fallback_failure_diagnostics(
            &stdout,
            &stderr,
            output.status.code(),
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
        raw_log: combined_log,
        duration_ms: started.elapsed().as_millis() as u64,
    })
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
}
