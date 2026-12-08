use crate::project::{
    create_project_from_template, import_project_zip, open_project, safe_resolve_project_path,
    save_project_config, ProjectError,
};
use latex_manuscript_shared::{
    BibBackend, ProjectConfig, ProjectSummary, TemplateCatalogItem, TemplateCategory, TexEngine,
};
use regex::Regex;
use reqwest::{Client, StatusCode};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use url::Url;

const MAX_REMOTE_ZIP_BYTES: usize = 64 * 1024 * 1024; // 64 MiB

struct BuiltinTemplateSpec {
    id: &'static str,
    title: &'static str,
    category: TemplateCategory,
    venue: &'static str,
    summary: &'static str,
    document_class: &'static str,
    class_file: &'static str,
    engine: TexEngine,
    bib_backend: BibBackend,
    overleaf_url: &'static str,
    tags: &'static [&'static str],
}

const CATALOG_SPECS: &[BuiltinTemplateSpec] = &[
    BuiltinTemplateSpec {
        id: "generic-manuscript",
        title: "Generic Journal Manuscript",
        category: TemplateCategory::General,
        venue: "Modular Multi-File Starter",
        summary: "Structured multi-file research manuscript with custom class, vector figure, and biblatex + biber.",
        document_class: "article (styles/phdpaper)",
        class_file: "article.cls",
        engine: TexEngine::PdfLaTeX,
        bib_backend: BibBackend::Biber,
        overleaf_url: "https://www.overleaf.com/latex/templates/tagged/academic-journal",
        tags: &["multi-file", "biblatex", "biber", "starter"],
    },
    BuiltinTemplateSpec {
        id: "elsevier-cas-sc",
        title: "Elsevier CAS Single-Column (cas-sc)",
        category: TemplateCategory::Journal,
        venue: "Elsevier Journals",
        summary: "Official Elsevier single-column CAS template using natbib and cas-model2-names citations.",
        document_class: "cas-sc",
        class_file: "cas-sc.cls",
        engine: TexEngine::PdfLaTeX,
        bib_backend: BibBackend::BibTeX,
        overleaf_url: "https://www.overleaf.com/latex/templates/elseviers-cas-latex-single-column-template/hhzpymgmbdxf",
        tags: &["elsevier", "cas-sc", "journal", "natbib", "overleaf"],
    },
    BuiltinTemplateSpec {
        id: "elsevier-cas-dc",
        title: "Elsevier CAS Double-Column (cas-dc)",
        category: TemplateCategory::Journal,
        venue: "Elsevier Journals",
        summary: "Official Elsevier two-column CAS journal template configured for BibTeX and scientific tables.",
        document_class: "cas-dc",
        class_file: "cas-dc.cls",
        engine: TexEngine::PdfLaTeX,
        bib_backend: BibBackend::BibTeX,
        overleaf_url: "https://www.overleaf.com/latex/templates/elseviers-cas-latex-double-column-template/vdpzftjbtbfr",
        tags: &["elsevier", "cas-dc", "two-column", "journal", "overleaf"],
    },
    BuiltinTemplateSpec {
        id: "elsevier-elsarticle",
        title: "Elsevier Article Standard (elsarticle)",
        category: TemplateCategory::Journal,
        venue: "Elsevier Submission Standard",
        summary: "Classic Elsevier manuscript submission template with frontmatter, keywords, and elsarticle-num bibliography.",
        document_class: "elsarticle",
        class_file: "elsarticle.cls",
        engine: TexEngine::PdfLaTeX,
        bib_backend: BibBackend::BibTeX,
        overleaf_url: "https://www.overleaf.com/latex/templates/elsevier-article-elsarticle-template/pcwxdxhjhphj",
        tags: &["elsevier", "elsarticle", "review", "preprint"],
    },
    BuiltinTemplateSpec {
        id: "ieee-conference",
        title: "IEEE Conference Paper (IEEEtran)",
        category: TemplateCategory::Conference,
        venue: "IEEE Conferences",
        summary: "Two-column IEEE conference proceedings paper using IEEEtran and IEEEtran.bst bibliography.",
        document_class: "IEEEtran (conference)",
        class_file: "IEEEtran.cls",
        engine: TexEngine::PdfLaTeX,
        bib_backend: BibBackend::BibTeX,
        overleaf_url: "https://www.overleaf.com/latex/templates/ieee-conference-template/grfzhhncsfqn",
        tags: &["ieee", "conference", "two-column", "ieeetran"],
    },
    BuiltinTemplateSpec {
        id: "ieee-journal",
        title: "IEEE Transactions Journal (IEEEtran)",
        category: TemplateCategory::Journal,
        venue: "IEEE Transactions",
        summary: "Full IEEE Transactions journal article starter with author membership notes, equations, and IEEEtran.bst.",
        document_class: "IEEEtran (journal)",
        class_file: "IEEEtran.cls",
        engine: TexEngine::PdfLaTeX,
        bib_backend: BibBackend::BibTeX,
        overleaf_url: "https://www.overleaf.com/latex/templates/bare-demo-template-for-ieee-transactions-journals/jwqkjfhfpxmz",
        tags: &["ieee", "transactions", "journal", "ieeetran"],
    },
    BuiltinTemplateSpec {
        id: "acm-primary",
        title: "ACM Primary Article (acmart)",
        category: TemplateCategory::Conference,
        venue: "ACM SIGCONF / Journals",
        summary: "Official ACM sigconf proceedings template with CCS concepts hooks and ACM-Reference-Format citations.",
        document_class: "acmart",
        class_file: "acmart.cls",
        engine: TexEngine::PdfLaTeX,
        bib_backend: BibBackend::BibTeX,
        overleaf_url: "https://www.overleaf.com/latex/templates/acm-conference-proceedings-primary-article-template/wbvxxhpzhxvx",
        tags: &["acm", "acmart", "sigconf", "conference"],
    },
    BuiltinTemplateSpec {
        id: "springer-lncs",
        title: "Springer LNCS Proceedings (llncs)",
        category: TemplateCategory::Conference,
        venue: "Springer Nature Computer Science",
        summary: "Lecture Notes in Computer Science (LNCS) paper starter using llncs and splncs04 bibliography style.",
        document_class: "llncs",
        class_file: "llncs.cls",
        engine: TexEngine::PdfLaTeX,
        bib_backend: BibBackend::BibTeX,
        overleaf_url: "https://www.overleaf.com/latex/templates/springer-lecture-notes-in-computer-science/kzwwpvhwnvfj",
        tags: &["springer", "lncs", "llncs", "conference"],
    },
    BuiltinTemplateSpec {
        id: "arxiv-ml-preprint",
        title: "arXiv / ML Technical Preprint",
        category: TemplateCategory::Preprint,
        venue: "arXiv / Machine Learning",
        summary: "Clean single-column technical preprint with rule headers, theorem environments, algorithms, and natbib.",
        document_class: "article (preprint styling)",
        class_file: "article.cls",
        engine: TexEngine::PdfLaTeX,
        bib_backend: BibBackend::BibTeX,
        overleaf_url: "https://www.overleaf.com/latex/templates/style-and-template-for-preprints-arxiv-bio-arxiv/fxsnsrzpnvwc",
        tags: &["arxiv", "neurips-style", "preprint", "ml"],
    },
    BuiltinTemplateSpec {
        id: "thesis-multichapter",
        title: "PhD / Master's Thesis (Multi-Chapter)",
        category: TemplateCategory::Thesis,
        venue: "Graduate Dissertation",
        summary: "Modular multi-chapter university thesis structure (chapters/, references.bib, biblatex + biber).",
        document_class: "report",
        class_file: "report.cls",
        engine: TexEngine::PdfLaTeX,
        bib_backend: BibBackend::Biber,
        overleaf_url: "https://www.overleaf.com/latex/templates/tagged/thesis",
        tags: &["thesis", "dissertation", "chapters", "biber"],
    },
    BuiltinTemplateSpec {
        id: "beamer-slides",
        title: "Academic Presentation Slides (Beamer)",
        category: TemplateCategory::Presentation,
        venue: "Conference Talk / Defense",
        summary: "Beamer Madrid slide deck with structured agenda, equation highlights, blocks, and BibTeX references.",
        document_class: "beamer",
        class_file: "beamer.cls",
        engine: TexEngine::PdfLaTeX,
        bib_backend: BibBackend::BibTeX,
        overleaf_url: "https://www.overleaf.com/latex/templates/tagged/presentation",
        tags: &["beamer", "slides", "defense", "presentation"],
    },
    BuiltinTemplateSpec {
        id: "academic-cv",
        title: "Academic Curriculum Vitae (moderncv)",
        category: TemplateCategory::Cv,
        venue: "Academic / Research CV",
        summary: "Clean moderncv classic CV template for faculty, postdoc, and PhD applications.",
        document_class: "moderncv",
        class_file: "moderncv.cls",
        engine: TexEngine::PdfLaTeX,
        bib_backend: BibBackend::BibTeX,
        overleaf_url: "https://www.overleaf.com/latex/templates/moderncv-and-cover-letter-template/sttkgjnhgxsj",
        tags: &["cv", "resume", "moderncv", "academic"],
    },
];

