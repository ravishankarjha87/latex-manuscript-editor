<div align="center">

# LaTeX Manuscript Editor

**A Linux & Windows, offline-capable LaTeX desktop IDE & AI writing studio for researchers** — *Developed by **Ravi@DIT***

Built with **Rust** · **Tauri v2** · **Leptos (WASM)** · **Monaco Editor** · **PDF.js** · **Bubblewrap**

[![Rust](https://img.shields.io/badge/Rust-Workspace-orange?logo=rust)](#architecture)
[![Tauri v2](https://img.shields.io/badge/Tauri-v2-24C8D8?logo=tauri)](#architecture)
[![Leptos](https://img.shields.io/badge/Frontend-Leptos%20WASM-red)](#project-structure)
[![TeX Sandbox](https://img.shields.io/badge/Compiler-Bubblewrap%20%2B%20no--shell--escape-2ea44f)](#sandboxed-compilation--security)

[Quick Start](#-quick-start) · [Overleaf & Template Library](#-overleaf--academic-template-library) · [AI Assistant](#-on-demand-ai-writing--debug-assistant) · [Architecture](#-architecture) · [Build & Test](#-build-test-and-launch)

</div>

---

## Overview

**LaTeX Manuscript Editor** pairs a local-first multi-file LaTeX IDE with sandboxed `latexmk` compilation, an Overleaf-compatible template library, automatic weekly TeX Live maintenance, and opt-in AI editing plugins (**Ollama**, **Gemini AI**, and **OpenAI-Compatible** endpoints).

Every file edit proposed by the AI uses strict targeted diff hunks (`===SEARCH===` / `===REPLACE===`) and never overwrites your full manuscript without review. When offline or when `AI: OFF` is selected, compiling, PDF previewing, editing, and ZIP/PDF exporting continue working with zero external dependencies.

---

## Key Features

### 📚 Overleaf & Academic Template Library
- **12 Ready-to-Compile Starter Templates** matching popular Overleaf Gallery styles (`generic-manuscript`, `elsevier-cas-sc`, `elsevier-cas-dc`, `elsevier-elsarticle`, `ieee-conference`, `ieee-journal`, `acm-primary`, `springer-lncs`, `arxiv-ml-preprint`, `thesis-multichapter`, `beamer-slides`, `academic-cv`), with automatic `kpsewhich` detection showing whether each `.cls` is ready locally.
- **Direct Overleaf / GitHub / ZIP URL Import**: Paste an `overleaf.com/latex/templates/...` page (resolving public upstream GitHub/CTAN/ZIP mirrors when published), an `overleaf.com/docs?snip_uri=...` link, a GitHub/GitLab repository URL, or a direct `.zip` link.
- **Safe ZIP Roundtrip**: Import and export source `.zip` archives with pre-extraction path traversal, symlink, and archive-size guards.

### 🧠 On-Demand AI Writing & Debug Assistant
- **Active Only When Enabled (`AI: OFF` / `AI: ON`)**: Switch cleanly between **Ollama (Local)**, **Gemini AI** (API key or Google OAuth 2.0 PKCE loopback), and **OpenAI-Compatible** endpoints (LM Studio, vLLM, OpenRouter, OpenAI).
- **Interactive AI Chat Drawer**: Context-aware troubleshooting using active `.tex`/`.bib` files, paper structure outline (`\section`, `\label`, BibTeX keys), and compiler diagnostics.
- **Diagnostics "Fix with AI"**: Click **Fix with AI** next to any build error or warning to propose a minimal hunk patch, preview word-level diffs, and **Approve, Apply & Rebuild PDF**.
- **Strict Hunk Patching & `DATA_LOSS_GUARD`**: Rejects stale selections changed while the AI was generating and prevents snippet suggestions from wiping out surrounding manuscript text.

### ⚡ Sandboxed Compilation, PDF Sync & Live Grammar Assist
- **PDF-to-LaTeX Source Sync (`-synctex=1` + Text Search)**: Double-click anywhere on the rendered PDF or select a passage in the PDF preview to jump directly to and highlight the matching `.tex` file and line in Monaco Editor.
- **Live Grammar & LaTeX Autocomplete**: Inline suggestions while typing cover English grammar/style fixes (`a`/`an`, subject-verb agreement, formal phrasing, common typos), project BibTeX keys (`\cite{...}`), manuscript `\label`s (`\ref{...}` / `\eqref{...}`), and LaTeX environments/commands.
- **Bubblewrap Network & Filesystem Isolation**: Runs `latexmk` (`pdfLaTeX`, `XeLaTeX`, `LuaLaTeX` + `Biber`/`BibTeX`) inside `bwrap --unshare-net` with read-only host TeX Live bindings, writable access scoped strictly to the project directory, and `-no-shell-escape` enforced by default—falling back cleanly to TeX-restricted mode (`openin_any=p`, `openout_any=p`) when user namespaces are disabled.
- **Smart Diagnostics & Process Safety**: Parses clickable `file:line` errors, missing packages (`File '*.sty' not found`), missing fonts, external helper requirements (`pygmentize`, `inkscape`, `gnuplot`, `asy`), and enforces compiler/updater timeouts and process-tree cleanup on window close.
- **Preserved Last-Good PDF**: Failed builds keep the last valid PDF visible in the auto-fit PDF.js preview pane.

See [CHANGELOG.md](CHANGELOG.md) for full release history and version notes.

---

## 🧭 Architecture

```mermaid
flowchart LR
    UI["Frontend (Leptos WASM + Monaco + PDF.js)"] -->|Tauri IPC| IPC["src-tauri Commands"]
    IPC --> PROJ["core::project\n(Safe ZIP, File Tree, Config)"]
    IPC --> TMPL["core::templates\n(Catalog & Overleaf URL/ZIP)"]
    IPC --> COMP["core::compiler\n(bwrap + latexmk + Diagnostics)"]
    IPC --> AI["core::ai\n(Ollama / Gemini / OpenAI Hunks)"]
    COMP <-->|Shared flock| UPD["updater-cli\n(Weekly systemd --user tlmgr)"]
```

---

## 📦 Interactive Setup Guide

<details open>
<summary><strong>1. Prerequisites by OS (Linux & Windows — Click to expand/collapse)</strong></summary>

#### Windows 10 / 11 (Prebuilt `.msi` / `-setup.exe` or Source Build)
- **TeX Distribution (Required for local PDF compilation):** Install [TeX Live for Windows](https://tug.org/texlive/windows.html) (includes `latexmk`, `pdflatex`, `xelatex`, `lualatex`, `biber`, `bibtex`, `tlmgr`) or [MiKTeX](https://miktex.org/) (+ Strawberry Perl for `latexmk`).
- **Source build prerequisites:** Install Visual Studio Build Tools (*Desktop development with C++*), Rust (`rustup-init.exe` + `rustup target add wasm32-unknown-unknown`), `trunk`, and `tauri-cli`, then run `cargo tauri build` inside `src-tauri/`.

#### Rust & WASM Frontend Toolchain (Linux)
```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
rustup target add wasm32-unknown-unknown
cargo install trunk --locked
```

#### Arch Linux
```bash
sudo pacman -S --needed webkit2gtk-4.1 base-devel curl wget file openssl gtk3 \
  libayatana-appindicator librsvg bubblewrap texlive-meta biber
```

#### Ubuntu / Debian
```bash
sudo apt update
sudo apt install -y libwebkit2gtk-4.1-dev build-essential curl wget file libxdo-dev \
  libssl-dev libayatana-appindicator3-dev librsvg2-dev bubblewrap texlive-full biber
```

#### Fedora
```bash
sudo dnf install -y webkit2gtk4.1-devel openssl-devel curl wget file \
  libappindicator-gtk3-devel librsvg2-devel bubblewrap texlive-scheme-full biber
sudo dnf group install -y "C Development Tools and Libraries"
```

</details>

<details>
<summary><strong>2. Overleaf & Academic Template Catalog Reference</strong></summary>

| Template ID | Venue / Purpose | Document Class | Default Engine | Bibliography |
| :--- | :--- | :--- | :--- | :--- |
| `generic-manuscript` | Modular Multi-File Starter | `styles/phdpaper` (`article`) | `pdfLaTeX` | `Biber` |
| `elsevier-cas-sc` | Elsevier CAS Single-Column | `cas-sc` | `pdfLaTeX` | `BibTeX` (`cas-model2-names`) |
| `elsevier-cas-dc` | Elsevier CAS Double-Column | `cas-dc` | `pdfLaTeX` | `BibTeX` (`cas-model2-names`) |
| `elsevier-elsarticle` | Elsevier Submission Standard | `elsarticle` | `pdfLaTeX` | `BibTeX` (`elsarticle-num`) |
| `ieee-conference` | IEEE Conference Proceedings | `IEEEtran` (`conference`) | `pdfLaTeX` | `BibTeX` (`IEEEtran`) |
| `ieee-journal` | IEEE Transactions Journal | `IEEEtran` (`journal`) | `pdfLaTeX` | `BibTeX` (`IEEEtran`) |
| `acm-primary` | ACM SIGCONF / Primary Article | `acmart` | `pdfLaTeX` | `BibTeX` (`ACM-Reference-Format`) |
| `springer-lncs` | Springer LNCS Proceedings | `llncs` | `pdfLaTeX` | `BibTeX` (`splncs04`) |
| `arxiv-ml-preprint` | arXiv / ML Technical Preprint | `article` + `natbib` | `pdfLaTeX` | `BibTeX` (`plainnat`) |
| `thesis-multichapter` | PhD / Master's Dissertation | `report` (`chapters/`) | `pdfLaTeX` | `Biber` |
| `beamer-slides` | Academic Presentation Slides | `beamer` (`Madrid`) | `pdfLaTeX` | `BibTeX` |
| `academic-cv` | Academic Curriculum Vitae | `moderncv` (`classic`) | `pdfLaTeX` | `BibTeX` |

</details>

<details>
<summary><strong>3. AI Plugin Configuration (Ollama, Gemini API / OAuth, OpenAI-Compatible)</strong></summary>

- **Ollama (Free Local Models)**:
  ```bash
  curl -fsSL https://ollama.com/install.sh | sh
  ollama serve &
  ollama pull llama3.1:8b
  ```
- **Gemini AI (Cloud)**:
  - **API Key**: Open **Settings → Gemini AI → Get Free API Key**, create a key in Google AI Studio, and paste it (or export `GEMINI_API_KEY`).
  - **Google OAuth 2.0 PKCE**: Enter your Google Cloud Desktop OAuth Client ID in **Settings → Gemini AI** and click **Sign in with Google** to complete localhost loopback sign-in with automatic token refresh.
- **OpenAI-Compatible**: Point Base URL to `http://127.0.0.1:1234/v1` (LM Studio) or any OpenAI-compatible API in **Settings**.

</details>

<details>
<summary><strong>4. Project Structure</strong></summary>

```text
.
├── crates/
│   ├── shared/          # Shared IPC/domain models (ProjectConfig, Diagnostics, AI, Templates)
│   ├── core/            # Compiler sandbox, Overleaf/ZIP template importer, AI plugins, updater
│   └── updater-cli/     # Standalone weekly TeX Live updater binary (systemd --user / Windows Task Scheduler)
├── frontend/            # Leptos (WASM CSR) UI + locally bundled Monaco Editor & PDF.js
├── src-tauri/           # Tauri v2 desktop host & IPC commands
└── sample_manuscript/   # Ready-to-compile multi-file manuscript with vector figure & bibliography
```

</details>

<details>
<summary><strong>5. Running on Windows (Installers, Portable ZIP & Runtime Behavior)</strong></summary>

#### Installing & Launching
1. Download from the GitHub **Releases** page:
   - **Installer (`*-setup.exe` or `*.msi`)**: Double-click to install and launch **LaTeX Manuscript Editor** from the Start Menu.
   - **Portable ZIP (`latex-manuscript-editor-v*-windows-x86_64.zip`)**: Extract anywhere and run `latex-manuscript-editor.exe` (keep `latex-manuscript-updater.exe` in the same folder).
2. Ensure **TeX Live for Windows** (recommended) or **MiKTeX** (+ Strawberry Perl for `latexmk`) is installed and on `%PATH%`. Windows 10/11 includes **Microsoft Edge WebView2** out of the box.

#### Windows Paths & Behavior
- **Settings**: `%APPDATA%\latex-manuscript-editor\settings.json`
- **Lock & App Data**: `%LOCALAPPDATA%\latex-manuscript-editor\texlive.lock`
- **Default Manuscripts Folder**: `%USERPROFILE%\Documents\LaTeX-Manuscripts`
- **Compiler Isolation**: Uses `TeX-restricted` mode (`openin_any = p`, `openout_any = p`, `-no-shell-escape`, stripped network proxy environment variables, and hidden background console windows via `CREATE_NO_WINDOW`).
- **Scheduled TeX Live Updates**: Registering weekly updates in **Settings** configures Windows Task Scheduler (`schtasks`) for `latex-manuscript-updater.exe` with `bin\windows\tlmgr.bat`.

</details>

---

## 🚀 Build, Test, and Launch

#### Linux
```bash
# 1. Build the Leptos + Monaco + PDF.js frontend bundle into dist/
trunk build --config frontend/Trunk.toml --release

# 2. Run the full workspace test suite (core unit tests + workflow integration tests)
cargo test --workspace

# 3. Build optimized release binaries (desktop editor + updater CLI)
cargo build --workspace --release

# 4. Launch the desktop application
./target/release/latex-manuscript-editor
```

#### Windows (PowerShell — Building Installers from Source)
```powershell
rustup target add wasm32-unknown-unknown
cargo install trunk tauri-cli --locked
cargo build --release -p latex_manuscript_updater
cd src-tauri
cargo tauri build
```
*(Generated `.msi` and `-setup.exe` installers appear under `target\release\bundle\`.)*

---

## ✅ Interactive First-Run Verification Checklist

- [ ] Click **Template Library** in the toolbar and verify your preferred venue template compiles cleanly.
- [ ] Switch **Engine** (`pdfLaTeX` / `XeLaTeX` / `LuaLaTeX`) and **Bib** (`Biber` / `BibTeX`) to match your manuscript.
- [ ] Click **Compile** and confirm the status bar reports `bubblewrap` (or `TeX-restricted`) isolation with live PDF preview.
- [ ] Toggle **AI: ON**, select a provider in **Settings**, and test **AI Chat** or **Fix with AI** on a build diagnostic.
- [ ] Optionally enable per-user TeX Live & weekly `systemd --user` (Linux) / Task Scheduler (Windows) updates in **Settings**.
