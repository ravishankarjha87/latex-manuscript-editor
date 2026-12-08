#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use base64::Engine as _;
use chrono::Utc;
use latex_manuscript_core::{
    active_tex_paths, apply_edit_if_selection_unchanged, apply_patch_hunks,
    check_ai_provider_status, compile_project, compiled_pdf_path, configure_app_managed_tex,
    create_project_file, create_project_from_catalog_template, create_project_from_template,
    delete_project_file, detect_system_tex, ensure_valid_gemini_oauth_token, export_compiled_pdf,
    export_project_zip, extract_paper_outline, import_project_zip, import_template_from_url,
    is_shutdown_requested, is_update_due, list_overleaf_template_catalog, list_project_files,
    load_or_init_config, load_settings, open_project, open_url_in_browser, read_project_file,
    register_user_scheduler, rename_project_file, request_app_shutdown,
    resolve_pdf_to_latex_source, run_ai_assist_with_plugin, run_ai_chat_with_plugin,
    run_update_cycle, safe_resolve_project_path, save_settings, set_compiler_options,
    set_main_file, set_updates_paused, start_gemini_oauth_login, user_home_dir,
    write_project_file, AiPluginConfig, AppPaths, SystemTlmgrRunner,
};
use latex_manuscript_shared::{
    AiChatRequest, AiChatResponse, AiChatTurn, AiProviderKind, AiProviderStatus, AiRequest,
    AiResponse, AppSettings, BibBackend, CompileResult, Diagnostic, FileEntry, FileKind,
    GeminiAuthMode, PaperOutlineSummary, PatchHunk, PdfSyncTarget, ProjectConfig,
    ProjectFileContext, ProjectSummary, TemplateCatalogItem, TexDetectionReport, TexEngine,
    UpdateRunResult,
};
use std::env;
use std::fs;
use std::path::PathBuf;
use tauri::{Manager, State};
use tauri_plugin_dialog::DialogExt;

struct AppState {
    paths: AppPaths,
}

fn updater_binary_path() -> PathBuf {
    let bin_name = if cfg!(windows) {
        "latex-manuscript-updater.exe"
    } else {
        "latex-manuscript-updater"
    };
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(bin_name);
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    PathBuf::from(bin_name)
}

#[tauri::command(async)]
fn get_default_projects_dir() -> Result<String, String> {
    let dir = user_home_dir().join("Documents").join("LaTeX-Manuscripts");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir.to_string_lossy().to_string())
}

