use chrono::{Duration, Utc};
use latex_manuscript_core::{
    apply_edit_if_selection_unchanged, apply_patch_hunks, check_ai_provider_status,
    check_ollama_status, compile_project, configure_app_managed_tex,
    create_project_from_catalog_template, create_project_from_template,
    ensure_valid_gemini_oauth_token, export_compiled_pdf, export_project_zip, import_project_zip,
    import_template_from_url, list_overleaf_template_catalog, read_project_file,
    register_user_scheduler, resolve_template_source_url, run_ai_assist,
    run_ai_assist_with_plugin, run_ai_chat_with_plugin, set_compiler_options,
    start_gemini_oauth_login_with_launcher, write_project_file, AiError, AiPluginConfig, AppPaths,
    TexLockGuard,
};
use latex_manuscript_shared::{
    AiActionKind, AiChatRequest, AiProviderKind, AiRequest, BibBackend, DiffKind, GeminiAuthMode,
    ProjectFileContext, TexEngine, UpdateOutcome,
};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use tempfile::tempdir;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

fn workspace_sample_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("sample_manuscript")
}

fn create_zip_from_dir(src_dir: &Path, zip_path: &Path) {
    let file = fs::File::create(zip_path).unwrap();
    let mut writer = ZipWriter::new(file);
    let opts = SimpleFileOptions::default();
    for entry in walkdir::WalkDir::new(src_dir).min_depth(1).into_iter().flatten() {
        let p = entry.path();
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = p
            .strip_prefix(src_dir)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        writer.start_file(&rel, opts).unwrap();
        writer.write_all(&fs::read(p).unwrap()).unwrap();
    }
    writer.finish().unwrap();
}