fn detect_installed_class_files(specs: &[BuiltinTemplateSpec]) -> HashSet<String> {
    let mut unique: Vec<&str> = Vec::new();
    for s in specs {
        if !unique.contains(&s.class_file) {
            unique.push(s.class_file);
        }
    }
    let mut found = HashSet::new();
    let Some(kpsewhich) = crate::find_binary_in_path(None, "kpsewhich") else {
        return found;
    };
    let mut cmd = Command::new(kpsewhich);
    cmd.args(&unique);
    crate::configure_background_command(&mut cmd);
    if let Ok(out) = crate::run_command_managed(cmd, Duration::from_secs(10), 256 * 1024) {
        let stdout = String::from_utf8_lossy(&out.stdout);
        for line in stdout.lines() {
            let trimmed = line.trim();
            if let Some(name) = Path::new(trimmed).file_name().and_then(|n| n.to_str()) {
                found.insert(name.to_string());
            }
        }
    }
    found
}

/// Returns the searchable curated catalog of Overleaf-compatible academic templates.
pub fn list_overleaf_template_catalog() -> Vec<TemplateCatalogItem> {
    let installed = detect_installed_class_files(CATALOG_SPECS);
    CATALOG_SPECS
        .iter()
        .map(|spec| TemplateCatalogItem {
            id: spec.id.to_string(),
            title: spec.title.to_string(),
            category: spec.category,
            venue: spec.venue.to_string(),
            summary: spec.summary.to_string(),
            document_class: spec.document_class.to_string(),
            engine: spec.engine,
            bib_backend: spec.bib_backend,
            overleaf_url: spec.overleaf_url.to_string(),
            tags: spec.tags.iter().map(|t| (*t).to_string()).collect(),
            class_installed: installed.contains(spec.class_file),
        })
        .collect()
}

