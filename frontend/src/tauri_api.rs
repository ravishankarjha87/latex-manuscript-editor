use js_sys::Function;
use latex_manuscript_shared::{
    AiChatResponse, AiChatTurn, AiProviderKind, AiProviderStatus, AiRequest, AiResponse,
    AppSettings, BibBackend, CompileResult, Diagnostic, FileEntry, PaperOutlineSummary, PatchHunk,
    PdfSyncTarget, ProjectConfig, ProjectSummary, TemplateCatalogItem, TexDetectionReport,
    TexEngine, UpdateRunResult,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = ["window", "__TAURI__", "core"], js_name = invoke)]
    fn tauri_invoke(cmd: &str, args: JsValue) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = ["window", "LatexMonacoBridge"], js_name = mountInto)]
    pub fn monaco_mount_into(container_id: &str);

    #[wasm_bindgen(js_namespace = ["window", "LatexMonacoBridge"], js_name = setContent)]
    pub fn monaco_set_content(content: &str, file_path: &str);

    #[wasm_bindgen(js_namespace = ["window", "LatexMonacoBridge"], js_name = getContent)]
    pub fn monaco_get_content() -> String;

    #[wasm_bindgen(js_namespace = ["window", "LatexMonacoBridge"], js_name = getSelectionInfo)]
    fn monaco_get_selection_info_raw() -> JsValue;

    #[wasm_bindgen(js_namespace = ["window", "LatexMonacoBridge"], js_name = applyContentPreservingUndo)]
    pub fn monaco_apply_content_preserving_undo(new_content: &str);

    #[wasm_bindgen(js_namespace = ["window", "LatexMonacoBridge"], js_name = setProjectSymbols)]
    fn monaco_set_project_symbols_raw(symbols: JsValue);

    #[wasm_bindgen(js_namespace = ["window", "LatexMonacoBridge"], js_name = revealLine)]
    pub fn monaco_reveal_line(line: u32);

    #[wasm_bindgen(js_namespace = ["window", "LatexMonacoBridge"], js_name = revealAndHighlightLine)]
    pub fn monaco_reveal_and_highlight_line(line: u32, matched_text: &str);

    #[wasm_bindgen(js_namespace = ["window", "LatexMonacoBridge"], js_name = triggerUndo)]
    pub fn monaco_trigger_undo();

    #[wasm_bindgen(js_namespace = ["window", "LatexMonacoBridge"], js_name = triggerRedo)]
    pub fn monaco_trigger_redo();

    #[wasm_bindgen(js_namespace = ["window", "LatexMonacoBridge"], js_name = triggerFindReplace)]
    pub fn monaco_trigger_find_replace();

    #[wasm_bindgen(js_namespace = ["window", "LatexMonacoBridge"], js_name = cancelPendingAutosave)]
    pub fn monaco_cancel_pending_autosave();

    #[wasm_bindgen(js_namespace = ["window", "LatexMonacoBridge"], js_name = onDirty)]
    pub fn monaco_on_dirty(cb: &Function);

    #[wasm_bindgen(js_namespace = ["window", "LatexMonacoBridge"], js_name = onAutosave)]
    pub fn monaco_on_autosave(cb: &Function);

    #[wasm_bindgen(js_namespace = ["window", "LatexMonacoBridge"], js_name = onSelectionChange)]
    pub fn monaco_on_selection_change(cb: &Function);

    #[wasm_bindgen(js_namespace = ["window", "LatexPdfBridge"], js_name = loadPdfFromBase64)]
    fn pdf_load_from_base64_raw(b64: &str, container_id: &str) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = ["window", "LatexPdfBridge"], js_name = loadPdfFromProject)]
    fn pdf_load_from_project_raw(project_dir: &str, container_id: &str) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = ["window", "LatexPdfBridge"], js_name = setZoom)]
    fn pdf_set_zoom_raw(scale: f64, container_id: &str) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = ["window", "LatexPdfBridge"], js_name = getZoom)]
    pub fn pdf_get_zoom() -> f64;

    #[wasm_bindgen(js_namespace = ["window", "LatexPdfBridge"], js_name = onSyncToSource)]
    pub fn pdf_on_sync_to_source(cb: &Function);
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PdfSyncEvent {
    pub page: u32,
    pub pdf_x_pt: f64,
    pub pdf_y_pt: f64,
    pub selected_text: String,
}