fn spawn_mock_ollama_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream_res in listener.incoming().take(6) {
            let Ok(mut stream) = stream_res else { break };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);

            let (status, body) = if req.starts_with("GET /api/tags") {
                (
                    "200 OK",
                    r#"{"models":[{"name":"llama3.1:8b"},{"name":"qwen2.5:7b"}]}"#.to_string(),
                )
            } else if req.starts_with("POST /api/generate") {
                if req.contains("Reviewer comment:") {
                    (
                        "200 OK",
                        serde_json::json!({
                            "response": "===PROPOSED_EDIT===\nScientific writing in {\\LaTeX} benefits from modular section files, explicit mathematical notation, and verified bibliographic citations~\\cite{knuth1984texbook,lamport1994latex}. Across mesh refinements, deterministic stopping criteria prevent premature termination~\\cite{trefethen1997numerical}.\n===REVIEWER_RESPONSE===\nWe thank the reviewer for this suggestion and clarified the role of deterministic stopping criteria across mesh refinements while preserving all citations."
                        })
                        .to_string(),
                    )
                } else {
                    (
                        "200 OK",
                        serde_json::json!({
                            "response": "Scientific writing in {\\LaTeX} benefits from modular section files, clear mathematical notation, and verified citations~\\cite{knuth1984texbook,lamport1994latex}. Deterministic stopping criteria prevent premature termination across mesh refinements~\\cite{trefethen1997numerical}."
                        })
                        .to_string(),
                    )
                }
            } else {
                ("404 Not Found", "{}".to_string())
            };

            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn end_to_end_import_ai_diff_compile_and_export_workflow() {
    let tmp = tempdir().unwrap();
    let sample_zip = tmp.path().join("sample_manuscript.zip");
    create_zip_from_dir(&workspace_sample_dir(), &sample_zip);

    // 1. Import ZIP project
    let project_dir = tmp.path().join("imported_project");
    let summary = import_project_zip(&sample_zip, &project_dir).unwrap();
    assert_eq!(summary.config.main_file, "main.tex");
    assert!(summary.files.iter().any(|f| f.path == "styles/phdpaper.cls"));
    assert!(summary.files.iter().any(|f| f.path == "bibliography/references.bib"));

    // 2. Verify Ollama offline status is graceful and non-blocking
    let offline_status = check_ollama_status("http://127.0.0.1:1").await;
    assert!(!offline_status.connected);

    // 3. Connect to local mock Ollama, select model, revise passage, inspect diff, verify selection guard
    let ollama_url = spawn_mock_ollama_server();
    let online_status = check_ollama_status(&ollama_url).await;
    assert!(online_status.connected);
    assert!(online_status.models.contains(&"llama3.1:8b".to_string()));

    let intro_rel = "sections/introduction.tex";
    let intro_orig = read_project_file(&project_dir, intro_rel).unwrap();
    let target_passage = "Scientific writing in {\\LaTeX} benefits from modular section files, explicit mathematical notation, and verified bibliographic citations~\\cite{knuth1984texbook,lamport1994latex}. In computational studies, deterministic stopping criteria prevent premature termination across mesh refinements~\\cite{trefethen1997numerical}.";
    let byte_start = intro_orig.find(target_passage).unwrap();
    let char_start = intro_orig[..byte_start].chars().count();
    let char_end = char_start + target_passage.chars().count();

    let ai_req = AiRequest {
        provider: AiProviderKind::Ollama,
        model: "llama3.1:8b".to_string(),
        action: AiActionKind::ImproveClarity,
        selected_text: target_passage.to_string(),
        custom_instruction: None,
        notes_or_results: None,
        reviewer_comment: None,
        file_path: Some(intro_rel.to_string()),
        start_offset: Some(char_start),
        end_offset: Some(char_end),
    };
    let ai_resp = run_ai_assist(&ollama_url, &ai_req).await.unwrap();
    assert!(ai_resp.diff.iter().any(|s| s.kind == DiffKind::Insert));
    assert!(ai_resp.proposed_text.contains("\\cite{knuth1984texbook,lamport1994latex}"));

    // Verify selection-changed guard refuses silent overwrite if user edited the range
    let drifted_doc = intro_orig.replace("explicit mathematical", "formal mathematical");
    let guard_err = apply_edit_if_selection_unchanged(
        &drifted_doc,
        char_start,
        char_end,
        target_passage,
        &ai_resp.proposed_text,
    );
    assert!(matches!(guard_err, Err(AiError::SelectionChanged)));

    // Apply accepted edit to original unchanged document and persist
    let updated_intro = apply_edit_if_selection_unchanged(
        &intro_orig,
        char_start,
        char_end,
        target_passage,
        &ai_resp.proposed_text,
    )
    .unwrap();
    write_project_file(&project_dir, intro_rel, &updated_intro).unwrap();

    // Also test ReviewerRevision returns separate draft response
    let rev_req = AiRequest {
        provider: AiProviderKind::Ollama,
        model: "llama3.1:8b".to_string(),
        action: AiActionKind::ReviewerRevision,
        selected_text: target_passage.to_string(),
        custom_instruction: None,
        notes_or_results: None,
        reviewer_comment: Some("Clarify stopping criteria.".to_string()),
        file_path: Some(intro_rel.to_string()),
        start_offset: Some(char_start),
        end_offset: Some(char_end),
    };
    let rev_resp = run_ai_assist(&ollama_url, &rev_req).await.unwrap();
    assert!(rev_resp.reviewer_response.is_some());

    // 4. Compile with real latexmk + pdflatex + biber
    let lock_path = tmp.path().join("texlive.lock");
    let compile_res = compile_project(&project_dir, None, None, &lock_path).unwrap();
    assert!(
        compile_res.success,
        "pdflatex+biber compile failed:\n{}",
        compile_res.raw_log
    );
    assert!(compile_res.pdf_updated);
    assert!(!compile_res.shell_escape_enabled);

    // Verify XeLaTeX compilation also works on multi-file manuscript
    set_compiler_options(&project_dir, TexEngine::XeLaTeX, BibBackend::Biber).unwrap();
    let xe_res = compile_project(&project_dir, None, None, &lock_path).unwrap();
    assert!(xe_res.success, "xelatex compile failed:\n{}", xe_res.raw_log);

    // Verify LuaLaTeX compilation also works without false-positive diagnostics
    set_compiler_options(&project_dir, TexEngine::LuaLaTeX, BibBackend::Biber).unwrap();
    let lua_res = compile_project(&project_dir, None, None, &lock_path).unwrap();
    assert!(lua_res.success, "lualatex compile failed:\n{}", lua_res.raw_log);
    assert!(
        lua_res.diagnostics.is_empty(),
        "Expected zero false-positive diagnostics on clean lualatex compile, got: {:?}",
        lua_res.diagnostics
    );

    // 5. Export source ZIP and compiled PDF
    let exported_zip = tmp.path().join("exported_manuscript.zip");
    let exported_pdf = tmp.path().join("exported_manuscript.pdf");
    export_project_zip(&project_dir, &exported_zip).unwrap();
    export_compiled_pdf(&project_dir, &exported_pdf).unwrap();

    let pdf_bytes = fs::read(&exported_pdf).unwrap();
    assert!(pdf_bytes.starts_with(b"%PDF-"));
    assert!(pdf_bytes.len() > 5000);

    let zip_file = fs::File::open(&exported_zip).unwrap();
    let archive = zip::ZipArchive::new(zip_file).unwrap();
    let names: Vec<String> = archive.file_names().map(|s| s.to_string()).collect();
    assert!(names.contains(&"main.tex".to_string()));
    assert!(names.contains(&"styles/phdpaper.cls".to_string()));
    assert!(names.contains(&"figures/convergence.pdf".to_string()));
    assert!(!names.iter().any(|n| n.ends_with(".aux") || n.ends_with(".log")));
}