fn escape_latex_text(input: &str) -> String {
    input
        .replace('\\', "\\textbackslash{}")
        .replace('&', "\\&")
        .replace('%', "\\%")
        .replace('$', "\\$")
        .replace('#', "\\#")
        .replace('_', "\\_")
}

fn write_scaffolded_project(
    target_dir: &Path,
    project_name: &str,
    main_file: &str,
    engine: TexEngine,
    bib_backend: BibBackend,
    files: &[(&str, &str)],
) -> Result<ProjectSummary, ProjectError> {
    fs::create_dir_all(target_dir)?;
    for (rel, content) in files {
        let dest = safe_resolve_project_path(target_dir, rel)?;
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&dest, content)?;
    }
    let cfg = ProjectConfig {
        name: project_name.trim().to_string(),
        main_file: main_file.to_string(),
        engine,
        bib_backend,
        last_good_pdf_rel: None,
    };
    save_project_config(target_dir, &cfg)?;
    open_project(target_dir)
}

const SAMPLE_BIB: &str = r#"@article{smith2024reproducible,
  author  = {Smith, Alice and Chen, Wei},
  title   = {Reproducible Scientific Typesetting Workflows},
  journal = {Journal of Computational Research},
  year    = {2024},
  volume  = {18},
  number  = {3},
  pages   = {101--118}
}

@book{lamport1994latex,
  author    = {Lamport, Leslie},
  title     = {{\LaTeX}: A Document Preparation System},
  edition   = {2},
  year      = {1994},
  publisher = {Addison-Wesley}
}
"#;

