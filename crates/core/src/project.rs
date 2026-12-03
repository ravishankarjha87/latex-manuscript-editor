use latex_manuscript_shared::{
    BibBackend, FileEntry, FileKind, ProjectConfig, ProjectSummary, TexEngine,
};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use thiserror::Error;
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub const PROJECT_CONFIG_FILE: &str = ".latex-manuscript.json";
pub const EDITOR_CACHE_DIR: &str = ".latex-editor-cache";
pub const LAST_GOOD_PDF_NAME: &str = "last_good.pdf";

const MAX_ZIP_ENTRIES: usize = 5000;
const MAX_ZIP_UNCOMPRESSED_BYTES: u64 = 256 * 1024 * 1024; // 256 MiB

#[derive(Debug, Error)]
pub enum ProjectError {
    #[error("Invalid or unsafe path '{0}': {1}")]
    UnsafePath(String, String),
    #[error("ZIP archive rejected: {0}")]
    InvalidZip(String),
    #[error("Project file not found: {0}")]
    NotFound(String),
    #[error("No compiled PDF is available for this project yet.")]
    NoCompiledPdf,
    #[error("{0}")]
    Template(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("ZIP error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Resolves a relative path inside `project_root`, preventing directory traversal.
pub fn safe_resolve_project_path(project_root: &Path, rel_path: &str) -> Result<PathBuf, ProjectError> {
    if rel_path.is_empty() {
        return Err(ProjectError::UnsafePath(
            rel_path.to_string(),
            "Path cannot be empty".to_string(),
        ));
    }
    if rel_path.contains('\0') {
        return Err(ProjectError::UnsafePath(
            rel_path.to_string(),
            "Path contains NUL byte".to_string(),
        ));
    }
    let normalized = rel_path.replace('\\', "/");
    let p = Path::new(&normalized);
    if p.is_absolute() {
        return Err(ProjectError::UnsafePath(
            rel_path.to_string(),
            "Absolute paths are not permitted".to_string(),
        ));
    }
    let mut clean = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(c) => clean.push(c),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ProjectError::UnsafePath(
                    rel_path.to_string(),
                    "Parent directory traversal or prefix is not permitted".to_string(),
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(ProjectError::UnsafePath(
            rel_path.to_string(),
            "Path resolves to project root".to_string(),
        ));
    }
    let root_canon = fs::canonicalize(project_root)?;
    let full = root_canon.join(&clean);

    // If the target exists, ensure its canonical path stays inside project_root
    if full.exists() {
        let target_canon = fs::canonicalize(&full)?;
        if !target_canon.starts_with(&root_canon) {
            return Err(ProjectError::UnsafePath(
                rel_path.to_string(),
                "Symlink or path escapes project root".to_string(),
            ));
        }
    } else if let Some(parent) = full.parent() {
        if parent.exists() {
            let parent_canon = fs::canonicalize(parent)?;
            if !parent_canon.starts_with(&root_canon) {
                return Err(ProjectError::UnsafePath(
                    rel_path.to_string(),
                    "Parent directory escapes project root".to_string(),
                ));
            }
        }
    }

    Ok(full)
}

/// Validates a ZIP entry path and Unix permissions before any extraction occurs.
pub fn validate_zip_entry_path(raw_name: &str, unix_mode: Option<u32>) -> Result<PathBuf, ProjectError> {
    if raw_name.is_empty() || raw_name.contains('\0') {
        return Err(ProjectError::InvalidZip(format!(
            "Invalid ZIP entry name '{raw_name}'"
        )));
    }
    if raw_name.contains('\\') {
        return Err(ProjectError::InvalidZip(format!(
            "Backslashes are not permitted in ZIP entry '{raw_name}'"
        )));
    }
    if raw_name.starts_with('/') {
        return Err(ProjectError::InvalidZip(format!(
            "Absolute path in ZIP entry '{raw_name}'"
        )));
    }
    // Reject Windows drive letter prefixes like C:foo
    let bytes = raw_name.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return Err(ProjectError::InvalidZip(format!(
            "Drive prefix in ZIP entry '{raw_name}'"
        )));
    }
    if let Some(mode) = unix_mode {
        // S_IFLNK = 0o120000
        if (mode & 0o170000) == 0o120000 {
            return Err(ProjectError::InvalidZip(format!(
                "Symbolic links are not permitted in ZIP entry '{raw_name}'"
            )));
        }
    }

    let mut rel = PathBuf::new();
    for part in raw_name.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err(ProjectError::InvalidZip(format!(
                "Path traversal ('..') rejected in ZIP entry '{raw_name}'"
            )));
        }
        rel.push(part);
    }