fn resolve_updater_bin() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let target_debug = exe.parent().unwrap().parent().unwrap();
    let candidate = target_debug.join("latex-manuscript-updater");
    if !candidate.is_file() {
        let status = Command::new("cargo")
            .args(["build", "-p", "latex_manuscript_updater"])
            .status()
            .unwrap();
        assert!(status.success(), "Failed to build latex-manuscript-updater");
    }
    candidate
}

#[cfg(unix)]
#[test]
fn external_updater_cli_handles_deferred_build_missed_run_failure_and_upgrade() {
    let updater_bin = resolve_updater_bin();
    let tmp = tempdir().unwrap();
    let paths = AppPaths::from_roots(
        tmp.path().join("config"),
        tmp.path().join("data"),
        tmp.path().join("systemd-user"),
    );

    // Create isolated project folder to verify updater NEVER touches project files
    let proj_dir = tmp.path().join("user_manuscript");
    fs::create_dir_all(&proj_dir).unwrap();
    let local_sty = proj_dir.join("localpkg.sty");
    fs::write(&local_sty, "% user local package").unwrap();

    // Create mock executable tlmgr inside managed TL directory
    let managed_tl = paths.default_managed_texlive_dir();
    let bin_dir = managed_tl.join("bin/x86_64-linux");
    fs::create_dir_all(&bin_dir).unwrap();
    let mock_tlmgr = bin_dir.join("tlmgr");
    let state_file = tmp.path().join("tlmgr_mode.txt");
    let marker_file = tmp.path().join("tlmgr_invoked.log");

    let script = format!(
        "#!/usr/bin/env bash\n\
         echo \"$PWD|$*\" >> \"{}\"\n\
         MODE=$(cat \"{}\" 2>/dev/null || echo ok)\n\
         if [ \"$MODE\" = \"fail\" ]; then\n\
           echo \"tlmgr: mirror unreachable\" >&2\n\
           exit 1\n\
         elif [ \"$MODE\" = \"upgrade\" ]; then\n\
           echo \"tlmgr: Remote repository is newer than local (2025 < 2026). Run upgrade-tl.\" >&2\n\
           exit 1\n\
         else\n\
           echo \"tlmgr: updated amsmath hyperref\"\n\
           exit 0\n\
         fi\n",
        marker_file.display(),
        state_file.display()
    );
    fs::write(&mock_tlmgr, script).unwrap();
    fs::set_permissions(&mock_tlmgr, fs::Permissions::from_mode(0o755)).unwrap();

    // Configure app-managed TL & short 5s test interval, with first run in the past (missed run!)
    let t_past = Utc::now() - Duration::seconds(30);
    let mut settings = configure_app_managed_tex(
        &paths,
        Some(&managed_tl.to_string_lossy()),
        Some("https://mirror.example.org/tlnet"),
        t_past,
    )
    .unwrap();
    settings.scheduler.interval_seconds = 5;
    settings.scheduler.next_scheduled_update = Some((Utc::now() - Duration::seconds(10)).to_rfc3339());
    latex_manuscript_core::save_settings(&paths, &settings).unwrap();
    register_user_scheduler(&paths, &updater_bin, 5, false).unwrap();

    // 1. Active build holds lock -> separate updater process must DEFER!
    let build_guard = TexLockGuard::acquire_build(&paths.lock_path).unwrap();
    let out1 = Command::new(&updater_bin)
        .args([
            "--config-dir",
            &paths.config_dir.to_string_lossy(),
            "--data-dir",
            &paths.data_dir.to_string_lossy(),
            "--systemd-dir",
            &paths.systemd_user_dir.to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(out1.status.success());
    assert!(!marker_file.exists(), "tlmgr must not execute while build lock is active");
    let s1 = latex_manuscript_core::load_settings(&paths).unwrap();
    assert_eq!(s1.update_log[0].outcome, UpdateOutcome::DeferredBuildRunning);
    drop(build_guard);

    // 2. Missed-run catch-up with editor closed -> separate updater process executes tlmgr!
    fs::write(&state_file, "ok").unwrap();
    let out2 = Command::new(&updater_bin)
        .args([
            "--config-dir",
            &paths.config_dir.to_string_lossy(),
            "--data-dir",
            &paths.data_dir.to_string_lossy(),
            "--systemd-dir",
            &paths.systemd_user_dir.to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(out2.status.success());
    let invoked = fs::read_to_string(&marker_file).unwrap();
    assert!(invoked.contains(&managed_tl.to_string_lossy().to_string()));
    assert!(invoked.contains("update --self --all"));
    let s2 = latex_manuscript_core::load_settings(&paths).unwrap();
    assert_eq!(s2.update_log[0].outcome, UpdateOutcome::Success);
    assert!(s2.scheduler.last_successful_update.is_some());

    // 3. Failed update path -> logs error & schedules retry_after
    fs::write(&state_file, "fail").unwrap();
    let out3 = Command::new(&updater_bin)
        .args([
            "--now",
            "--config-dir",
            &paths.config_dir.to_string_lossy(),
            "--data-dir",
            &paths.data_dir.to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(out3.status.success());
    let s3 = latex_manuscript_core::load_settings(&paths).unwrap();
    assert_eq!(s3.update_log[0].outcome, UpdateOutcome::Failed);
    assert!(s3.scheduler.retry_after.is_some());

    // 4. Distribution upgrade notice path
    fs::write(&state_file, "upgrade").unwrap();
    let out4 = Command::new(&updater_bin)
        .args([
            "--now",
            "--config-dir",
            &paths.config_dir.to_string_lossy(),
            "--data-dir",
            &paths.data_dir.to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(out4.status.success());
    let s4 = latex_manuscript_core::load_settings(&paths).unwrap();
    assert_eq!(s4.update_log[0].outcome, UpdateOutcome::UpgradeRequired);
    assert!(s4.distribution_upgrade_notice.is_some());

    // Project-local file remained untouched throughout all update cycles
    assert_eq!(fs::read_to_string(&local_sty).unwrap(), "% user local package");
}

#[test]
fn real_compiler_enforces_no_shell_escape_and_supports_bibtex() {
    let tmp = tempdir().unwrap();
    let proj = tmp.path().join("bibtex_proj");
    fs::create_dir_all(&proj).unwrap();

    let bib = r#"@article{einstein1905,
  author = {Albert Einstein},
  title = {On the Electrodynamics of Moving Bodies},
  journal = {Annalen der Physik},
  year = {1905}
}"#;
    let tex = r#"\documentclass{article}
\begin{document}
See~\cite{einstein1905}.
\bibliographystyle{plain}
\bibliography{refs}
\end{document}
"#;
    fs::write(proj.join("refs.bib"), bib).unwrap();
    fs::write(proj.join("main.tex"), tex).unwrap();

    let lock_path = tmp.path().join("texlive.lock");
    set_compiler_options(&proj, TexEngine::PdfLaTeX, BibBackend::BibTeX).unwrap();
    let res = compile_project(&proj, None, None, &lock_path).unwrap();
    assert!(res.success, "BibTeX compile failed:\n{}", res.raw_log);
    assert!(!res.shell_escape_enabled);

    // Verify shell escape cannot execute commands
    let marker = tmp.path().join("pwned.txt");
    let evil_tex = format!(
        r#"\documentclass{{article}}
\immediate\write18{{touch {}}}
\begin{{document}}
Hello.
\end{{document}}
"#,
        marker.display()
    );
    fs::write(proj.join("main.tex"), evil_tex).unwrap();
    let _ = compile_project(&proj, None, None, &lock_path).unwrap();
    assert!(
        !marker.exists(),
        "shell escape must be disabled by default and never execute write18"
    );
}

fn spawn_mock_gemini_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream_res in listener.incoming().take(4) {
            let Ok(mut stream) = stream_res else { break };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let lower = req.to_ascii_lowercase();
            assert!(
                lower.contains("x-goog-api-key: test-gemini-key"),
                "Expected x-goog-api-key header in Gemini request: {req}"
            );

            let (status, body) = if req.starts_with("GET /v1beta/models") {
                (
                    "200 OK",
                    serde_json::json!({
                        "models": [
                            {
                                "name": "models/gemini-2.5-flash",
                                "supportedGenerationMethods": ["generateContent"]
                            },
                            {
                                "name": "models/gemini-2.5-pro",
                                "supportedGenerationMethods": ["generateContent"]
                            },
                            {
                                "name": "models/text-embedding-004",
                                "supportedGenerationMethods": ["embedContent"]
                            }
                        ]
                    })
                    .to_string(),
                )
            } else if req.starts_with("POST /v1beta/models/gemini-2.5-flash:generateContent") {
                (
                    "200 OK",
                    serde_json::json!({
                        "candidates": [{
                            "content": {
                                "parts": [{
                                    "text": "===PROPOSED_EDIT===\nAcross five benchmark meshes, the measured contraction factor remained $\\rho = 0.42 \\pm 0.03$~\\cite{trefethen1997numerical}.\n===REVIEWER_RESPONSE===\nWe clarified the benchmark mesh count and preserved the contraction factor confidence interval."
                                }]
                            }
                        }]
                    })
                    .to_string(),
                )
            } else {
                ("404 Not Found", "{}".to_string())
            };

            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn gemini_ai_plugin_works_independently_of_ollama() {
    let gemini_url = spawn_mock_gemini_server();
    // Point Ollama to an offline port to prove Gemini works completely independently
    let cfg = AiPluginConfig {
        ollama_url: "http://127.0.0.1:1".to_string(),
        gemini_base_url: gemini_url,
        gemini_api_key: "test-gemini-key".to_string(),
        ..Default::default()
    };

    let ollama_st = check_ai_provider_status(AiProviderKind::Ollama, &cfg).await;
    assert!(!ollama_st.connected);

    let gemini_st = check_ai_provider_status(AiProviderKind::Gemini, &cfg).await;
    assert!(gemini_st.connected);
    assert_eq!(
        gemini_st.models,
        vec!["gemini-2.5-flash".to_string(), "gemini-2.5-pro".to_string()]
    );

    let orig = "The measured contraction factor was $\\rho = 0.42 \\pm 0.03$~\\cite{trefethen1997numerical}.";
    let req = AiRequest {
        provider: AiProviderKind::Gemini,
        model: "gemini-2.5-flash".to_string(),
        action: AiActionKind::ReviewerRevision,
        selected_text: orig.to_string(),
        custom_instruction: None,
        notes_or_results: None,
        reviewer_comment: Some("Specify how many benchmark meshes were evaluated.".to_string()),
        file_path: Some("sections/results.tex".to_string()),
        start_offset: Some(0),
        end_offset: Some(orig.chars().count()),
    };

    let resp = run_ai_assist_with_plugin(&cfg, &req).await.unwrap();
    assert_eq!(resp.provider, AiProviderKind::Gemini);
    assert_eq!(resp.model_used, "gemini-2.5-flash");
    assert!(resp.proposed_text.contains("five benchmark meshes"));
    assert!(resp.proposed_text.contains("\\cite{trefethen1997numerical}"));
    assert!(resp
        .reviewer_response
        .as_deref()
        .unwrap_or("")
        .contains("benchmark mesh count"));
    assert!(resp.diff.iter().any(|d| d.kind == DiffKind::Insert));
}

#[tokio::test]
async fn gemini_oauth_pkce_login_refresh_and_openai_compatible_plugin_work() {
    // 1. Mock OAuth token + Gemini Bearer API + OpenAI-compatible server
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");

    thread::spawn(move || {
        for stream_res in listener.incoming().take(6) {
            let Ok(mut stream) = stream_res else { break };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);

            let (status, body) = if req.starts_with("POST /token") {
                if req.contains("grant_type=refresh_token") {
                    (
                        "200 OK",
                        r#"{"access_token":"refreshed-oauth-token","expires_in":3600}"#.to_string(),
                    )
                } else {
                    (
                        "200 OK",
                        r#"{"access_token":"initial-oauth-token","refresh_token":"mock-refresh-tok","expires_in":3600}"#.to_string(),
                    )
                }
            } else if req.starts_with("POST /v1beta/models/gemini-2.5-flash:generateContent") {
                assert!(
                    req.contains("Authorization: Bearer refreshed-oauth-token")
                        || req.contains("authorization: Bearer refreshed-oauth-token"),
                    "Expected Bearer OAuth token in Gemini request: {req}"
                );
                (
                    "200 OK",
                    serde_json::json!({
                        "candidates": [{ "content": { "parts": [{ "text": "Refined via OAuth." }] } }]
                    })
                    .to_string(),
                )
            } else if req.starts_with("GET /v1/models") {
                (
                    "200 OK",
                    r#"{"data":[{"id":"local-llama-3.1"}]}"#.to_string(),
                )
            } else if req.starts_with("POST /v1/chat/completions") {
                (
                    "200 OK",
                    r#"{"choices":[{"message":{"content":"Refined via OpenAI-compatible."}}]}"#.to_string(),
                )
            } else {
                ("404 Not Found", "{}".to_string())
            };

            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let tmp = tempdir().unwrap();
    let paths = AppPaths::from_roots(
        tmp.path().join("cfg"),
        tmp.path().join("data"),
        tmp.path().join("sysd"),
    );

    // Run full PKCE loopback flow with simulated browser redirect
    let mut settings = start_gemini_oauth_login_with_launcher(
        &paths,
        "mock-client-id",
        "",
        &format!("{base_url}/auth"),
        &format!("{base_url}/token"),
        |auth_url| {
            let parsed = url::Url::parse(auth_url).map_err(|e| e.to_string())?;
            let mut redirect = None;
            let mut state = None;
            for (k, v) in parsed.query_pairs() {
                if k == "redirect_uri" {
                    redirect = Some(v.into_owned());
                } else if k == "state" {
                    state = Some(v.into_owned());
                }
            }
            let cb_url = format!(
                "{}?code=mock-auth-code&state={}",
                redirect.unwrap(),
                state.unwrap()
            );
            thread::spawn(move || {
                let parsed_cb = url::Url::parse(&cb_url).unwrap();
                let port = parsed_cb.port().unwrap();
                let path_q = format!(
                    "{}?{}",
                    parsed_cb.path(),
                    parsed_cb.query().unwrap_or("")
                );
                let mut sock = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
                let req = format!("GET {path_q} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
                let _ = sock.write_all(req.as_bytes());
            });
            Ok(())
        },
    )
    .await
    .unwrap();

    assert_eq!(settings.gemini_auth_mode, GeminiAuthMode::OAuthDesktop);
    assert_eq!(settings.gemini_oauth_access_token, "initial-oauth-token");
    assert_eq!(settings.gemini_oauth_refresh_token, "mock-refresh-tok");

    // Simulate token near expiry and verify automatic refresh + Gemini call
    settings.gemini_base_url = base_url.clone();
    settings.gemini_oauth_expires_at = Some((Utc::now() - Duration::seconds(10)).to_rfc3339());
    let fresh_tok = ensure_valid_gemini_oauth_token(Some(&paths), &mut settings)
        .await
        .unwrap();
    assert_eq!(fresh_tok, "refreshed-oauth-token");

    let cfg = AiPluginConfig {
        ollama_url: "http://127.0.0.1:1".to_string(),
        gemini_auth_mode: GeminiAuthMode::OAuthDesktop,
        gemini_base_url: base_url.clone(),
        gemini_api_key: String::new(),
        gemini_oauth_access_token: fresh_tok,
        openai_base_url: format!("{base_url}/v1"),
        openai_api_key: String::new(),
    };

    let gemini_oauth_resp = run_ai_assist_with_plugin(
        &cfg,
        &AiRequest {
            provider: AiProviderKind::Gemini,
            model: "gemini-2.5-flash".to_string(),
            action: AiActionKind::Proofread,
            selected_text: "Original text.".to_string(),
            custom_instruction: None,
            notes_or_results: None,
            reviewer_comment: None,
            file_path: None,
            start_offset: Some(0),
            end_offset: Some(14),
        },
    )
    .await
    .unwrap();
    assert_eq!(gemini_oauth_resp.proposed_text, "Refined via OAuth.");

    // Verify OpenAI-compatible plugin (/v1/models + /v1/chat/completions)
    let openai_st = check_ai_provider_status(AiProviderKind::OpenAiCompatible, &cfg).await;
    assert!(openai_st.connected);
    assert_eq!(openai_st.models, vec!["local-llama-3.1".to_string()]);

    let openai_resp = run_ai_assist_with_plugin(
        &cfg,
        &AiRequest {
            provider: AiProviderKind::OpenAiCompatible,
            model: "local-llama-3.1".to_string(),
            action: AiActionKind::Proofread,
            selected_text: "Original text.".to_string(),
            custom_instruction: None,
            notes_or_results: None,
            reviewer_comment: None,
            file_path: None,
            start_offset: Some(0),
            end_offset: Some(14),
        },
    )
    .await
    .unwrap();
    assert_eq!(openai_resp.proposed_text, "Refined via OpenAI-compatible.");
}

#[tokio::test]
async fn ai_chat_diagnoses_build_error_proposes_fix_and_rebuilds_after_approval() {
    let tmp = tempdir().unwrap();
    let proj_dir = tmp.path().join("broken_proj");
    let lock_path = tmp.path().join("texlive.lock");
    create_project_from_template(&proj_dir, "Build Fix Test").unwrap();

    // Introduce a real LaTeX build failure in sections/introduction.tex
    let intro_rel = "sections/introduction.tex";
    let clean_intro = read_project_file(&proj_dir, intro_rel).unwrap();
    let broken_intro = format!("{clean_intro}\n\\undefinedmacrohere{{oops}}\n");
    write_project_file(&proj_dir, intro_rel, &broken_intro).unwrap();

    let fail_res = compile_project(&proj_dir, None, None, &lock_path).unwrap();
    assert!(!fail_res.success);
    assert!(!fail_res.diagnostics.is_empty());

    // Mock Gemini returning a targeted SEARCH/REPLACE hunk fixing ONLY the broken line
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 16384];
            let _ = stream.read(&mut buf);
            let reply_text = "The build failed because `\\undefinedmacrohere` is not defined.\n\n\
===FILE_EDIT: sections/introduction.tex===\n\
===SUMMARY: Remove only the undefined \\undefinedmacrohere line===\n\
===SEARCH===\n\
\\undefinedmacrohere{oops}\n\
===REPLACE===\n\
% Fixed undefined macro\n\
===END_FILE_EDIT===";
            let body = serde_json::json!({
                "candidates": [{ "content": { "parts": [{ "text": reply_text }] } }]
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let cfg = AiPluginConfig {
        gemini_base_url: format!("http://{addr}"),
        gemini_api_key: "test-key".to_string(),
        ..Default::default()
    };

    let chat_resp = run_ai_chat_with_plugin(
        &cfg,
        &AiChatRequest {
            provider: AiProviderKind::Gemini,
            model: "gemini-2.5-flash".to_string(),
            user_query: "Fix the build error".to_string(),
            history: Vec::new(),
            active_file: Some(intro_rel.to_string()),
            files_context: vec![ProjectFileContext {
                path: intro_rel.to_string(),
                content: broken_intro.clone(),
            }],
            compile_diagnostics: fail_res.diagnostics.clone(),
            paper_outline: None,
            compile_log_tail: Some(fail_res.raw_log.clone()),
        },
    )
    .await
    .unwrap();

    assert!(chat_resp.reply.contains("undefinedmacrohere"));
    assert_eq!(chat_resp.proposed_edits.len(), 1);
    let edit = &chat_resp.proposed_edits[0];
    assert_eq!(edit.file_path, intro_rel);
    assert_eq!(edit.hunks.len(), 1);

    // File must NOT be modified before user approves
    assert_eq!(read_project_file(&proj_dir, intro_rel).unwrap(), broken_intro);

    // Also verify unrelated user edits elsewhere in the file are preserved when applying hunk
    let with_user_note = format!("{broken_intro}\n% Author note kept intact\n");
    let patched = apply_patch_hunks(&with_user_note, &edit.hunks).unwrap();
    assert!(patched.contains("% Author note kept intact"));
    assert!(patched.contains("% Fixed undefined macro"));
    assert!(!patched.contains("\\undefinedmacrohere"));

    // Simulate user clicking "Approve, Apply & Rebuild PDF"
    write_project_file(&proj_dir, &edit.file_path, &patched).unwrap();
    let fixed_res = compile_project(&proj_dir, None, None, &lock_path).unwrap();
    assert!(
        fixed_res.success,
        "Rebuild after applying approved AI edit should succeed:\n{}",
        fixed_res.raw_log
    );
    assert!(fixed_res.pdf_updated);
}

#[tokio::test]
async fn overleaf_template_url_and_catalog_import_workflow() {
    let tmp = tempdir().unwrap();

    // 1. Build a real ZIP bundle mimicking an Overleaf template export
    let src_dir = tmp.path().join("src_tmpl");
    let catalog = list_overleaf_template_catalog();
    assert!(catalog.iter().any(|item| item.id == "arxiv-ml-preprint"));
    create_project_from_catalog_template("arxiv-ml-preprint", &src_dir, "Overleaf Demo").unwrap();

    let zip_path = tmp.path().join("overleaf_bundle.zip");
    export_project_zip(&src_dir, &zip_path).unwrap();
    let zip_bytes = fs::read(&zip_path).unwrap();

    // 2. Serve the ZIP locally over HTTP (two requests: direct ZIP & Overleaf docs?snip_uri)
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 2048];
            let _ = stream.read(&mut req_buf);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                zip_bytes.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&zip_bytes);
        }
    });

    // Reject non-HTTP schemes
    assert!(resolve_template_source_url("file:///etc/passwd").is_err());

    // 3. Import direct ZIP URL
    let dest1 = tmp.path().join("imported_direct");
    let direct_url = format!("http://{addr}/template.zip");
    let sum1 = import_template_from_url(&direct_url, &dest1).await.unwrap();
    assert_eq!(sum1.config.main_file, "main.tex");

    // 4. Import Overleaf /docs?snip_uri=... URL pointing to archive
    let dest2 = tmp.path().join("imported_snip");
    let overleaf_snip_url = format!("https://www.overleaf.com/docs?snip_uri={direct_url}");
    let sum2 = import_template_from_url(&overleaf_snip_url, &dest2).await.unwrap();
    assert!(sum2.files.iter().any(|f| f.path == "main.tex"));
}