/// Creates a new local LaTeX project from a curated template catalog ID.
pub fn create_project_from_catalog_template(
    template_id: &str,
    target_dir: &Path,
    project_name: &str,
) -> Result<ProjectSummary, ProjectError> {
    let title = escape_latex_text(if project_name.trim().is_empty() {
        "Untitled Manuscript"
    } else {
        project_name.trim()
    });

    let spec = CATALOG_SPECS
        .iter()
        .find(|s| s.id == template_id)
        .ok_or_else(|| ProjectError::Template(format!("Unknown template ID '{template_id}'")))?;

    if template_id == "generic-manuscript" {
        return create_project_from_template(target_dir, project_name);
    }

    match template_id {
        "elsevier-cas-sc" | "elsevier-cas-dc" => {
            let cls = if template_id == "elsevier-cas-dc" {
                "cas-dc"
            } else {
                "cas-sc"
            };
            let main_tex = format!(
                r#"\documentclass[a4paper,fleqn]{{{cls}}}
\usepackage[numbers]{{natbib}}
\usepackage{{amsmath,amssymb}}
\usepackage{{booktabs}}

\begin{{document}}
\let\WriteBookmarks\relax
\def\floatpagepagefraction{{1}}
\def\textpagefraction{{.001}}

\shorttitle{{{title}}}
\shortauthors{{Author et~al.}}

\title[mode=title]{{{title}}}
\author{{First Author}}
\ead{{first.author@university.edu}}

\begin{{abstract}}
This manuscript uses the Elsevier \texttt{{{cls}}} class template with \texttt{{natbib}} and \texttt{{cas-model2-names}} citation styling. Replace this abstract with a concise summary of your contributions and quantitative findings.
\end{{abstract}}

\begin{{keywords}}
Scientific Computing \sep Reproducibility \sep Typesetting
\end{{keywords}}

\maketitle

\section{{Introduction}}
\label{{sec:intro}}
Reproducible typesetting separates presentation rules from scientific narrative~\cite{{smith2024reproducible,lamport1994latex}}.

\section{{Methodology}}
\label{{sec:method}}
Given a bounded linear operator $A$, the residual norm at step $k$ satisfies $\|r_k\|_2 = \|b - Ax_k\|_2$.

\begin{{table}}[width=.9\linewidth,cols=3,pos=ht]
\caption{{Benchmark summary across configurations.}}\label{{tab:bench}}
\begin{{tabular*}}{{\tblwidth}}{{@{{}} L L L @{{}}}}
\toprule
Method & Runtime (ms) & Relative Error \\
\midrule
Baseline & 14.2 & $1.4 \times 10^{{-4}}$ \\
Proposed & 8.7 & $3.1 \times 10^{{-5}}$ \\
\bottomrule
\end{{tabular*}}
\end{{table}}

\bibliographystyle{{cas-model2-names}}
\bibliography{{refs}}
\end{{document}}
"#
            );
            write_scaffolded_project(
                target_dir,
                project_name,
                "main.tex",
                spec.engine,
                spec.bib_backend,
                &[("main.tex", &main_tex), ("refs.bib", SAMPLE_BIB)],
            )
        }
        "elsevier-elsarticle" => {
            let main_tex = format!(
                r#"\documentclass[preprint,12pt]{{elsarticle}}
\usepackage{{amssymb,amsmath}}
\usepackage{{booktabs}}
\usepackage{{lineno}}

\journal{{Journal of Computational Science}}

\begin{{document}}

\begin{{frontmatter}}
\title{{{title}}}
\author[inst1]{{First Author}}
\affiliation[inst1]{{organization={{Department of Computer Science, University Name}}, country={{Country}}}}

\begin{{abstract}}
Concise overview of problem statement, methodology, experimental design, and key conclusions.
\end{{abstract}}

\begin{{keyword}}
LaTeX \sep Scientific Manuscript \sep Elsevier
\end{{keyword}}
\end{{frontmatter}}

\section{{Introduction}}
Recent work highlights the importance of deterministic build pipelines~\cite{{smith2024reproducible}}. Standard authoring conventions are documented in~\cite{{lamport1994latex}}.

\section{{Conclusion}}
We summarize our contributions and outline directions for future validation.

\bibliographystyle{{elsarticle-num}}
\bibliography{{refs}}
\end{{document}}
"#
            );
            write_scaffolded_project(
                target_dir,
                project_name,
                "main.tex",
                spec.engine,
                spec.bib_backend,
                &[("main.tex", &main_tex), ("refs.bib", SAMPLE_BIB)],
            )
        }
        "ieee-conference" | "ieee-journal" => {
            let opts = if template_id == "ieee-journal" {
                "journal"
            } else {
                "conference"
            };
            let main_tex = format!(
                r#"\documentclass[{opts}]{{IEEEtran}}
\usepackage{{cite}}
\usepackage{{amsmath,amssymb,amsfonts}}
\usepackage{{graphicx}}
\usepackage{{booktabs}}

\begin{{document}}
\title{{{title}}}

\author{{\IEEEauthorblockN{{First Author}}
\IEEEauthorblockA{{Department of Electrical Engineering \\
University Name \\
Email: first.author@university.edu}}}}

\maketitle

\begin{{abstract}}
This IEEE manuscript starter configures the two-column \texttt{{IEEEtran}} layout, standard mathematical packages, and \texttt{{IEEEtran.bst}} bibliography formatting.
\end{{abstract}}

\begin{{IEEEkeywords}}
IEEEtran, reproducible research, typesetting.
\end{{IEEEkeywords}}

\section{{Introduction}}
Structured scientific templates improve readability and speed up peer-review formatting~\cite{{smith2024reproducible,lamport1994latex}}.

\section{{System Model}}
\begin{{equation}}
y = H x + n
\end{{equation}}

\bibliographystyle{{IEEEtran}}
\bibliography{{refs}}
\end{{document}}
"#
            );
            write_scaffolded_project(
                target_dir,
                project_name,
                "main.tex",
                spec.engine,
                spec.bib_backend,
                &[("main.tex", &main_tex), ("refs.bib", SAMPLE_BIB)],
            )
        }
        "acm-primary" => {
            let main_tex = format!(
                r#"\documentclass[sigconf,nonacm]{{acmart}}

\title{{{title}}}

\author{{First Author}}
\email{{first.author@university.edu}}
\affiliation{{%
  \institution{{University Name}}
  \country{{Country}}
}}

\begin{{abstract}}
This ACM \texttt{{acmart}} starter provides a ready-to-compile proceedings structure with \texttt{{ACM-Reference-Format}} citations.
\end{{abstract}}

\keywords{{ACM, reproducibility, scientific writing}}

\begin{{document}}
\maketitle

\section{{Introduction}}
Modern authoring tools benefit from offline-first compilation and semantic diagnostics~\cite{{smith2024reproducible,lamport1994latex}}.

\section{{Evaluation}}
Empirical benchmarks confirm consistent convergence across parameter regimes.

\bibliographystyle{{ACM-Reference-Format}}
\bibliography{{refs}}
\end{{document}}
"#
            );
            write_scaffolded_project(
                target_dir,
                project_name,
                "main.tex",
                spec.engine,
                spec.bib_backend,
                &[("main.tex", &main_tex), ("refs.bib", SAMPLE_BIB)],
            )
        }
        "springer-lncs" => {
            let main_tex = format!(
                r#"\documentclass[runningheads]{{llncs}}
\usepackage[T1]{{fontenc}}
\usepackage{{amsmath,amssymb}}
\usepackage{{booktabs}}

\begin{{document}}
\title{{{title}}}
\author{{First Author\inst{{1}}}}
\institute{{University Name, Department of Computer Science \\ \email{{first.author@university.edu}}}}
\maketitle

\begin{{abstract}}
Springer Lecture Notes in Computer Science (LNCS) manuscript template preconfigured with \texttt{{splncs04}} bibliography styling.
\keywords{{LNCS \and Computer Science \and Reproducibility}}
\end{{abstract}}

\section{{Introduction}}
Clear formalization accelerates review across theoretical and applied venues~\cite{{smith2024reproducible,lamport1994latex}}.

\bibliographystyle{{splncs04}}
\bibliography{{refs}}
\end{{document}}
"#
            );
            write_scaffolded_project(
                target_dir,
                project_name,
                "main.tex",
                spec.engine,
                spec.bib_backend,
                &[("main.tex", &main_tex), ("refs.bib", SAMPLE_BIB)],
            )
        }
        "arxiv-ml-preprint" => {
            let main_tex = format!(
                r#"\documentclass[11pt]{{article}}
\usepackage[margin=1in]{{geometry}}
\usepackage[utf8]{{inputenc}}
\usepackage[T1]{{fontenc}}
\usepackage{{amsmath,amssymb,amsthm}}
\usepackage{{booktabs}}
\usepackage[numbers]{{natbib}}
\usepackage[hidelinks]{{hyperref}}

\newtheorem{{theorem}}{{Theorem}}

\title{{{title}}}
\author{{First Author \\ \texttt{{first.author@university.edu}}}}
\date{{\today}}

\begin{{document}}
\maketitle

\begin{{abstract}}
A clean single-column arXiv/ML preprint layout designed for crisp mathematical typography and rapid iteration.
\end{{abstract}}

\section{{Introduction}}
Preprints allow fast dissemination of verifiable methods~\cite{{smith2024reproducible,lamport1994latex}}.

\begin{{theorem}}
For any contraction factor $\rho \in (0, 1)$, error norms decay geometrically: $\|e_k\| \le \rho^k \|e_0\|$.
\end{{theorem}}

\bibliographystyle{{plainnat}}
\bibliography{{refs}}
\end{{document}}
"#
            );
            write_scaffolded_project(
                target_dir,
                project_name,
                "main.tex",
                spec.engine,
                spec.bib_backend,
                &[("main.tex", &main_tex), ("refs.bib", SAMPLE_BIB)],
            )
        }
        "thesis-multichapter" => {
            let main_tex = format!(
                r#"\documentclass[12pt,a4paper]{{report}}
\usepackage[margin=2.5cm]{{geometry}}
\usepackage[utf8]{{inputenc}}
\usepackage[T1]{{fontenc}}
\usepackage{{amsmath,amssymb}}
\usepackage{{booktabs}}
\usepackage[backend=biber,style=numeric,sorting=none]{{biblatex}}
\usepackage[hidelinks]{{hyperref}}
\addbibresource{{references.bib}}

\title{{{title}}}
\author{{Doctoral Candidate}}
\date{{\today}}

\begin{{document}}
\maketitle
\tableofcontents

\include{{chapters/01_introduction}}
\include{{chapters/02_methodology}}

\printbibliography
\end{{document}}
"#
            );
            let ch1 = r#"\chapter{Introduction}
\label{ch:intro}
This thesis investigates reproducible numerical algorithms~\cite{smith2024reproducible,lamport1994latex}.
"#;
            let ch2 = r#"\chapter{Methodology}
\label{ch:methods}
In this chapter we formalize our solver framework and stability guarantees.
"#;
            write_scaffolded_project(
                target_dir,
                project_name,
                "main.tex",
                spec.engine,
                spec.bib_backend,
                &[
                    ("main.tex", &main_tex),
                    ("chapters/01_introduction.tex", ch1),
                    ("chapters/02_methodology.tex", ch2),
                    ("references.bib", SAMPLE_BIB),
                ],
            )
        }
        "beamer-slides" => {
            let main_tex = format!(
                r#"\documentclass{{beamer}}
\usetheme{{Madrid}}
\usecolortheme{{default}}
\usepackage{{amsmath,amssymb}}
\usepackage{{booktabs}}

\title{{{title}}}
\author{{Presenter Name}}
\institute{{Department of Sciences}}
\date{{\today}}

\begin{{document}}

\begin{{frame}}
  \titlepage
\end{{frame}}

\begin{{frame}}{{Agenda}}
  \tableofcontents
\end{{frame}}

\section{{Motivation}}
\begin{{frame}}{{Research Problem}}
  \begin{{itemize}}
    \item Clear mathematical formulation improves reproducibility~\cite{{smith2024reproducible}}.
    \item Iterative residual bound: $\|r_k\|_2 \le \rho^k \|r_0\|_2$.
  \end{{itemize}}
\end{{frame}}

\section{{References}}
\begin{{frame}}{{References}}
  \bibliographystyle{{plain}}
  \bibliography{{refs}}
\end{{frame}}

\end{{document}}
"#
            );
            write_scaffolded_project(
                target_dir,
                project_name,
                "main.tex",
                spec.engine,
                spec.bib_backend,
                &[("main.tex", &main_tex), ("refs.bib", SAMPLE_BIB)],
            )
        }
        "academic-cv" => {
            let main_tex = format!(
                r#"\documentclass[11pt,a4paper,sans]{{moderncv}}
\moderncvstyle{{classic}}
\moderncvcolor{{blue}}
\usepackage[scale=0.8]{{geometry}}

\name{{Researcher}}{{Name}}
\title{{{title}}}
\email{{researcher@university.edu}}

\begin{{document}}
\makecvtitle

\section{{Education}}
\cventry{{2021--2025}}{{Ph.D. in Computational Science}}{{University Name}}{{City}}{{}}{{Dissertation on numerical reproducibility.}}

\section{{Selected Publications}}
\cvitem{{2024}}{{\textbf{{Reproducible Scientific Typesetting Workflows}}, Journal of Computational Research.}}

\section{{Technical Skills}}
\cvitem{{Languages}}{{Rust, Python, C++, \LaTeX}}

\end{{document}}
"#
            );
            write_scaffolded_project(
                target_dir,
                project_name,
                "main.tex",
                spec.engine,
                spec.bib_backend,
                &[("main.tex", &main_tex)],
            )
        }
        _ => unreachable!(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedTemplateSource {
    DirectZipCandidates(Vec<String>),
    OverleafGalleryPage(String),
}

/// Normalizes an Overleaf, GitHub, GitLab, CTAN, or direct ZIP URL into downloadable archive targets.
pub fn resolve_template_source_url(raw_url: &str) -> Result<ResolvedTemplateSource, ProjectError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(ProjectError::Template(
            "Please enter an Overleaf template URL, GitHub repo URL, or direct ZIP URL.".to_string(),
        ));
    }

    let parsed = Url::parse(trimmed).map_err(|e| {
        ProjectError::Template(format!("Invalid template URL '{trimmed}': {e}"))
    })?;
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return Err(ProjectError::Template(
            "Only http:// and https:// URLs are supported.".to_string(),
        ));
    }

    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let path = parsed.path().trim_end_matches('/');

    // 1. Overleaf /docs?snip_uri=... importer link
    if (host == "www.overleaf.com" || host == "overleaf.com") && path == "/docs" {
        let mut snips: Vec<String> = parsed
            .query_pairs()
            .filter_map(|(k, v)| {
                if k == "snip_uri" || k == "snip_uri[]" {
                    let s = v.trim();
                    if !s.is_empty() {
                        return Some(s.to_string());
                    }
                }
                None
            })
            .collect();
        if !snips.is_empty() {
            let mut resolved = Vec::new();
            for s in snips.drain(..) {
                if let Ok(ResolvedTemplateSource::DirectZipCandidates(cands)) =
                    resolve_template_source_url(&s)
                {
                    resolved.extend(cands);
                }
            }
            if !resolved.is_empty() {
                return Ok(ResolvedTemplateSource::DirectZipCandidates(resolved));
            }
        }
    }

    // 2. Direct ZIP URL
    if path.to_ascii_lowercase().ends_with(".zip") {
        return Ok(ResolvedTemplateSource::DirectZipCandidates(vec![trimmed.to_string()]));
    }

    // 3. GitHub repo URL -> archive ZIP candidates
    if host == "github.com" || host == "www.github.com" {
        let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        if segs.len() >= 2 && !segs[0].is_empty() && !segs[1].is_empty() {
            let owner = segs[0];
            let repo = segs[1].trim_end_matches(".git");
            if segs.len() >= 4 && segs[2] == "tree" {
                let branch = segs[3..].join("/");
                return Ok(ResolvedTemplateSource::DirectZipCandidates(vec![format!(
                    "https://github.com/{owner}/{repo}/archive/refs/heads/{branch}.zip"
                )]));
            }
            return Ok(ResolvedTemplateSource::DirectZipCandidates(vec![
                format!("https://github.com/{owner}/{repo}/archive/refs/heads/main.zip"),
                format!("https://github.com/{owner}/{repo}/archive/refs/heads/master.zip"),
            ]));
        }
    }

    // 4. GitLab repo URL -> archive ZIP
    if host == "gitlab.com" || host == "www.gitlab.com" {
        let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        if segs.len() >= 2 && !segs[0].is_empty() && !segs[1].is_empty() {
            let owner = segs[0];
            let repo = segs[1].trim_end_matches(".git");
            return Ok(ResolvedTemplateSource::DirectZipCandidates(vec![
                format!("https://gitlab.com/{owner}/{repo}/-/archive/main/{repo}-main.zip"),
                format!("https://gitlab.com/{owner}/{repo}/-/archive/master/{repo}-master.zip"),
            ]));
        }
    }

    // 5. Overleaf gallery / template page
    if host == "www.overleaf.com" || host == "overleaf.com" {
        if path.starts_with("/latex/templates/") || path.starts_with("/gallery/") {
            return Ok(ResolvedTemplateSource::OverleafGalleryPage(
                trimmed.to_string(),
            ));
        }
        return Err(ProjectError::Template(
            "Private Overleaf project URLs require browser authentication. Use Menu -> Source (.zip) in Overleaf and import the ZIP here, or paste a public /latex/templates/... URL.".to_string(),
        ));
    }

    Ok(ResolvedTemplateSource::DirectZipCandidates(vec![trimmed.to_string()]))
}