    Ok(rel)
}

pub fn classify_file(path: &Path) -> FileKind {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("tex") | Some("ltx") => FileKind::Tex,
        Some("bib") => FileKind::Bib,
        Some("sty") | Some("cls") | Some("bst") | Some("bbx") | Some("cbx") => {
            FileKind::StyleOrClass
        }
        Some("png") | Some("jpg") | Some("jpeg") | Some("eps") | Some("svg") => FileKind::Figure,
        Some("pdf") => {
            if path.components().any(|c| {
                c.as_os_str()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .contains("fig")
            }) {
                FileKind::Figure
            } else {
                FileKind::Pdf
            }
        }
        _ => FileKind::Other,
    }
}

fn is_ignored_dir(name: &str) -> bool {
    matches!(name, ".git" | "node_modules" | EDITOR_CACHE_DIR | "target")
}

fn is_transient_latex_artifact(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some(
            "aux"
                | "log"
                | "fls"
                | "fdb_latexmk"
                | "bbl"
                | "blg"
                | "bcf"
                | "run.xml"
                | "toc"
                | "lof"
                | "lot"
                | "out"
                | "nav"
                | "snm"
                | "vrb"
                | "xdv"
        )
    ) || path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.ends_with(".synctex.gz") || n.ends_with(".run.xml") || n == "latexmk.log")
        .unwrap_or(false)
}

pub fn load_or_init_config(project_root: &Path) -> Result<ProjectConfig, ProjectError> {
    let cfg_path = project_root.join(PROJECT_CONFIG_FILE);
    if cfg_path.exists() {
        let raw = fs::read_to_string(&cfg_path)?;
        let cfg: ProjectConfig = serde_json::from_str(&raw)?;
        return Ok(cfg);
    }

    let main_file = detect_main_tex(project_root).unwrap_or_else(|| "main.tex".to_string());
    let name = project_root
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "LaTeX Manuscript".to_string());

    let cfg = ProjectConfig {
        name,
        main_file,
        engine: TexEngine::PdfLaTeX,
        bib_backend: BibBackend::Biber,
        last_good_pdf_rel: None,
    };
    save_project_config(project_root, &cfg)?;
    Ok(cfg)
}

pub fn save_project_config(project_root: &Path, cfg: &ProjectConfig) -> Result<(), ProjectError> {
    let cfg_path = project_root.join(PROJECT_CONFIG_FILE);
    let json = serde_json::to_string_pretty(cfg)?;
    fs::write(cfg_path, json)?;
    Ok(())
}

/// Detects the most likely main `.tex` file by looking for `\documentclass`.
pub fn detect_main_tex(project_root: &Path) -> Option<String> {
    let mut candidates: Vec<(i32, String)> = Vec::new();
    for entry in WalkDir::new(project_root)
        .max_depth(3)
        .into_iter()
        .filter_entry(|e| {
            !e.file_name()
                .to_str()
                .map(is_ignored_dir)
                .unwrap_or(false)
        })
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("tex") {
            continue;
        }
        let rel = path
            .strip_prefix(project_root)
            .ok()?
            .to_string_lossy()
            .replace('\\', "/");
        let content = fs::read_to_string(path).unwrap_or_default();
        let has_docclass = content.contains("\\documentclass");
        let mut score = 0;
        if has_docclass {
            score += 100;
        }
        if !rel.contains('/') {
            score += 20;
        }
        if rel == "main.tex" {
            score += 15;
        } else if rel == "manuscript.tex" || rel == "paper.tex" {
            score += 10;
        }
        candidates.push((score, rel));
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    candidates.into_iter().next().map(|(_, rel)| rel)
}