#[tauri::command(async)]
fn create_project_cmd(target_dir: String, project_name: String) -> Result<ProjectSummary, String> {
    create_project_from_template(PathBuf::from(&target_dir).as_path(), &project_name)
        .map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn list_template_catalog_cmd() -> Vec<TemplateCatalogItem> {
    list_overleaf_template_catalog()
}

#[tauri::command(async)]
fn create_project_from_catalog_cmd(
    template_id: String,
    target_dir: String,
    project_name: String,
) -> Result<ProjectSummary, String> {
    create_project_from_catalog_template(
        &template_id,
        PathBuf::from(&target_dir).as_path(),
        &project_name,
    )
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn import_template_from_url_cmd(
    url: String,
    target_dir: String,
) -> Result<ProjectSummary, String> {
    import_template_from_url(&url, PathBuf::from(&target_dir).as_path())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn import_project_zip_cmd(zip_path: String, target_dir: String) -> Result<ProjectSummary, String> {
    import_project_zip(
        PathBuf::from(&zip_path).as_path(),
        PathBuf::from(&target_dir).as_path(),
    )
    .map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn open_project_cmd(project_dir: String) -> Result<ProjectSummary, String> {
    open_project(PathBuf::from(&project_dir).as_path()).map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn list_project_files_cmd(project_dir: String) -> Result<Vec<FileEntry>, String> {
    list_project_files(PathBuf::from(&project_dir).as_path()).map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn read_project_file_cmd(project_dir: String, rel_path: String) -> Result<String, String> {
    read_project_file(PathBuf::from(&project_dir).as_path(), &rel_path).map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn write_project_file_cmd(
    project_dir: String,
    rel_path: String,
    content: String,
) -> Result<(), String> {
    write_project_file(PathBuf::from(&project_dir).as_path(), &rel_path, &content)
        .map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn create_project_file_cmd(
    project_dir: String,
    rel_path: String,
    is_dir: bool,
    initial_content: String,
) -> Result<(), String> {
    create_project_file(
        PathBuf::from(&project_dir).as_path(),
        &rel_path,
        is_dir,
        &initial_content,
    )
    .map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn rename_project_file_cmd(
    project_dir: String,
    old_rel: String,
    new_rel: String,
) -> Result<(), String> {
    rename_project_file(PathBuf::from(&project_dir).as_path(), &old_rel, &new_rel)
        .map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn delete_project_file_cmd(project_dir: String, rel_path: String) -> Result<(), String> {
    delete_project_file(PathBuf::from(&project_dir).as_path(), &rel_path).map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn set_main_file_cmd(project_dir: String, rel_path: String) -> Result<ProjectConfig, String> {
    set_main_file(PathBuf::from(&project_dir).as_path(), &rel_path).map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn set_compiler_options_cmd(
    project_dir: String,
    engine: TexEngine,
    bib_backend: BibBackend,
) -> Result<ProjectConfig, String> {
    set_compiler_options(PathBuf::from(&project_dir).as_path(), engine, bib_backend)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn compile_project_cmd(
    state: State<'_, AppState>,
    project_dir: String,
) -> Result<CompileResult, String> {
    let paths = state.paths.clone();
    let proj = PathBuf::from(&project_dir);
    tokio::task::spawn_blocking(move || {
        let settings = load_settings(&paths).map_err(|e| e.to_string())?;
        let (bin_dir, managed_root) = active_tex_paths(&settings);
        compile_project(
            &proj,
            bin_dir.as_deref(),
            managed_root.as_deref(),
            &paths.lock_path,
        )
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(async)]
fn read_compiled_pdf_base64_cmd(project_dir: String) -> Result<Option<String>, String> {
    let proj = PathBuf::from(&project_dir);
    let cfg = load_or_init_config(&proj).map_err(|e| e.to_string())?;
    let Some(pdf_path) = compiled_pdf_path(&proj, &cfg) else {
        return Ok(None);
    };
    let bytes = fs::read(pdf_path).map_err(|e| e.to_string())?;
    Ok(Some(base64::engine::general_purpose::STANDARD.encode(bytes)))
}

#[tauri::command(async)]
fn read_compiled_pdf_bytes_cmd(project_dir: String) -> Result<tauri::ipc::Response, String> {
    let proj = PathBuf::from(&project_dir);
    let cfg = load_or_init_config(&proj).map_err(|e| e.to_string())?;
    let Some(pdf_path) = compiled_pdf_path(&proj, &cfg) else {
        return Ok(tauri::ipc::Response::new(Vec::new()));
    };
    let bytes = fs::read(pdf_path).map_err(|e| e.to_string())?;
    Ok(tauri::ipc::Response::new(bytes))
}

#[tauri::command(async)]
fn sync_pdf_to_source_cmd(
    state: State<'_, AppState>,
    project_dir: String,
    page: u32,
    pdf_x_pt: f64,
    pdf_y_pt: f64,
    selected_text: String,
) -> Result<Option<PdfSyncTarget>, String> {
    let settings = load_settings(&state.paths).map_err(|e| e.to_string())?;
    let (bin_dir, _) = active_tex_paths(&settings);
    resolve_pdf_to_latex_source(
        PathBuf::from(&project_dir).as_path(),
        bin_dir.as_deref(),
        page,
        pdf_x_pt,
        pdf_y_pt,
        &selected_text,
    )
    .map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn get_project_symbols_cmd(project_dir: String) -> Result<PaperOutlineSummary, String> {
    let proj = PathBuf::from(&project_dir);
    let entries = list_project_files(&proj).map_err(|e| e.to_string())?;
    let mut files_ctx = Vec::new();
    for e in entries {
        if e.is_dir {
            continue;
        }
        if matches!(e.kind, FileKind::Tex | FileKind::Bib) {
            if let Ok(content) = read_project_file(&proj, &e.path) {
                files_ctx.push(ProjectFileContext {
                    path: e.path,
                    content,
                });
            }
        }
    }
    Ok(extract_paper_outline(&files_ctx))
}

#[tauri::command(async)]
fn export_project_zip_cmd(project_dir: String, output_zip_path: String) -> Result<(), String> {
    export_project_zip(
        PathBuf::from(&project_dir).as_path(),
        PathBuf::from(&output_zip_path).as_path(),
    )
    .map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn export_compiled_pdf_cmd(project_dir: String, output_pdf_path: String) -> Result<(), String> {
    export_compiled_pdf(
        PathBuf::from(&project_dir).as_path(),
        PathBuf::from(&output_pdf_path).as_path(),
    )
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn check_ai_status_cmd(
    state: State<'_, AppState>,
    provider: AiProviderKind,
) -> Result<AiProviderStatus, String> {
    let mut settings = load_settings(&state.paths).map_err(|e| e.to_string())?;
    if provider == AiProviderKind::Gemini && settings.gemini_auth_mode == GeminiAuthMode::OAuthDesktop {
        let _ = ensure_valid_gemini_oauth_token(Some(&state.paths), &mut settings).await;
    }
    let cfg = AiPluginConfig::from_settings(&settings);
    Ok(check_ai_provider_status(provider, &cfg).await)
}

#[tauri::command]
async fn run_ai_assist_cmd(
    state: State<'_, AppState>,
    request: AiRequest,
) -> Result<AiResponse, String> {
    let mut settings = load_settings(&state.paths).map_err(|e| e.to_string())?;
    if !settings.ai_enabled {
        return Err("AI Assistant is inactive. Turn AI ON in the top bar when you want to use it.".to_string());
    }
    if request.provider == AiProviderKind::Gemini
        && settings.gemini_auth_mode == GeminiAuthMode::OAuthDesktop
    {
        ensure_valid_gemini_oauth_token(Some(&state.paths), &mut settings)
            .await
            .map_err(|e| e.to_string())?;
    }
    let cfg = AiPluginConfig::from_settings(&settings);
    run_ai_assist_with_plugin(&cfg, &request)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn set_ai_enabled_cmd(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<AppSettings, String> {
    let mut settings = load_settings(&state.paths).map_err(|e| e.to_string())?;
    settings.ai_enabled = enabled;
    save_settings(&state.paths, &settings).map_err(|e| e.to_string())?;
    Ok(settings)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn run_ai_chat_cmd(
    state: State<'_, AppState>,
    provider: AiProviderKind,
    model: String,
    project_dir: Option<String>,
    active_file: Option<String>,
    active_file_content: Option<String>,
    user_query: String,
    history: Vec<AiChatTurn>,
    compile_diagnostics: Vec<Diagnostic>,
    compile_log_tail: Option<String>,
) -> Result<AiChatResponse, String> {
    let mut settings = load_settings(&state.paths).map_err(|e| e.to_string())?;
    if !settings.ai_enabled {
        return Err("AI Assistant is inactive. Turn AI ON in the top bar when you want to use it.".to_string());
    }
    if provider == AiProviderKind::Gemini
        && settings.gemini_auth_mode == GeminiAuthMode::OAuthDesktop
    {
        ensure_valid_gemini_oauth_token(Some(&state.paths), &mut settings)
            .await
            .map_err(|e| e.to_string())?;
    }

    let mut files_context: Vec<ProjectFileContext> = Vec::new();
    let mut budget_chars: usize = 0;
    const MAX_CONTEXT_CHARS: usize = 180_000;

    let mut push_file = |raw_path: &str, content: String, priority: bool| {
        let path = raw_path.trim_start_matches("./").replace('\\', "/");
        if files_context.iter().any(|f| f.path == path) {
            return;
        }
        if !priority && budget_chars + content.len() > MAX_CONTEXT_CHARS {
            return;
        }
        budget_chars += content.len();
        files_context.push(ProjectFileContext { path, content });
    };

    if let (Some(ref act), Some(ref live)) = (&active_file, &active_file_content) {
        push_file(act, live.clone(), true);
    }

    if let Some(ref proj_str) = project_dir {
        let proj = PathBuf::from(proj_str);
        if let Ok(cfg) = load_or_init_config(&proj) {
            if let Ok(main_txt) = read_project_file(&proj, &cfg.main_file) {
                push_file(&cfg.main_file, main_txt, true);
            }
        }
        for d in &compile_diagnostics {
            if let Some(ref rel) = d.file {
                if let Ok(txt) = read_project_file(&proj, rel) {
                    push_file(rel, txt, true);
                }
            }
        }
        if let Ok(entries) = list_project_files(&proj) {
            for e in entries {
                if e.is_dir {
                    continue;
                }
                if matches!(e.kind, FileKind::Tex | FileKind::Bib | FileKind::StyleOrClass) {
                    if let Ok(txt) = read_project_file(&proj, &e.path) {
                        push_file(&e.path, txt, false);
                    }
                }
            }
        }
    }

    let outline = extract_paper_outline(&files_context);
    let cfg = AiPluginConfig::from_settings(&settings);
    let req = AiChatRequest {
        provider,
        model,
        user_query,
        history,
        active_file,
        files_context,
        paper_outline: Some(outline),
        compile_diagnostics,
        compile_log_tail,
    };

    run_ai_chat_with_plugin(&cfg, &req)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn apply_chat_file_edit_cmd(
    project_dir: String,
    file_path: String,
    _original_snapshot: String,
    proposed_content: String,
    hunks: Vec<PatchHunk>,
    _force: bool,
) -> Result<String, String> {
    let proj = PathBuf::from(&project_dir);
    let resolved = safe_resolve_project_path(&proj, &file_path).map_err(|e| e.to_string())?;
    let current_disk = if resolved.exists() {
        fs::read_to_string(&resolved).map_err(|e| e.to_string())?
    } else {
        String::new()
    };

    let final_content = if !current_disk.is_empty() {
        if hunks.is_empty() {
            return Err(
                "Targeted SEARCH/REPLACE hunks are required to modify an existing file; refusing to overwrite the full file."
                    .to_string(),
            );
        }
        match apply_patch_hunks(&current_disk, &hunks) {
            Ok(patched) => patched,
            Err(reason) if reason.starts_with("DATA_LOSS_GUARD") => {
                return Err(reason);
            }
            Err(reason) => {
                return Err(format!("FILE_CHANGED_SINCE_PROPOSAL: {reason}"));
            }
        }
    } else {
        proposed_content
    };

    write_project_file(&proj, &file_path, &final_content).map_err(|e| e.to_string())?;
    Ok(final_content)
}

#[tauri::command]
async fn start_gemini_oauth_login_cmd(
    state: State<'_, AppState>,
    client_id: String,
    client_secret: String,
) -> Result<AppSettings, String> {
    start_gemini_oauth_login(&state.paths, &client_id, &client_secret)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn sign_out_gemini_oauth_cmd(state: State<'_, AppState>) -> Result<AppSettings, String> {
    let mut settings = load_settings(&state.paths).map_err(|e| e.to_string())?;
    settings.gemini_oauth_access_token.clear();
    settings.gemini_oauth_refresh_token.clear();
    settings.gemini_oauth_expires_at = None;
    save_settings(&state.paths, &settings).map_err(|e| e.to_string())?;
    Ok(settings)
}

#[tauri::command(async)]
fn open_external_url_cmd(url: String) -> Result<(), String> {
    let allowed = url == "https://aistudio.google.com/apikey"
        || url == "https://console.cloud.google.com/apis/credentials"
        || url.starts_with("https://www.overleaf.com/");
    if !allowed {
        return Err("URL is not in the allowed external documentation/auth list.".to_string());
    }
    open_url_in_browser(&url)
}

#[tauri::command(async)]
fn verify_and_apply_ai_edit_cmd(
    current_document: String,
    start_offset: usize,
    end_offset: usize,
    expected_original: String,
    replacement: String,
) -> Result<String, String> {
    apply_edit_if_selection_unchanged(
        &current_document,
        start_offset,
        end_offset,
        &expected_original,
        &replacement,
    )
    .map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn get_settings_cmd(state: State<'_, AppState>) -> Result<AppSettings, String> {
    load_settings(&state.paths).map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn save_settings_cmd(
    state: State<'_, AppState>,
    settings: AppSettings,
) -> Result<AppSettings, String> {
    save_settings(&state.paths, &settings).map_err(|e| e.to_string())?;
    Ok(settings)
}

#[tauri::command(async)]
fn detect_system_tex_cmd() -> TexDetectionReport {
    detect_system_tex()
}

#[tauri::command(async)]
fn setup_app_managed_tex_cmd(
    state: State<'_, AppState>,
    install_dir: Option<String>,
    repository: Option<String>,
) -> Result<AppSettings, String> {
    let settings = configure_app_managed_tex(
        &state.paths,
        install_dir.as_deref(),
        repository.as_deref(),
        Utc::now(),
    )
    .map_err(|e| e.to_string())?;
    let updater_bin = updater_binary_path();
    register_user_scheduler(
        &state.paths,
        &updater_bin,
        settings.scheduler.interval_seconds,
        true,
    )
    .map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn register_scheduler_cmd(
    state: State<'_, AppState>,
    interval_seconds: u64,
) -> Result<AppSettings, String> {
    let updater_bin = updater_binary_path();
    register_user_scheduler(&state.paths, &updater_bin, interval_seconds, true)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn check_updates_now_cmd(state: State<'_, AppState>) -> Result<UpdateRunResult, String> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || {
        let runner = SystemTlmgrRunner;
        run_update_cycle(&paths, &runner, true, Utc::now()).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(async)]
fn toggle_pause_updates_cmd(
    state: State<'_, AppState>,
    paused: bool,
) -> Result<AppSettings, String> {
    set_updates_paused(&state.paths, paused).map_err(|e| e.to_string())
}

#[tauri::command]
async fn pick_folder_dialog_cmd(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_folder(move |folder| {
        let _ = tx.send(folder.map(|p| p.to_string()));
    });
    rx.await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn pick_zip_dialog_cmd(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .add_filter("LaTeX Project ZIP", &["zip"])
        .pick_file(move |file| {
            let _ = tx.send(file.map(|p| p.to_string()));
        });
    rx.await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_zip_dialog_cmd(
    app: tauri::AppHandle,
    default_name: String,
) -> Result<Option<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .add_filter("ZIP Archive", &["zip"])
        .set_file_name(&default_name)
        .save_file(move |file| {
            let _ = tx.send(file.map(|p| p.to_string()));
        });
    rx.await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_pdf_dialog_cmd(
    app: tauri::AppHandle,
    default_name: String,
) -> Result<Option<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .add_filter("PDF Document", &["pdf"])
        .set_file_name(&default_name)
        .save_file(move |file| {
            let _ = tx.send(file.map(|p| p.to_string()));
        });
    rx.await.map_err(|e| e.to_string())
}

fn main() {
    let paths = AppPaths::from_system_env();

    // Non-blocking startup catch-up check for missed scheduled updates
    let startup_paths = paths.clone();
    std::thread::spawn(move || {
        if is_shutdown_requested() {
            return;
        }
        if let Ok(settings) = load_settings(&startup_paths) {
            if !is_shutdown_requested() && is_update_due(&settings, Utc::now()) {
                let runner = SystemTlmgrRunner;
                let _ = run_update_cycle(&startup_paths, &runner, false, Utc::now());
            }
        }
    });

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState { paths })
        .invoke_handler(tauri::generate_handler![
            get_default_projects_dir,
            create_project_cmd,
            list_template_catalog_cmd,
            create_project_from_catalog_cmd,
            import_template_from_url_cmd,
            import_project_zip_cmd,
            open_project_cmd,
            list_project_files_cmd,
            read_project_file_cmd,
            write_project_file_cmd,
            create_project_file_cmd,
            rename_project_file_cmd,
            delete_project_file_cmd,
            set_main_file_cmd,
            set_compiler_options_cmd,
            compile_project_cmd,
            read_compiled_pdf_base64_cmd,
            read_compiled_pdf_bytes_cmd,
            sync_pdf_to_source_cmd,
            get_project_symbols_cmd,
            export_project_zip_cmd,
            export_compiled_pdf_cmd,
            check_ai_status_cmd,
            set_ai_enabled_cmd,
            run_ai_assist_cmd,
            run_ai_chat_cmd,
            apply_chat_file_edit_cmd,
            start_gemini_oauth_login_cmd,
            sign_out_gemini_oauth_cmd,
            open_external_url_cmd,
            verify_and_apply_ai_edit_cmd,
            get_settings_cmd,
            save_settings_cmd,
            detect_system_tex_cmd,
            setup_app_managed_tex_cmd,
            register_scheduler_cmd,
            check_updates_now_cmd,
            toggle_pause_updates_cmd,
            pick_folder_dialog_cmd,
            pick_zip_dialog_cmd,
            save_zip_dialog_cmd,
            save_pdf_dialog_cmd,
        ])
        .build(tauri::generate_context!())
        .expect("error while building LaTeX Manuscript Editor");

    app.run(|app_handle, event| match event {
        tauri::RunEvent::WindowEvent {
            label,
            event: tauri::WindowEvent::CloseRequested { .. },
            ..
        } => {
            if label == "main" {
                request_app_shutdown();
                for (win_label, win) in app_handle.webview_windows() {
                    if win_label != "main" {
                        let _ = win.close();
                    }
                }
            }
        }
        tauri::RunEvent::WindowEvent {
            event: tauri::WindowEvent::Destroyed,
            ..
        } => {
            if app_handle.webview_windows().is_empty() {
                request_app_shutdown();
            }
        }
        tauri::RunEvent::ExitRequested { .. } => {
            request_app_shutdown();
        }
        tauri::RunEvent::Exit => {
            request_app_shutdown();
            app_handle.cleanup_before_exit();
            std::process::exit(0);
        }
        _ => {}
    });
}