pub fn monaco_set_project_symbols(outline: &PaperOutlineSummary) {
    if let Ok(val) = serde_wasm_bindgen::to_value(outline) {
        monaco_set_project_symbols_raw(val);
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct SelectionInfo {
    pub text: String,
    pub start_offset: usize,
    pub end_offset: usize,
    pub start_line: u32,
    pub end_line: u32,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SelectionSummary {
    pub has_selection: bool,
    pub selected_length: usize,
    pub start_line: u32,
    pub end_line: u32,
}

pub fn monaco_get_selection_info() -> SelectionInfo {
    let raw = monaco_get_selection_info_raw();
    serde_wasm_bindgen::from_value(raw).unwrap_or_default()
}

pub async fn pdf_load_from_base64(b64: &str, container_id: &str) -> Result<(), String> {
    JsFuture::from(pdf_load_from_base64_raw(b64, container_id))
        .await
        .map(|_| ())
        .map_err(|e| format!("{e:?}"))
}

pub async fn pdf_load_from_project(project_dir: &str, container_id: &str) -> Result<u32, String> {
    let val = JsFuture::from(pdf_load_from_project_raw(project_dir, container_id))
        .await
        .map_err(|e| format!("{e:?}"))?;
    Ok(val.as_f64().unwrap_or(0.0) as u32)
}

pub async fn pdf_set_zoom(scale: f64, container_id: &str) -> Result<f64, String> {
    let val = JsFuture::from(pdf_set_zoom_raw(scale, container_id))
        .await
        .map_err(|e| format!("{e:?}"))?;
    Ok(val.as_f64().unwrap_or(scale))
}

async fn invoke<A: Serialize, R: DeserializeOwned>(cmd: &str, args: &A) -> Result<R, String> {
    let js_args = serde_wasm_bindgen::to_value(args).map_err(|e| e.to_string())?;
    let promise = tauri_invoke(cmd, js_args);
    let result = JsFuture::from(promise).await.map_err(|e| {
        e.as_string()
            .unwrap_or_else(|| format!("Command '{cmd}' failed: {e:?}"))
    })?;
    serde_wasm_bindgen::from_value(result).map_err(|e| e.to_string())
}

#[derive(Serialize)]
struct EmptyArgs {}

pub async fn get_default_projects_dir() -> Result<String, String> {
    invoke("get_default_projects_dir", &EmptyArgs {}).await
}

pub async fn list_template_catalog() -> Result<Vec<TemplateCatalogItem>, String> {
    invoke("list_template_catalog_cmd", &EmptyArgs {}).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateFromCatalogArgs<'a> {
    template_id: &'a str,
    target_dir: &'a str,
    project_name: &'a str,
}

pub async fn create_project_from_catalog(
    template_id: &str,
    target_dir: &str,
    project_name: &str,
) -> Result<ProjectSummary, String> {
    invoke(
        "create_project_from_catalog_cmd",
        &CreateFromCatalogArgs {
            template_id,
            target_dir,
            project_name,
        },
    )
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ImportTemplateUrlArgs<'a> {
    url: &'a str,
    target_dir: &'a str,
}

pub async fn import_template_from_url(
    url: &str,
    target_dir: &str,
) -> Result<ProjectSummary, String> {
    invoke(
        "import_template_from_url_cmd",
        &ImportTemplateUrlArgs { url, target_dir },
    )
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ImportZipArgs<'a> {
    zip_path: &'a str,
    target_dir: &'a str,
}

pub async fn import_project_zip(zip_path: &str, target_dir: &str) -> Result<ProjectSummary, String> {
    invoke(
        "import_project_zip_cmd",
        &ImportZipArgs {
            zip_path,
            target_dir,
        },
    )
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectDirArgs<'a> {
    project_dir: &'a str,
}

pub async fn open_project(project_dir: &str) -> Result<ProjectSummary, String> {
    invoke("open_project_cmd", &ProjectDirArgs { project_dir }).await
}

pub async fn list_project_files(project_dir: &str) -> Result<Vec<FileEntry>, String> {
    invoke("list_project_files_cmd", &ProjectDirArgs { project_dir }).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReadFileArgs<'a> {
    project_dir: &'a str,
    rel_path: &'a str,
}

pub async fn read_project_file(project_dir: &str, rel_path: &str) -> Result<String, String> {
    invoke(
        "read_project_file_cmd",
        &ReadFileArgs {
            project_dir,
            rel_path,
        },
    )
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WriteFileArgs<'a> {
    project_dir: &'a str,
    rel_path: &'a str,
    content: &'a str,
}

pub async fn write_project_file(
    project_dir: &str,
    rel_path: &str,
    content: &str,
) -> Result<(), String> {
    invoke(
        "write_project_file_cmd",
        &WriteFileArgs {
            project_dir,
            rel_path,
            content,
        },
    )
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateFileArgs<'a> {
    project_dir: &'a str,
    rel_path: &'a str,
    is_dir: bool,
    initial_content: &'a str,
}

pub async fn create_project_file(
    project_dir: &str,
    rel_path: &str,
    is_dir: bool,
    initial_content: &str,
) -> Result<(), String> {
    invoke(
        "create_project_file_cmd",
        &CreateFileArgs {
            project_dir,
            rel_path,
            is_dir,
            initial_content,
        },
    )
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RenameFileArgs<'a> {
    project_dir: &'a str,
    old_rel: &'a str,
    new_rel: &'a str,
}

pub async fn rename_project_file(
    project_dir: &str,
    old_rel: &str,
    new_rel: &str,
) -> Result<(), String> {
    invoke(
        "rename_project_file_cmd",
        &RenameFileArgs {
            project_dir,
            old_rel,
            new_rel,
        },
    )
    .await
}

pub async fn delete_project_file(project_dir: &str, rel_path: &str) -> Result<(), String> {
    invoke(
        "delete_project_file_cmd",
        &ReadFileArgs {
            project_dir,
            rel_path,
        },
    )
    .await
}

pub async fn set_main_file(project_dir: &str, rel_path: &str) -> Result<ProjectConfig, String> {
    invoke(
        "set_main_file_cmd",
        &ReadFileArgs {
            project_dir,
            rel_path,
        },
    )
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CompilerOptsArgs<'a> {
    project_dir: &'a str,
    engine: TexEngine,
    bib_backend: BibBackend,
}

pub async fn set_compiler_options(
    project_dir: &str,
    engine: TexEngine,
    bib_backend: BibBackend,
) -> Result<ProjectConfig, String> {
    invoke(
        "set_compiler_options_cmd",
        &CompilerOptsArgs {
            project_dir,
            engine,
            bib_backend,
        },
    )
    .await
}

pub async fn compile_project(project_dir: &str) -> Result<CompileResult, String> {
    invoke("compile_project_cmd", &ProjectDirArgs { project_dir }).await
}

#[allow(dead_code)]
pub async fn read_compiled_pdf_base64(project_dir: &str) -> Result<Option<String>, String> {
    invoke("read_compiled_pdf_base64_cmd", &ProjectDirArgs { project_dir }).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SyncPdfArgs<'a> {
    project_dir: &'a str,
    page: u32,
    pdf_x_pt: f64,
    pdf_y_pt: f64,
    selected_text: &'a str,
}

pub async fn sync_pdf_to_source(
    project_dir: &str,
    page: u32,
    pdf_x_pt: f64,
    pdf_y_pt: f64,
    selected_text: &str,
) -> Result<Option<PdfSyncTarget>, String> {
    invoke(
        "sync_pdf_to_source_cmd",
        &SyncPdfArgs {
            project_dir,
            page,
            pdf_x_pt,
            pdf_y_pt,
            selected_text,
        },
    )
    .await
}

pub async fn get_project_symbols(project_dir: &str) -> Result<PaperOutlineSummary, String> {
    invoke("get_project_symbols_cmd", &ProjectDirArgs { project_dir }).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportZipArgs<'a> {
    project_dir: &'a str,
    output_zip_path: &'a str,
}

pub async fn export_project_zip(project_dir: &str, output_zip_path: &str) -> Result<(), String> {
    invoke(
        "export_project_zip_cmd",
        &ExportZipArgs {
            project_dir,
            output_zip_path,
        },
    )
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportPdfArgs<'a> {
    project_dir: &'a str,
    output_pdf_path: &'a str,
}

pub async fn export_compiled_pdf(project_dir: &str, output_pdf_path: &str) -> Result<(), String> {
    invoke(
        "export_compiled_pdf_cmd",
        &ExportPdfArgs {
            project_dir,
            output_pdf_path,
        },
    )
    .await
}

#[derive(Serialize)]
struct ProviderArg {
    provider: AiProviderKind,
}

pub async fn check_ai_status(provider: AiProviderKind) -> Result<AiProviderStatus, String> {
    invoke("check_ai_status_cmd", &ProviderArg { provider }).await
}

#[derive(Serialize)]
struct AiAssistArgs<'a> {
    request: &'a AiRequest,
}

pub async fn run_ai_assist(request: &AiRequest) -> Result<AiResponse, String> {
    invoke("run_ai_assist_cmd", &AiAssistArgs { request }).await
}

#[derive(Serialize)]
struct SetAiEnabledArgs {
    enabled: bool,
}

pub async fn set_ai_enabled(enabled: bool) -> Result<AppSettings, String> {
    invoke("set_ai_enabled_cmd", &SetAiEnabledArgs { enabled }).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunAiChatArgs<'a> {
    provider: AiProviderKind,
    model: &'a str,
    project_dir: Option<&'a str>,
    active_file: Option<&'a str>,
    active_file_content: Option<&'a str>,
    user_query: &'a str,
    history: &'a [AiChatTurn],
    compile_diagnostics: &'a [Diagnostic],
    compile_log_tail: Option<&'a str>,
}

#[allow(clippy::too_many_arguments)]
pub async fn run_ai_chat(
    provider: AiProviderKind,
    model: &str,
    project_dir: Option<&str>,
    active_file: Option<&str>,
    active_file_content: Option<&str>,
    user_query: &str,
    history: &[AiChatTurn],
    compile_diagnostics: &[Diagnostic],
    compile_log_tail: Option<&str>,
) -> Result<AiChatResponse, String> {
    invoke(
        "run_ai_chat_cmd",
        &RunAiChatArgs {
            provider,
            model,
            project_dir,
            active_file,
            active_file_content,
            user_query,
            history,
            compile_diagnostics,
            compile_log_tail,
        },
    )
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ApplyChatFileEditArgs<'a> {
    project_dir: &'a str,
    file_path: &'a str,
    original_snapshot: &'a str,
    proposed_content: &'a str,
    hunks: &'a [PatchHunk],
    force: bool,
}

pub async fn apply_chat_file_edit(
    project_dir: &str,
    file_path: &str,
    original_snapshot: &str,
    proposed_content: &str,
    hunks: &[PatchHunk],
    force: bool,
) -> Result<String, String> {
    invoke(
        "apply_chat_file_edit_cmd",
        &ApplyChatFileEditArgs {
            project_dir,
            file_path,
            original_snapshot,
            proposed_content,
            hunks,
            force,
        },
    )
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OAuthLoginArgs<'a> {
    client_id: &'a str,
    client_secret: &'a str,
}

pub async fn start_gemini_oauth_login(
    client_id: &str,
    client_secret: &str,
) -> Result<AppSettings, String> {
    invoke(
        "start_gemini_oauth_login_cmd",
        &OAuthLoginArgs {
            client_id,
            client_secret,
        },
    )
    .await
}

pub async fn sign_out_gemini_oauth() -> Result<AppSettings, String> {
    invoke("sign_out_gemini_oauth_cmd", &EmptyArgs {}).await
}

#[derive(Serialize)]
struct OpenUrlArgs<'a> {
    url: &'a str,
}

pub async fn open_external_url(url: &str) -> Result<(), String> {
    invoke("open_external_url_cmd", &OpenUrlArgs { url }).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ApplyEditArgs<'a> {
    current_document: &'a str,
    start_offset: usize,
    end_offset: usize,
    expected_original: &'a str,
    replacement: &'a str,
}

pub async fn verify_and_apply_ai_edit(
    current_document: &str,
    start_offset: usize,
    end_offset: usize,
    expected_original: &str,
    replacement: &str,
) -> Result<String, String> {
    invoke(
        "verify_and_apply_ai_edit_cmd",
        &ApplyEditArgs {
            current_document,
            start_offset,
            end_offset,
            expected_original,
            replacement,
        },
    )
    .await
}

pub async fn get_settings() -> Result<AppSettings, String> {
    invoke("get_settings_cmd", &EmptyArgs {}).await
}

#[derive(Serialize)]
struct SaveSettingsArgs<'a> {
    settings: &'a AppSettings,
}