pub fn list_project_files(project_root: &Path) -> Result<Vec<FileEntry>, ProjectError> {
    let compiled_pdf_rel = project_root
        .join(PROJECT_CONFIG_FILE)
        .exists()
        .then(|| fs::read_to_string(project_root.join(PROJECT_CONFIG_FILE)).ok())
        .flatten()
        .and_then(|raw| serde_json::from_str::<ProjectConfig>(&raw).ok())
        .map(|cfg| {
            Path::new(&cfg.main_file)
                .with_extension("pdf")
                .to_string_lossy()
                .replace('\\', "/")
        });

    let mut files = Vec::new();
    for entry in WalkDir::new(project_root)
        .min_depth(1)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_str().unwrap_or("");
            !is_ignored_dir(name) && name != PROJECT_CONFIG_FILE && !name.starts_with('.')
        })
        .flatten()
    {
        let path = entry.path();
        let is_dir = entry.file_type().is_dir();
        if !is_dir && is_transient_latex_artifact(path) {
            continue;
        }
        let rel = path
            .strip_prefix(project_root)
            .map_err(|e| ProjectError::UnsafePath(path.display().to_string(), e.to_string()))?
            .to_string_lossy()
            .replace('\\', "/");
        if !is_dir && compiled_pdf_rel.as_deref() == Some(rel.as_str()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let size_bytes = if is_dir {
            0
        } else {
            entry.metadata().map(|m| m.len()).unwrap_or(0)
        };
        files.push(FileEntry {
            path: rel,
            name,
            is_dir,
            kind: if is_dir {
                FileKind::Other
            } else {
                classify_file(path)
            },
            size_bytes,
        });
    }

    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

pub fn compiled_pdf_path(project_root: &Path, cfg: &ProjectConfig) -> Option<PathBuf> {
    let cached = project_root.join(EDITOR_CACHE_DIR).join(LAST_GOOD_PDF_NAME);
    if cached.exists() {
        return Some(cached);
    }
    if let Some(ref rel) = cfg.last_good_pdf_rel {
        let p = project_root.join(rel);
        if p.exists() {
            return Some(p);
        }
    }
    let stem = Path::new(&cfg.main_file).with_extension("pdf");
    let direct = project_root.join(stem);
    if direct.exists() {
        return Some(direct);
    }
    None
}

pub fn open_project(project_root: &Path) -> Result<ProjectSummary, ProjectError> {
    fs::create_dir_all(project_root)?;
    let cfg = load_or_init_config(project_root)?;
    let files = list_project_files(project_root)?;
    let has_compiled_pdf = compiled_pdf_path(project_root, &cfg).is_some();
    Ok(ProjectSummary {
        root_dir: project_root.to_string_lossy().to_string(),
        config: cfg,
        files,
        has_compiled_pdf,
    })
}

pub fn read_project_file(project_root: &Path, rel_path: &str) -> Result<String, ProjectError> {
    let full = safe_resolve_project_path(project_root, rel_path)?;
    if !full.exists() {
        return Err(ProjectError::NotFound(rel_path.to_string()));
    }
    Ok(fs::read_to_string(full)?)
}

pub fn write_project_file(
    project_root: &Path,
    rel_path: &str,
    contents: &str,
) -> Result<(), ProjectError> {
    let full = safe_resolve_project_path(project_root, rel_path)?;
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(full, contents)?;
    Ok(())
}

pub fn create_project_file(
    project_root: &Path,
    rel_path: &str,
    is_dir: bool,
    initial_content: &str,
) -> Result<(), ProjectError> {
    let full = safe_resolve_project_path(project_root, rel_path)?;
    if is_dir {
        fs::create_dir_all(full)?;
    } else {
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        if !full.exists() {
            fs::write(full, initial_content)?;
        }
    }
    Ok(())
}

pub fn rename_project_file(
    project_root: &Path,
    old_rel: &str,
    new_rel: &str,
) -> Result<(), ProjectError> {
    let src = safe_resolve_project_path(project_root, old_rel)?;
    let dst = safe_resolve_project_path(project_root, new_rel)?;
    if !src.exists() {
        return Err(ProjectError::NotFound(old_rel.to_string()));
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(src, dst)?;

    let mut cfg = load_or_init_config(project_root)?;
    if cfg.main_file == old_rel {
        cfg.main_file = new_rel.to_string();
        save_project_config(project_root, &cfg)?;
    }
    Ok(())
}

pub fn delete_project_file(project_root: &Path, rel_path: &str) -> Result<(), ProjectError> {
    let target = safe_resolve_project_path(project_root, rel_path)?;
    if !target.exists() {
        return Err(ProjectError::NotFound(rel_path.to_string()));
    }
    if target.is_dir() {
        fs::remove_dir_all(target)?;
    } else {
        fs::remove_file(target)?;
    }
    Ok(())
}

pub fn set_main_file(project_root: &Path, rel_path: &str) -> Result<ProjectConfig, ProjectError> {
    let full = safe_resolve_project_path(project_root, rel_path)?;
    if !full.is_file() {
        return Err(ProjectError::NotFound(rel_path.to_string()));
    }
    let mut cfg = load_or_init_config(project_root)?;
    cfg.main_file = rel_path.to_string();
    save_project_config(project_root, &cfg)?;
    Ok(cfg)
}

pub fn set_compiler_options(
    project_root: &Path,
    engine: TexEngine,
    bib_backend: BibBackend,
) -> Result<ProjectConfig, ProjectError> {
    let mut cfg = load_or_init_config(project_root)?;
    cfg.engine = engine;
    cfg.bib_backend = bib_backend;
    save_project_config(project_root, &cfg)?;
    Ok(cfg)
}

/// Imports an existing LaTeX project from a ZIP file after validating all ZIP entries.
pub fn import_project_zip(zip_path: &Path, target_dir: &Path) -> Result<ProjectSummary, ProjectError> {
    let file = File::open(zip_path)?;
    let mut archive = ZipArchive::new(file)?;

    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(ProjectError::InvalidZip(format!(
            "Archive has {} entries (limit: {MAX_ZIP_ENTRIES})",
            archive.len()
        )));
    }

    // Pass 1: Validate every entry before touching disk
    let mut validated: Vec<(usize, PathBuf, bool)> = Vec::with_capacity(archive.len());
    let mut total_bytes: u64 = 0;

    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        total_bytes = total_bytes.saturating_add(entry.size());
        if total_bytes > MAX_ZIP_UNCOMPRESSED_BYTES {
            return Err(ProjectError::InvalidZip(format!(
                "Uncompressed archive size exceeds {} MiB safety limit",
                MAX_ZIP_UNCOMPRESSED_BYTES / (1024 * 1024)
            )));
        }
        let rel = validate_zip_entry_path(entry.name(), entry.unix_mode())?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        validated.push((i, rel, entry.is_dir()));
    }

    // Strip a single common top-level wrapper folder if the entire archive lives inside one
    let common_prefix = detect_single_root_folder(&validated);

    fs::create_dir_all(target_dir)?;
    let canon_root = fs::canonicalize(target_dir)?;

    // Pass 2: Extract validated files
    for (idx, rel, is_dir) in validated {
        let stripped = match &common_prefix {
            Some(prefix) => match rel.strip_prefix(prefix) {
                Ok(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
                _ => continue,
            },
            None => rel,
        };

        let dest = canon_root.join(&stripped);
        if !dest.starts_with(&canon_root) {
            return Err(ProjectError::InvalidZip(format!(
                "Destination escapes target directory: {}",
                stripped.display()
            )));
        }

        if is_dir {
            fs::create_dir_all(&dest)?;
            continue;
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut entry = archive.by_index(idx)?;
        let mut out = File::create(&dest)?;
        let mut buf = [0u8; 8192];
        let mut written: u64 = 0;
        loop {
            let n = entry.read(&mut buf)?;
            if n == 0 {
                break;
            }
            written = written.saturating_add(n as u64);
            if written > MAX_ZIP_UNCOMPRESSED_BYTES {
                return Err(ProjectError::InvalidZip(
                    "Entry stream exceeded uncompressed size limit".to_string(),
                ));
            }
            out.write_all(&buf[..n])?;
        }
    }

    open_project(target_dir)
}

fn detect_single_root_folder(entries: &[(usize, PathBuf, bool)]) -> Option<PathBuf> {
    let mut first_component: Option<PathBuf> = None;
    for (_, rel, _) in entries {
        let mut comps = rel.components();
        let top = PathBuf::from(comps.next()?.as_os_str());
        // Ignore macOS metadata folders when checking wrapper directory
        if top == Path::new("__MACOSX") {
            continue;
        }
        match &first_component {
            None => first_component = Some(top),
            Some(existing) if existing != &top => return None,
            _ => {}
        }
    }
    // Only strip if there are nested entries under that root
    if let Some(ref root) = first_component {
        let has_nested = entries
            .iter()
            .any(|(_, rel, _)| rel.starts_with(root) && rel != root);
        if has_nested {
            return first_component;
        }
    }
    None
}

/// Exports the full LaTeX project source tree (including .tex, .bib, .sty, .cls, .bst, figures)
/// as a clean ZIP archive, excluding transient compiler artifacts.
pub fn export_project_zip(project_root: &Path, output_zip_path: &Path) -> Result<(), ProjectError> {
    if let Some(parent) = output_zip_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let out_file = File::create(output_zip_path)?;
    let mut writer = ZipWriter::new(out_file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    for entry in WalkDir::new(project_root)
        .min_depth(1)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_str().unwrap_or("");
            !is_ignored_dir(name)
        })
        .flatten()
    {
        let path = entry.path();
        if !entry.file_type().is_file() {
            continue;
        }
        if is_transient_latex_artifact(path) {
            continue;
        }
        // Skip output zip itself if saved inside project_root
        if path == output_zip_path {
            continue;
        }
        let rel = path
            .strip_prefix(project_root)
            .map_err(|e| ProjectError::UnsafePath(path.display().to_string(), e.to_string()))?
            .to_string_lossy()
            .replace('\\', "/");

        writer.start_file(&rel, options)?;
        let bytes = fs::read(path)?;
        writer.write_all(&bytes)?;
    }

    writer.finish()?;
    Ok(())
}

pub fn export_compiled_pdf(project_root: &Path, output_pdf_path: &Path) -> Result<(), ProjectError> {
    let cfg = load_or_init_config(project_root)?;
    let src = compiled_pdf_path(project_root, &cfg).ok_or(ProjectError::NoCompiledPdf)?;
    if let Some(parent) = output_pdf_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(src, output_pdf_path)?;
    Ok(())
}

/// Creates a multi-file journal manuscript project from a generic academic template.
pub fn create_project_from_template(
    target_dir: &Path,
    project_name: &str,
) -> Result<ProjectSummary, ProjectError> {
    fs::create_dir_all(target_dir)?;
    fs::create_dir_all(target_dir.join("sections"))?;
    fs::create_dir_all(target_dir.join("bibliography"))?;
    fs::create_dir_all(target_dir.join("styles"))?;
    fs::create_dir_all(target_dir.join("figures"))?;

    let cls_content = r#"% Generic Academic Manuscript Document Class
\NeedsTeXFormat{LaTeX2e}
\ProvidesClass{styles/phdpaper}[2026/01/01 Generic Journal Manuscript Class]

\LoadClass[11pt,a4paper]{article}

\RequirePackage[margin=2.5cm]{geometry}
\RequirePackage{amsmath,amssymb}
\RequirePackage{graphicx}
\RequirePackage{booktabs}
\RequirePackage{microtype}
\RequirePackage[hidelinks]{hyperref}

\newcommand{\manuscripttitle}[1]{\title{#1}}
\newcommand{\corresponding}[1]{\thanks{Corresponding author: \texttt{#1}}}
"#;

    let main_tex = format!(
        r#"\documentclass{{styles/phdpaper}}
\usepackage[utf8]{{inputenc}}
\usepackage[T1]{{fontenc}}
\usepackage[backend=biber,style=numeric,sorting=none]{{biblatex}}
\addbibresource{{bibliography/references.bib}}

\manuscripttitle{{{title}}}
\author{{Researcher Name\corresponding{{researcher@university.edu}} \\ Department of Computational Sciences}}
\date{{\today}}

\begin{{document}}
\maketitle

\begin{{abstract}}
Reproducible numerical workflows require rigorous error control and clear uncertainty quantification. We present a modular multi-file manuscript template demonstrating cross-referenced equations, vector figures, and bibliography management with \texttt{{biblatex}} and \texttt{{biber}}.
\end{{abstract}}

\input{{sections/introduction}}
\input{{sections/methods}}
\input{{sections/results}}

\printbibliography
\end{{document}}
"#,
        title = project_name.replace('_', "\\_")
    );

    let intro_tex = r#"\section{Introduction}
\label{sec:intro}

Scientific manuscripts benefit from modular section files, explicit mathematical notation, and verified bibliographic citations~\cite{knuth1984texbook,lamport1994latex}. In this section, we outline the motivation for deterministic convergence diagnostics across iterative solvers.

While several heuristic stopping criteria exist in the literature, rigorous residual bounds remain essential when comparing methods across problem scales~\cite{trefethen1997numerical}.
"#;

    let methods_tex = r#"\section{Methods}
\label{sec:methods}

Consider the linear operator equation $A u = f$ discretized over a mesh of step size $h > 0$. The discrete residual norm at iteration $k$ satisfies
\begin{equation}
\label{eq:residual_decay}
\| r^{(k)} \|_2 = \| f - A u^{(k)} \|_2 \le \rho^k \| r^{(0)} \|_2,
\end{equation}
where $\rho \in (0, 1)$ denotes the asymptotic contraction factor. Notice that Equation~\eqref{eq:residual_decay} holds uniformly under preconditioning as discussed in Section~\ref{sec:intro}.
"#;

    let results_tex = r#"\section{Results and Discussion}
\label{sec:results}

Figure~\ref{fig:convergence} illustrates the monotonic residual decay predicted by Equation~\eqref{eq:residual_decay}. Across five refinement levels, the observed contraction factor stabilized at $\rho = 0.42 \pm 0.03$.

\begin{figure}[htbp]
  \centering
  \includegraphics[width=0.72\textwidth]{figures/convergence.pdf}
  \caption{Log-scale residual decay across solver iterations.}
  \label{fig:convergence}
\end{figure}
"#;

    let bib_content = r#"@book{knuth1984texbook,
  author    = {Donald E. Knuth},
  title     = {The {\TeX}book},
  year      = {1984},
  publisher = {Addison-Wesley},
  address   = {Reading, Massachusetts}
}

@book{lamport1994latex,
  author    = {Leslie Lamport},
  title     = {{\LaTeX}: A Document Preparation System},
  edition   = {2nd},
  year      = {1994},
  publisher = {Addison-Wesley}
}

@book{trefethen1997numerical,
  author    = {Lloyd N. Trefethen and David Bau},
  title     = {Numerical Linear Algebra},
  year      = {1997},
  publisher = {SIAM},
  address   = {Philadelphia, PA}
}
"#;

    fs::write(target_dir.join("styles/phdpaper.cls"), cls_content)?;
    fs::write(target_dir.join("main.tex"), main_tex)?;
    fs::write(target_dir.join("sections/introduction.tex"), intro_tex)?;
    fs::write(target_dir.join("sections/methods.tex"), methods_tex)?;
    fs::write(target_dir.join("sections/results.tex"), results_tex)?;
    fs::write(target_dir.join("bibliography/references.bib"), bib_content)?;
    fs::write(
        target_dir.join("figures/convergence.pdf"),
        generate_sample_figure_pdf(),
    )?;

    let cfg = ProjectConfig {
        name: project_name.to_string(),
        main_file: "main.tex".to_string(),
        engine: TexEngine::PdfLaTeX,
        bib_backend: BibBackend::Biber,
        last_good_pdf_rel: None,
    };
    save_project_config(target_dir, &cfg)?;

    open_project(target_dir)
}

/// Generates a valid, self-contained 1-page vector PDF figure (convergence plot)
/// with accurate xref offsets so pdflatex/xelatex/lualatex embed it cleanly.
pub fn generate_sample_figure_pdf() -> Vec<u8> {
    let stream = concat!(
        "q\n",
        "0.97 0.98 1.0 rg 0 0 360 200 re f\n",
        "0.82 0.86 0.92 RG 0.6 w\n",
        "45 35 m 335 35 l S 45 75 m 335 75 l S 45 115 m 335 115 l S 45 155 m 335 155 l S\n",
        "0.15 0.22 0.35 RG 1.2 w\n",
        "45 35 m 335 35 l S\n",
        "45 35 m 45 175 l S\n",
        "0.12 0.38 0.78 RG 2.2 w\n",
        "45 165 m 105 128 l 165 98 l 225 74 l 285 56 l 335 44 l S\n",
        "0.80 0.22 0.22 RG 1.5 w [4 3] 0 d\n",
        "45 158 m 105 142 l 165 126 l 225 112 l 285 98 l 335 86 l S\n",
        "Q\n"
    );

    let obj1 = "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n";
    let obj2 = "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n";
    let obj3 = "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 360 200] /Contents 4 0 R /Resources << >> >>\nendobj\n";
    let obj4 = format!(
        "4 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
        stream.len(),
        stream
    );

    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();

    for obj in [obj1, obj2, obj3, obj4.as_str()] {
        offsets.push(pdf.len());
        pdf.push_str(obj);
    }

    let xref_offset = pdf.len();
    pdf.push_str("xref\n0 5\n0000000000 65535 f \n");
    for off in offsets {
        pdf.push_str(&format!("{off:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
    ));

    pdf.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn rejects_unsafe_zip_paths() {
        assert!(validate_zip_entry_path("../evil.tex", None).is_err());
        assert!(validate_zip_entry_path("foo/../../evil.tex", None).is_err());
        assert!(validate_zip_entry_path("/etc/passwd", None).is_err());
        assert!(validate_zip_entry_path("C:evil.tex", None).is_err());
        assert!(validate_zip_entry_path("foo\\bar.tex", None).is_err());
        assert!(validate_zip_entry_path("link.tex", Some(0o120777)).is_err());
        assert_eq!(
            validate_zip_entry_path("paper/sections/intro.tex", Some(0o100644)).unwrap(),
            PathBuf::from("paper/sections/intro.tex")
        );
    }

    #[test]
    fn template_export_and_reimport_roundtrip() {
        let src_dir = tempdir().unwrap();
        let out_dir = tempdir().unwrap();
        let zip_path = out_dir.path().join("export.zip");
        let reimport_dir = out_dir.path().join("reimported");

        let summary = create_project_from_template(src_dir.path(), "Test Manuscript").unwrap();
        assert_eq!(summary.config.main_file, "main.tex");
        assert!(summary.files.iter().any(|f| f.path == "styles/phdpaper.cls"));
        assert!(summary.files.iter().any(|f| f.path == "figures/convergence.pdf"));

        export_project_zip(src_dir.path(), &zip_path).unwrap();
        let imported = import_project_zip(&zip_path, &reimport_dir).unwrap();
        assert_eq!(imported.config.main_file, "main.tex");
        assert!(reimport_dir.join("sections/methods.tex").exists());
    }
}