/// Extracts public upstream archive URLs (`snip_uri`, `.zip`, or GitHub links) from Overleaf gallery HTML.
pub fn extract_upstream_zip_candidates_from_html(html: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();

    let push_candidate = |url_str: &str, out: &mut Vec<String>, seen: &mut HashSet<String>| {
        if let Ok(ResolvedTemplateSource::DirectZipCandidates(cands)) =
            resolve_template_source_url(url_str)
        {
            for c in cands {
                if seen.insert(c.clone()) {
                    out.push(c);
                }
            }
        }
    };

    // Prefer explicit Overleaf snip_uri references or direct .zip hrefs first
    let zip_re = Regex::new(r#"https?://[^\s"'<>()\\]+\.zip(?:\?[^\s"'<>()\\]*)?"#).unwrap();
    for m in zip_re.find_iter(html) {
        push_candidate(m.as_str(), &mut candidates, &mut seen);
    }

    let snip_re = Regex::new(r#"https?://(?:www\.)?overleaf\.com/docs\?[^\s"'<>()\\]+"#).unwrap();
    for m in snip_re.find_iter(html) {
        let unescaped = m.as_str().replace("&amp;", "&");
        push_candidate(&unescaped, &mut candidates, &mut seen);
    }

    // Public author GitHub repositories referenced in the template description
    let gh_re = Regex::new(
        r#"https?://github\.com/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)(?:/tree/[A-Za-z0-9_.-]+)?"#,
    )
    .unwrap();
    for cap in gh_re.captures_iter(html) {
        let owner = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        if owner.eq_ignore_ascii_case("overleaf")
            || owner.eq_ignore_ascii_case("writelatex")
            || owner.eq_ignore_ascii_case("topics")
        {
            continue;
        }
        push_candidate(cap.get(0).unwrap().as_str(), &mut candidates, &mut seen);
    }

    candidates
}

fn detect_blocked_or_auth_gate(status: StatusCode, final_url: &str, body: &str) -> Option<String> {
    let lower_url = final_url.to_ascii_lowercase();
    if status == StatusCode::UNAUTHORIZED
        || status == StatusCode::FORBIDDEN
        || lower_url.contains("/login")
        || lower_url.contains("/users/sign_in")
    {
        return Some(
            "Overleaf returned an authentication or anti-bot gate for unauthenticated downloads. Click \"Open on Overleaf\", click \"Open as Template\" -> Menu -> Source (.zip), and import that ZIP with \"Import ZIP\"."
                .to_string(),
        );
    }
    let lower_body = body.to_ascii_lowercase();
    if lower_body.contains("cf-turnstile")
        || lower_body.contains("just a moment")
        || lower_body.contains("verify you are human")
        || lower_body.contains("g-recaptcha")
    {
        return Some(
            "This page is protected by a human-verification check, which cannot be bypassed automatically. Open the template in your browser, download its Source ZIP from Overleaf, and use \"Import ZIP\"."
                .to_string(),
        );
    }
    None
}

struct TempFileCleanup(std::path::PathBuf);

impl Drop for TempFileCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

async fn download_zip_to_temp(
    client: &Client,
    url: &str,
) -> Result<(TempFileCleanup, std::path::PathBuf), ProjectError> {
    let resp = client
        .get(url)
        .timeout(Duration::from_secs(30))
        .header("User-Agent", "LaTeX-Manuscript-Editor/0.1")
        .send()
        .await
        .map_err(|e| ProjectError::Template(format!("Download failed for {url}: {e}")))?;

    if let Some(msg) = detect_blocked_or_auth_gate(resp.status(), resp.url().as_str(), "") {
        return Err(ProjectError::Template(msg));
    }
    if !resp.status().is_success() {
        return Err(ProjectError::Template(format!(
            "HTTP {} while downloading {url}",
            resp.status()
        )));
    }

    if let Some(len) = resp.content_length() {
        if len as usize > MAX_REMOTE_ZIP_BYTES {
            return Err(ProjectError::Template(format!(
                "Remote archive exceeds {} MiB download safety limit",
                MAX_REMOTE_ZIP_BYTES / (1024 * 1024)
            )));
        }
    }

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| ProjectError::Template(format!("Failed reading archive from {url}: {e}")))?;

    if bytes.len() > MAX_REMOTE_ZIP_BYTES {
        return Err(ProjectError::Template(format!(
            "Remote archive exceeds {} MiB download safety limit",
            MAX_REMOTE_ZIP_BYTES / (1024 * 1024)
        )));
    }

    // Verify ZIP magic bytes (PK\x03\x04 or empty ZIP PK\x05\x06) before extraction
    if bytes.len() < 4 || &bytes[..2] != b"PK" {
        return Err(ProjectError::InvalidZip(format!(
            "Response from {url} is not a valid ZIP archive"
        )));
    }

    let mut rnd = [0u8; 8];
    let _ = getrandom::fill(&mut rnd);
    let tmp_name = format!(
        "latex-template-{}-{}.zip",
        std::process::id(),
        u64::from_le_bytes(rnd)
    );
    let tmp_path = std::env::temp_dir().join(tmp_name);
    let mut file = fs::File::create(&tmp_path)?;
    file.write_all(&bytes)?;
    file.flush()?;
    Ok((TempFileCleanup(tmp_path.clone()), tmp_path))
}

/// Imports a template directly from an Overleaf gallery link, GitHub/GitLab repository, or ZIP URL.
pub async fn import_template_from_url(
    raw_url: &str,
    target_dir: &Path,
) -> Result<ProjectSummary, ProjectError> {
    let client = crate::shared_http_client()
        .map_err(|e| ProjectError::Template(format!("HTTP client initialization failed: {e}")))?;

    let zip_candidates = match resolve_template_source_url(raw_url)? {
        ResolvedTemplateSource::DirectZipCandidates(cands) => cands,
        ResolvedTemplateSource::OverleafGalleryPage(page_url) => {
            let resp = client
                .get(&page_url)
                .timeout(Duration::from_secs(30))
                .header("User-Agent", "LaTeX-Manuscript-Editor/0.1")
                .send()
                .await
                .map_err(|e| {
                    ProjectError::Template(format!("Failed to fetch Overleaf page: {e}"))
                })?;
            let status = resp.status();
            let final_url = resp.url().to_string();
            let body = resp.text().await.unwrap_or_default();

            if let Some(msg) = detect_blocked_or_auth_gate(status, &final_url, &body) {
                return Err(ProjectError::Template(msg));
            }
            if !status.is_success() {
                return Err(ProjectError::Template(format!(
                    "Overleaf returned HTTP {status} for {page_url}"
                )));
            }

            let extracted = extract_upstream_zip_candidates_from_html(&body);
            if extracted.is_empty() {
                return Err(ProjectError::Template(
                    "This Overleaf template does not publish a public GitHub/ZIP mirror on its gallery page. Click \"Open on Overleaf\" -> \"Open as Template\" -> Menu -> Download Source (.zip), then import that ZIP here."
                        .to_string(),
                ));
            }
            extracted
        }
    };

    let mut last_err: Option<ProjectError> = None;
    for url in zip_candidates {
        match download_zip_to_temp(&client, &url).await {
            Ok((_guard, tmp_path)) => return import_project_zip(&tmp_path, target_dir),
            Err(err) => last_err = Some(err),
        }
    }

    Err(last_err.unwrap_or_else(|| {
        ProjectError::Template("No downloadable template archive found at that URL.".to_string())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::compile_project;
    use tempfile::tempdir;

    #[test]
    fn catalog_contains_overleaf_matched_templates_and_detects_installed_classes() {
        let items = list_overleaf_template_catalog();
        assert!(items.len() >= 10);
        assert!(items.iter().any(|t| t.id == "elsevier-cas-sc"));
        assert!(items.iter().any(|t| t.id == "ieee-conference"));
        assert!(items.iter().any(|t| t.id == "acm-primary"));
    }

    #[test]
    fn resolves_github_overleaf_snip_uri_and_gallery_urls() {
        assert_eq!(
            resolve_template_source_url("https://github.com/acm-org/acmart").unwrap(),
            ResolvedTemplateSource::DirectZipCandidates(vec![
                "https://github.com/acm-org/acmart/archive/refs/heads/main.zip".to_string(),
                "https://github.com/acm-org/acmart/archive/refs/heads/master.zip".to_string(),
            ])
        );

        assert_eq!(
            resolve_template_source_url(
                "https://www.overleaf.com/docs?snip_uri=https://mirrors.ctan.org/macros/latex/contrib/IEEEtran.zip"
            )
            .unwrap(),
            ResolvedTemplateSource::DirectZipCandidates(vec![
                "https://mirrors.ctan.org/macros/latex/contrib/IEEEtran.zip".to_string()
            ])
        );

        assert_eq!(
            resolve_template_source_url(
                "https://www.overleaf.com/latex/templates/elseviers-cas-latex-single-column-template/hhzpymgmbdxf"
            )
            .unwrap(),
            ResolvedTemplateSource::OverleafGalleryPage(
                "https://www.overleaf.com/latex/templates/elseviers-cas-latex-single-column-template/hhzpymgmbdxf"
                    .to_string()
            )
        );
    }

    #[test]
    fn extracts_upstream_github_and_zip_links_from_overleaf_html() {
        let html = r#"
            <a href="https://github.com/overleaf/overleaf">Ignore Overleaf repo</a>
            <p>Original template repository: <a href="https://github.com/example-lab/neurips-template">GitHub</a></p>
            <a href="https://mirrors.ctan.org/macros/latex/contrib/elsarticle.zip">CTAN ZIP</a>
        "#;
        let extracted = extract_upstream_zip_candidates_from_html(html);
        assert!(extracted.contains(&"https://mirrors.ctan.org/macros/latex/contrib/elsarticle.zip".to_string()));
        assert!(extracted.contains(&"https://github.com/example-lab/neurips-template/archive/refs/heads/main.zip".to_string()));
        assert!(!extracted.iter().any(|u| u.contains("/overleaf/overleaf")));
    }

    #[test]
    fn selected_catalog_templates_compile_cleanly_when_classes_installed() {
        let catalog = list_overleaf_template_catalog();
        for real_id in [
            "generic-manuscript",
            "elsevier-cas-sc",
            "elsevier-cas-dc",
            "elsevier-elsarticle",
            "ieee-conference",
            "ieee-journal",
            "acm-primary",
            "springer-lncs",
            "arxiv-ml-preprint",
            "thesis-multichapter",
            "beamer-slides",
            "academic-cv",
        ] {
            let item = catalog.iter().find(|t| t.id == real_id).unwrap();
            if !item.class_installed {
                continue;
            }
            let proj = tempdir().unwrap();
            let lock_dir = tempdir().unwrap();
            let lock_path = lock_dir.path().join("texlive.lock");

            create_project_from_catalog_template(real_id, proj.path(), "Verification Paper").unwrap();
            let res = compile_project(proj.path(), None, None, &lock_path).unwrap();
            assert!(
                res.success,
                "Expected catalog template {real_id} to compile cleanly. Log:\n{}",
                res.raw_log
            );
            assert!(res.has_pdf);
        }
    }
}