pub async fn save_settings(settings: &AppSettings) -> Result<AppSettings, String> {
    invoke("save_settings_cmd", &SaveSettingsArgs { settings }).await
}

pub async fn detect_system_tex() -> Result<TexDetectionReport, String> {
    invoke("detect_system_tex_cmd", &EmptyArgs {}).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SetupManagedTexArgs<'a> {
    install_dir: Option<&'a str>,
    repository: Option<&'a str>,
}

pub async fn setup_app_managed_tex(
    install_dir: Option<&str>,
    repository: Option<&str>,
) -> Result<AppSettings, String> {
    invoke(
        "setup_app_managed_tex_cmd",
        &SetupManagedTexArgs {
            install_dir,
            repository,
        },
    )
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RegisterSchedulerArgs {
    interval_seconds: u64,
}

pub async fn register_scheduler(interval_seconds: u64) -> Result<AppSettings, String> {
    invoke(
        "register_scheduler_cmd",
        &RegisterSchedulerArgs { interval_seconds },
    )
    .await
}

pub async fn check_updates_now() -> Result<UpdateRunResult, String> {
    invoke("check_updates_now_cmd", &EmptyArgs {}).await
}

#[derive(Serialize)]
struct PauseUpdatesArgs {
    paused: bool,
}

pub async fn toggle_pause_updates(paused: bool) -> Result<AppSettings, String> {
    invoke("toggle_pause_updates_cmd", &PauseUpdatesArgs { paused }).await
}

pub async fn pick_folder_dialog() -> Result<Option<String>, String> {
    invoke("pick_folder_dialog_cmd", &EmptyArgs {}).await
}

pub async fn pick_zip_dialog() -> Result<Option<String>, String> {
    invoke("pick_zip_dialog_cmd", &EmptyArgs {}).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DefaultNameArgs<'a> {
    default_name: &'a str,
}

pub async fn save_zip_dialog(default_name: &str) -> Result<Option<String>, String> {
    invoke("save_zip_dialog_cmd", &DefaultNameArgs { default_name }).await
}

pub async fn save_pdf_dialog(default_name: &str) -> Result<Option<String>, String> {
    invoke("save_pdf_dialog_cmd", &DefaultNameArgs { default_name }).await
}
