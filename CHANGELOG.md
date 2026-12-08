# Changelog

All notable changes to **LaTeX Manuscript Editor** (Developed by **Ravi@DIT**) are documented in this file.

## [v0.2.0] - 2026-12-08

### New Features
- **PDF-to-LaTeX Source Sync (SyncTeX + Smart Text Search)**:
  - Enabled `-synctex=1` during TeX compilation (`pdfLaTeX`, `XeLaTeX`, `LuaLaTeX`) to generate `.synctex.gz` alongside compiled PDFs.
  - Added selectable PDF.js `TextLayer` overlays on every rendered PDF page.
  - Double-clicking anywhere on a PDF page or dragging a text selection (`>= 3` characters) resolves the corresponding `.tex` file and line via `synctex edit` (with normalized source text-search fallback across project `.tex` files), switches to that file in Monaco Editor, scrolls to the line, selects the matched text, and highlights the target line.
- **Live Grammar, Spelling & LaTeX Autocomplete While Typing**:
  - Added an inline Monaco completion provider (`quickSuggestions` enabled) that surfaces selectable suggestions as you type and writes the chosen suggestion directly into your LaTeX source on `Enter`, `Tab`, or click:
    - **Grammar & academic style checks**: `a`/`an` article agreement, subject-verb agreement (`there is`/`there are`, `we proposes` → `we propose`, `this results` → `these results`, `results shows` → `results show`), repeated consecutive words, formal non-contraction suggestions (`didn't` → `did not`, `can't` → `cannot`), concise phrasing, and common spelling corrections.
    - **Manuscript-aware LaTeX completions**: project BibTeX citation keys inside `\cite{...}`/`\citep{...}`/`\citet{...}`, manuscript `\label` keys inside `\ref{...}`/`\eqref{...}`, `\begin{...}` environment blocks, and common LaTeX command snippets.
  - Added debounced inline grammar markers and Monaco quick-fix code actions (`Ctrl+.`).
- **Custom Application Icon & Attribution**:
  - Replaced placeholder icons with a custom TeX + AI desktop icon set (`32x32`, `64x64`, `128x128`, `128x128@2x`, `.png`, `.ico`, `.icns`) across Tauri bundles, window titlebar, and web favicon.
  - Added **Developed by Ravi@DIT** attribution in the application status bar, Settings header, package metadata, and documentation.

### Bug Fixes & Performance / Stability Improvements
- **Fixed Background Process, RAM & CPU Persistence After Closing**:
  - Added process-group tracking (`setpgid` + `PR_SET_PDEATHSIG` on Linux, `taskkill /F /T /PID` on Windows) and timeouts (`180s` for LaTeX builds, `300s` for `tlmgr` updates, `10s` for `kpsewhich`/`systemctl`/`schtasks`) via `run_command_managed`.
  - Added explicit `CloseRequested`, `Destroyed`, `ExitRequested`, and `Exit` handlers in `src-tauri` to terminate active child process trees, cancel any pending OAuth loopback listener, run `cleanup_before_exit()`, and exit cleanly.
- **Fixed UI Freeze / Nonresponsiveness During Extended Editing Sessions**:
  - Moved synchronous Tauri commands (`open_project_cmd`, `list_project_files_cmd`, `list_template_catalog_cmd`, `detect_system_tex_cmd`, `setup_app_managed_tex_cmd`, ZIP/PDF I/O, settings) off the main UI event loop thread using `#[tauri::command(async)]`.
  - Eliminated per-keystroke full-document `Array.from(model.getValue())` calls in selection tracking and moved the 1100ms autosave debounce into JS (`monaco_bridge.js`), flushing cleanly on file switch and compile.
  - Replaced the global `.app-shell` `pointermove` listener with an overlay mounted only while resizing panes, and removed per-keystroke IPC calls from the project title input.
  - Replaced base64/JSON PDF IPC transfer with direct binary `tauri::ipc::Response` (`ArrayBuffer`), destroyed prior `PDFDocumentProxy` / `loadingTask` instances, cleared canvas backing stores (`width = 0; height = 0`) on re-render, called `page.cleanup()`, and added `IntersectionObserver` lazy page rendering with main-thread yields.
  - Consolidated `reqwest::Client` construction into a single shared pooled HTTP client and capped returned compiler logs at 256 KiB after parsing diagnostics.

## [v0.1.0] - 2026-12-03
- Initial cross-platform Linux & Windows release featuring multi-file LaTeX editing (Leptos WASM + Monaco + PDF.js), Bubblewrap / TeX-restricted `latexmk` compilation, Overleaf-matched template catalog & URL/ZIP importer, opt-in AI plugins (Ollama, Gemini API/OAuth, OpenAI-Compatible) with strict `SEARCH/REPLACE` hunks, and weekly TeX Live updater CLI.
