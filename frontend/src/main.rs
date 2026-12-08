mod tauri_api;

use gloo_timers::future::TimeoutFuture;
use latex_manuscript_shared::{
    AiActionKind, AiChatTurn, AiProviderKind, AiProviderStatus, AiRequest, AiResponse, AppSettings,
    BibBackend, ChatRole, CompileResult, DiagnosticCategory, DiagnosticSeverity, DiffKind, FileEntry,
    FileKind, GeminiAuthMode, ProjectSummary, ProposedFileEdit, TemplateCatalogItem,
    TemplateCategory, TexDetectionReport, TexDistributionMode, TexEngine, UpdateOutcome,
    DEFAULT_GEMINI_BASE_URL, DEFAULT_GEMINI_MODEL, DEFAULT_OPENAI_BASE_URL,
};
use leptos::prelude::*;
use std::collections::{BTreeMap, HashSet};
use tauri_api::{
    apply_chat_file_edit, check_ai_status, check_updates_now, compile_project,
    create_project_file, create_project_from_catalog, delete_project_file, detect_system_tex,
    export_compiled_pdf, export_project_zip, get_default_projects_dir, get_project_symbols,
    get_settings, import_project_zip, import_template_from_url, list_project_files,
    list_template_catalog, monaco_apply_content_preserving_undo, monaco_cancel_pending_autosave,
    monaco_get_content, monaco_get_selection_info, monaco_mount_into, monaco_on_autosave,
    monaco_on_dirty, monaco_on_selection_change, monaco_reveal_and_highlight_line,
    monaco_reveal_line, monaco_set_content, monaco_set_project_symbols,
    monaco_trigger_find_replace, monaco_trigger_redo, monaco_trigger_undo, open_external_url,
    open_project, pdf_get_zoom, pdf_load_from_base64, pdf_load_from_project,
    pdf_on_sync_to_source, pdf_set_zoom, pick_folder_dialog, pick_zip_dialog, read_project_file,
    register_scheduler, rename_project_file, run_ai_assist, run_ai_chat, save_pdf_dialog,
    save_settings, save_zip_dialog, set_ai_enabled as set_ai_enabled_cmd, set_compiler_options,
    set_main_file, setup_app_managed_tex, sign_out_gemini_oauth, start_gemini_oauth_login,
    sync_pdf_to_source, toggle_pause_updates, verify_and_apply_ai_edit, write_project_file,
};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

#[derive(Clone, Copy, PartialEq, Eq)]
enum AiInputDrawer {
    None,
    CustomInstruction,
    DraftSection,
    ReviewerRevision,
}

#[derive(Clone)]
struct SelectionChangedReview {
    current_range_text: String,
    response: AiResponse,
}

#[derive(Clone, PartialEq, Eq)]
enum ProposalDecision {
    Pending,
    Applied,
    Rejected,
    Conflict(String),
}

#[derive(Clone)]
struct UiProposal {
    id: u64,
    edit: ProposedFileEdit,
    decision: ProposalDecision,
}

#[derive(Clone)]
struct UiChatMessage {
    role: ChatRole,
    content: String,
    context_summary: String,
    proposals: Vec<UiProposal>,
}

fn sanitize_slug(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = s.trim_matches('_');
    if trimmed.is_empty() {
        "manuscript".to_string()
    } else {
        trimmed.to_string()
    }
}

struct TreeRow {
    entry: FileEntry,
    depth: usize,
}

fn build_hierarchical_rows(files: &[FileEntry], collapsed: &HashSet<String>) -> Vec<TreeRow> {
    // Group children by parent directory path ("" for root)
    let mut by_parent: BTreeMap<String, Vec<FileEntry>> = BTreeMap::new();
    for entry in files {
        let parent = match entry.path.rsplit_once('/') {
            Some((p, _)) => p.to_string(),
            None => String::new(),
        };
        by_parent.entry(parent).or_default().push(entry.clone());
    }
    for children in by_parent.values_mut() {
        children.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        });
    }

    fn walk_level(
        parent: &str,
        depth: usize,
        by_parent: &BTreeMap<String, Vec<FileEntry>>,
        collapsed: &HashSet<String>,
        out: &mut Vec<TreeRow>,
    ) {
        let Some(children) = by_parent.get(parent) else {
            return;
        };
        for child in children {
            let is_dir = child.is_dir;
            let path = child.path.clone();
            out.push(TreeRow {
                entry: child.clone(),
                depth,
            });
            if is_dir && !collapsed.contains(&path) {
                walk_level(&path, depth + 1, by_parent, collapsed, out);
            }
        }
    }

    let mut out = Vec::new();
    walk_level("", 0, &by_parent, collapsed, &mut out);
    out
}

fn copy_to_clipboard(text: String) {
    if let Some(win) = web_sys::window() {
        let nav = win.navigator();
        let cb = nav.clipboard();
        let _ = cb.write_text(&text);
    }
}

fn main() {
    console_error_panic_hook::set_once();
    mount_to_body(App);
}

#[component]
fn App() -> impl IntoView {
    // Workspace layout sizes (resizable)
    let (tree_width, set_tree_width) = signal(250_i32);
    let (pdf_width, set_pdf_width) = signal(440_i32);
    let (chat_width, set_chat_width) = signal(360_i32);
    let (log_height, set_log_height) = signal(180_i32);
    let (dragging_split, set_dragging_split) = signal(Option::<&'static str>::None);

    // Project state
    let (project, set_project) = signal(Option::<ProjectSummary>::None);
    let (active_file, set_active_file) = signal(Option::<String>::None);
    let (collapsed_dirs, set_collapsed_dirs) = signal(HashSet::<String>::new());
    let (save_status, set_save_status) = signal("No project open".to_string());
    let (status_banner, set_status_banner) = signal(Option::<(bool, String)>::None);

    // Compiler state
    let (compiling, set_compiling) = signal(false);
    let (compile_result, set_compile_result) = signal(Option::<CompileResult>::None);
    let (log_tab_raw, set_log_tab_raw) = signal(false);
    let (pdf_zoom, set_pdf_zoom) = signal(1.15_f64);
    let (pdf_stale, set_pdf_stale) = signal(false);

    // AI Assistant state (on-demand activation + chat window)
    let (ai_enabled, set_ai_enabled) = signal(false);
    let (chat_open, set_chat_open) = signal(false);
    let (chat_messages, set_chat_messages) = signal(Vec::<UiChatMessage>::new());
    let (chat_input, set_chat_input) = signal(String::new());
    let (chat_attach_build, set_chat_attach_build) = signal(true);
    let (chat_busy, set_chat_busy) = signal(false);
    let (proposal_seq, set_proposal_seq) = signal(1_u64);
    let (ai_provider, set_ai_provider) = signal(AiProviderKind::Ollama);
    let (ai_status, set_ai_status) = signal(AiProviderStatus::default());
    let (selected_model, set_selected_model) = signal(String::new());
    let (ai_busy, set_ai_busy) = signal(false);
    let (ai_drawer, set_ai_drawer) = signal(AiInputDrawer::None);
    let (custom_instruction, set_custom_instruction) = signal(String::new());
    let (draft_target, set_draft_target) = signal(AiActionKind::DraftAbstract);
    let (notes_input, set_notes_input) = signal(String::new());
    let (reviewer_comment, set_reviewer_comment) = signal(String::new());
    let (selection_char_count, set_selection_char_count) = signal(0_usize);
    let (selection_lines, set_selection_lines) = signal(Option::<(u32, u32)>::None);
    let (ai_response, set_ai_response) = signal(Option::<AiResponse>::None);
    let (selection_review, set_selection_review) = signal(Option::<SelectionChangedReview>::None);

    // Settings & TeX Updater state
    let (settings, set_settings) = signal(AppSettings::default());
    let (tex_detection, set_tex_detection) = signal(TexDetectionReport::default());
    let (interval_input, set_interval_input) = signal("604800".to_string());
    let (managed_dir_input, set_managed_dir_input) = signal(String::new());
    let (managed_repo_input, set_managed_repo_input) = signal(String::new());
    let (ollama_url_input, set_ollama_url_input) = signal("http://127.0.0.1:11434".to_string());
    let (gemini_auth_mode, set_gemini_auth_mode) = signal(GeminiAuthMode::ApiKey);
    let (gemini_key_input, set_gemini_key_input) = signal(String::new());
    let (gemini_url_input, set_gemini_url_input) = signal(DEFAULT_GEMINI_BASE_URL.to_string());
    let (gemini_client_id_input, set_gemini_client_id_input) = signal(String::new());
    let (gemini_client_secret_input, set_gemini_client_secret_input) = signal(String::new());
    let (oauth_busy, set_oauth_busy) = signal(false);
    let (openai_url_input, set_openai_url_input) = signal(DEFAULT_OPENAI_BASE_URL.to_string());
    let (openai_key_input, set_openai_key_input) = signal(String::new());
    let (updater_busy, set_updater_busy) = signal(false);

    // Dialogs
    let new_proj_dialog_ref = NodeRef::<leptos::html::Dialog>::new();
    let settings_dialog_ref = NodeRef::<leptos::html::Dialog>::new();
    let new_file_dialog_ref = NodeRef::<leptos::html::Dialog>::new();
    let rename_file_dialog_ref = NodeRef::<leptos::html::Dialog>::new();
    let (new_proj_name, set_new_proj_name) = signal("Journal Manuscript".to_string());
    let (default_projects_dir, set_default_projects_dir) = signal(String::new());
    let (new_proj_dir, set_new_proj_dir) = signal(String::new());
    let (template_catalog, set_template_catalog) = signal(Vec::<TemplateCatalogItem>::new());
    let (selected_template_id, set_selected_template_id) = signal("generic-manuscript".to_string());
    let (template_search, set_template_search) = signal(String::new());
    let (template_category_filter, set_template_category_filter) =
        signal(Option::<TemplateCategory>::None);
    let (template_modal_tab, set_template_modal_tab) = signal("catalog".to_string());
    let (overleaf_url_input, set_overleaf_url_input) = signal(String::new());
    let (template_import_busy, set_template_import_busy) = signal(false);
    let (template_modal_error, set_template_modal_error) = signal(Option::<String>::None);
    let (new_file_path, set_new_file_path) = signal("sections/new_section.tex".to_string());
    let (new_file_is_dir, set_new_file_is_dir) = signal(false);
    let (rename_old_path, set_rename_old_path) = signal(String::new());
    let (rename_new_path, set_rename_new_path) = signal(String::new());

    let refresh_pdf = move |proj_dir: String| {
        spawn_local(async move {
            match pdf_load_from_project(&proj_dir, "pdf-preview-container").await {
                Ok(pages) => {
                    if pages > 0 {
                        set_pdf_zoom.set(pdf_get_zoom());
                    }
                }
                Err(e) => {
                    set_status_banner.set(Some((true, format!("PDF load error: {e}"))));
                }
            }
        });
    };

    let open_file_in_editor = move |proj_dir: String, rel_path: String, line: Option<u32>| {
        spawn_local(async move {
            // Flush unsaved buffer before switching files so debounced edits aren't lost
            if save_status.get_untracked() == "Unsaved..." {
                if let (Some(cur_proj), Some(cur_rel)) =
                    (project.get_untracked(), active_file.get_untracked())
                {
                    if cur_proj.root_dir == proj_dir && cur_rel != rel_path {
                        monaco_cancel_pending_autosave();
                        let buf = monaco_get_content();
                        let _ = write_project_file(&cur_proj.root_dir, &cur_rel, &buf).await;
                    }
                }
            } else {
                monaco_cancel_pending_autosave();
            }

            match read_project_file(&proj_dir, &rel_path).await {
                Ok(content) => {
                    set_active_file.set(Some(rel_path.clone()));
                    monaco_set_content(&content, &rel_path);
                    set_save_status.set("Saved".to_string());
                    if let Some(ln) = line {
                        TimeoutFuture::new(30).await;
                        monaco_reveal_line(ln);
                    }
                }
                Err(e) => {
                    set_status_banner.set(Some((true, format!("Could not open {rel_path}: {e}"))));
                }
            }
        });
    };

    let sync_to_source_location =
        move |proj_dir: String, rel_path: String, line: u32, matched_text: Option<String>| {
            let norm_target = rel_path.trim_start_matches("./").replace('\\', "/");
            let current_active = active_file
                .get_untracked()
                .map(|a| a.trim_start_matches("./").replace('\\', "/"));
            let hint_text = matched_text.unwrap_or_default();
            if current_active.as_deref() == Some(norm_target.as_str()) {
                monaco_reveal_and_highlight_line(line, &hint_text);
                return;
            }
            spawn_local(async move {
                if save_status.get_untracked() == "Unsaved..." {
                    if let (Some(cur_proj), Some(cur_rel)) =
                        (project.get_untracked(), active_file.get_untracked())
                    {
                        if cur_proj.root_dir == proj_dir && cur_rel != norm_target {
                            monaco_cancel_pending_autosave();
                            let buf = monaco_get_content();
                            let _ = write_project_file(&cur_proj.root_dir, &cur_rel, &buf).await;
                        }
                    }
                } else {
                    monaco_cancel_pending_autosave();
                }

                match read_project_file(&proj_dir, &norm_target).await {
                    Ok(content) => {
                        set_active_file.set(Some(norm_target.clone()));
                        monaco_set_content(&content, &norm_target);
                        set_save_status.set("Saved".to_string());
                        TimeoutFuture::new(35).await;
                        monaco_reveal_and_highlight_line(line, &hint_text);
                    }
                    Err(e) => {
                        set_status_banner
                            .set(Some((true, format!("Could not open {norm_target}: {e}"))));
                    }
                }
            });
        };

    let refresh_project_symbols = move |proj_dir: String| {
        spawn_local(async move {
            if let Ok(outline) = get_project_symbols(&proj_dir).await {
                monaco_set_project_symbols(&outline);
            }
        });
    };

    let load_project_into_ui = move |summary: ProjectSummary| {
        let root = summary.root_dir.clone();
        let main_file = summary.config.main_file.clone();
        let has_pdf = summary.has_compiled_pdf;
        set_project.set(Some(summary));
        set_compile_result.set(None);
        set_pdf_stale.set(false);
        open_file_in_editor(root.clone(), main_file, None);
        refresh_project_symbols(root.clone());
        if has_pdf {
            refresh_pdf(root);
        } else {
            spawn_local(async move {
                let _ = pdf_load_from_base64("", "pdf-preview-container").await;
            });
        }
    };

    let refresh_ai_provider = move |provider: AiProviderKind, preferred_model: Option<String>| {
        spawn_local(async move {
            let st = check_ai_status(provider).await.unwrap_or_default();
            let chosen = preferred_model
                .filter(|m| !m.is_empty() && (st.models.is_empty() || st.models.contains(m)))
                .or_else(|| st.models.first().cloned())
                .unwrap_or_else(|| {
                    if provider == AiProviderKind::Gemini {
                        DEFAULT_GEMINI_MODEL.to_string()
                    } else {
                        String::new()
                    }
                });
            set_selected_model.set(chosen);
            set_ai_status.set(st);
        });
    };

    // Initial mount: Monaco + settings + Ollama check + default template project dir
    Effect::new(move |_| {
        monaco_mount_into("monaco-editor-host");

        let dirty_cb = Closure::wrap(Box::new(move || {
            if project.get_untracked().is_some() && active_file.get_untracked().is_some() {
                set_save_status.set("Unsaved...".to_string());
            }
        }) as Box<dyn FnMut()>);
        monaco_on_dirty(dirty_cb.as_ref().unchecked_ref());
        dirty_cb.forget();

        let autosave_cb = Closure::wrap(Box::new(move |new_val: String| {
            let Some(proj) = project.get_untracked() else {
                return;
            };
            let Some(rel) = active_file.get_untracked() else {
                return;
            };
            let root = proj.root_dir;
            spawn_local(async move {
                match write_project_file(&root, &rel, &new_val).await {
                    Ok(()) => set_save_status.set("Autosaved".to_string()),
                    Err(e) => set_save_status.set(format!("Save error: {e}")),
                }
            });
        }) as Box<dyn FnMut(String)>);
        monaco_on_autosave(autosave_cb.as_ref().unchecked_ref());
        autosave_cb.forget();

        let sel_cb = Closure::wrap(Box::new(move |val: wasm_bindgen::JsValue| {
            if let Ok(info) = serde_wasm_bindgen::from_value::<tauri_api::SelectionSummary>(val) {
                set_selection_lines.set(if !info.has_selection {
                    None
                } else {
                    Some((info.start_line, info.end_line))
                });
                set_selection_char_count.set(info.selected_length);
            }
        }) as Box<dyn FnMut(wasm_bindgen::JsValue)>);
        monaco_on_selection_change(sel_cb.as_ref().unchecked_ref());
        sel_cb.forget();

        let pdf_sync_cb = Closure::wrap(Box::new(move |val: wasm_bindgen::JsValue| {
            let Ok(ev) = serde_wasm_bindgen::from_value::<tauri_api::PdfSyncEvent>(val) else {
                return;
            };
            let Some(proj) = project.get_untracked() else {
                return;
            };
            let root = proj.root_dir;
            spawn_local(async move {
                match sync_pdf_to_source(
                    &root,
                    ev.page,
                    ev.pdf_x_pt,
                    ev.pdf_y_pt,
                    &ev.selected_text,
                )
                .await
                {
                    Ok(Some(target)) => {
                        let msg = format!(
                            "Synced PDF -> {}:{} ({})",
                            target.file, target.line, target.method
                        );
                        sync_to_source_location(root, target.file, target.line, target.matched_text);
                        set_status_banner.set(Some((false, msg)));
                    }
                    Ok(None) => {
                        if !ev.selected_text.is_empty() {
                            set_status_banner.set(Some((
                                true,
                                "Could not match that PDF selection to a .tex line (try recompiling PDF for SyncTeX).".to_string(),
                            )));
                        }
                    }
                    Err(e) => {
                        set_status_banner.set(Some((true, format!("PDF sync failed: {e}"))));
                    }
                }
            });
        }) as Box<dyn FnMut(wasm_bindgen::JsValue)>);
        pdf_on_sync_to_source(pdf_sync_cb.as_ref().unchecked_ref());
        pdf_sync_cb.forget();

        spawn_local(async move {
            if let Ok(def_dir) = get_default_projects_dir().await {
                set_default_projects_dir.set(def_dir.clone());
                set_new_proj_dir.set(format!("{def_dir}/journal_manuscript"));
            }
            if let Ok(s) = get_settings().await {
                set_ai_enabled.set(s.ai_enabled);
                set_ai_provider.set(s.ai_provider);
                set_ollama_url_input.set(s.ollama_url.clone());
                set_gemini_auth_mode.set(s.gemini_auth_mode);
                set_gemini_key_input.set(s.gemini_api_key.clone());
                set_gemini_url_input.set(s.gemini_base_url.clone());
                set_gemini_client_id_input.set(s.gemini_oauth_client_id.clone());
                set_gemini_client_secret_input.set(s.gemini_oauth_client_secret.clone());
                set_openai_url_input.set(s.openai_base_url.clone());
                set_openai_key_input.set(s.openai_api_key.clone());
                set_interval_input.set(s.scheduler.interval_seconds.to_string());
                set_managed_dir_input.set(s.app_managed_tex.install_dir.clone());
                set_managed_repo_input.set(s.app_managed_tex.repository.clone());
                let active_prov = s.ai_provider;
                let preferred = match active_prov {
                    AiProviderKind::Ollama => s.selected_model.clone(),
                    AiProviderKind::Gemini => s
                        .gemini_model
                        .clone()
                        .or_else(|| Some(DEFAULT_GEMINI_MODEL.to_string())),
                    AiProviderKind::OpenAiCompatible => s.openai_model.clone(),
                };
                set_settings.set(s);
                refresh_ai_provider(active_prov, preferred);
            }
            if let Ok(rep) = detect_system_tex().await {
                set_tex_detection.set(rep);
            }
            if let Ok(cat) = list_template_catalog().await {
                set_template_catalog.set(cat);
            }
        });
    });

    // Save current buffer helper before compile/export
    let flush_current_file = move || async move {
        if let (Some(proj), Some(rel)) = (project.get_untracked(), active_file.get_untracked()) {
            monaco_cancel_pending_autosave();
            let content = monaco_get_content();
            let _ = write_project_file(&proj.root_dir, &rel, &content).await;
            set_save_status.set("Saved".to_string());
        }
    };

    let run_compile_now = move || {
        let Some(proj) = project.get_untracked() else {
            return;
        };
        set_compiling.set(true);
        set_status_banner.set(None);
        let root = proj.root_dir.clone();
        spawn_local(async move {
            flush_current_file().await;
            match compile_project(&root).await {
                Ok(res) => {
                    let ok = res.success;
                    let pdf_updated = res.pdf_updated;
                    let has_pdf = res.has_pdf;
                    set_pdf_stale.set(!ok && has_pdf);
                    set_compile_result.set(Some(res));
                    if ok && pdf_updated {
                        refresh_pdf(root.clone());
                        refresh_project_symbols(root);
                        set_status_banner
                            .set(Some((false, "Compilation succeeded; PDF updated.".to_string())));
                    } else if !ok && has_pdf {
                        set_status_banner.set(Some((
                            true,
                            "Build failed. Showing last successful PDF; check diagnostics below."
                                .to_string(),
                        )));
                    } else if !ok {
                        set_status_banner.set(Some((
                            true,
                            "Build failed. Check diagnostics below.".to_string(),
                        )));
                    }
                }
                Err(e) => {
                    set_status_banner.set(Some((true, format!("Compiler invocation error: {e}"))));
                }
            }
            set_compiling.set(false);
        });
    };

    let trigger_compile = move |_| {
        run_compile_now();
    };

    let send_chat_query = move |query_text: String| {
        let q = query_text.trim().to_string();
        if q.is_empty() {
            return;
        }
        let provider = ai_provider.get_untracked();
        let status = ai_status.get_untracked();
        if !status.connected {
            set_status_banner.set(Some((
                true,
                status.error.unwrap_or_else(|| {
                    format!("{} is not connected. Configure it in Settings.", provider.display_name())
                }),
            )));
            return;
        }
        let model = selected_model.get_untracked();
        if model.is_empty() {
            set_status_banner.set(Some((
                true,
                format!("Select a model for {} in the top bar first.", provider.display_name()),
            )));
            return;
        }

        let history: Vec<AiChatTurn> = chat_messages
            .get_untracked()
            .into_iter()
            .rev()
            .take(10)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|m| AiChatTurn {
                role: m.role,
                content: m.content,
            })
            .collect();

        set_chat_messages.update(|msgs| {
            msgs.push(UiChatMessage {
                role: ChatRole::User,
                content: q.clone(),
                context_summary: String::new(),
                proposals: Vec::new(),
            });
        });
        set_chat_input.set(String::new());
        set_chat_busy.set(true);

        let proj_dir = project.get_untracked().map(|p| p.root_dir);
        let act_file = active_file.get_untracked();
        let act_content = act_file.as_ref().map(|_| monaco_get_content());
        let (diags, log_tail) = if chat_attach_build.get_untracked() {
            if let Some(res) = compile_result.get_untracked() {
                let tail: String = res
                    .raw_log
                    .lines()
                    .rev()
                    .take(120)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join("\n");
                (res.diagnostics, Some(tail))
            } else {
                (Vec::new(), None)
            }
        } else {
            (Vec::new(), None)
        };

        let seq_ref = set_proposal_seq;
        let _ = seq_ref;
        let was_enabled = ai_enabled.get_untracked();
        if !was_enabled {
            set_ai_enabled.set(true);
        }
        spawn_local(async move {
            if !was_enabled {
                if let Ok(saved) = set_ai_enabled_cmd(true).await {
                    set_settings.set(saved);
                }
            }
            match run_ai_chat(
                provider,
                &model,
                proj_dir.as_deref(),
                act_file.as_deref(),
                act_content.as_deref(),
                &q,
                &history,
                &diags,
                log_tail.as_deref(),
            )
            .await
            {
                Ok(resp) => {
                    let proposals: Vec<UiProposal> = resp
                        .proposed_edits
                        .into_iter()
                        .map(|edit| {
                            let id = proposal_seq.get_untracked();
                            set_proposal_seq.set(id + 1);
                            UiProposal {
                                id,
                                edit,
                                decision: ProposalDecision::Pending,
                            }
                        })
                        .collect();
                    set_chat_messages.update(|msgs| {
                        msgs.push(UiChatMessage {
                            role: ChatRole::Assistant,
                            content: resp.reply,
                            context_summary: resp.context_summary,
                            proposals,
                        });
                    });
                }
                Err(e) => {
                    set_chat_messages.update(|msgs| {
                        msgs.push(UiChatMessage {
                            role: ChatRole::Assistant,
                            content: format!("Error contacting AI: {e}"),
                            context_summary: String::new(),
                            proposals: Vec::new(),
                        });
                    });
                }
            }
            set_chat_busy.set(false);
        });
    };

    let apply_chat_proposal = move |proposal_id: u64, edit: ProposedFileEdit, force: bool, rebuild_after: bool| {
        let Some(proj) = project.get_untracked() else {
            return;
        };
        let proj_dir = proj.root_dir.clone();
        let file_path = edit.file_path.clone();
        let orig_snap = edit.original_snapshot.clone();
        let proposed = edit.proposed_content.clone();
        let hunks = edit.hunks.clone();

        spawn_local(async move {
            let norm_target = file_path.trim_start_matches("./").replace('\\', "/");
            let is_active_open = active_file
                .get_untracked()
                .map(|a| a.trim_start_matches("./").replace('\\', "/") == norm_target)
                .unwrap_or(false);
            // Flush open file if it's the target so disk matches editor before patching
            if is_active_open {
                let current_buf = monaco_get_content();
                let _ = write_project_file(&proj_dir, &norm_target, &current_buf).await;
            }

            match apply_chat_file_edit(&proj_dir, &norm_target, &orig_snap, &proposed, &hunks, force).await {
                Ok(written) => {
                    let still_active = active_file
                        .get_untracked()
                        .map(|a| a.trim_start_matches("./").replace('\\', "/") == norm_target)
                        .unwrap_or(false);
                    if still_active && !written.is_empty() {
                        monaco_apply_content_preserving_undo(&written);
                        set_save_status.set("Saved".to_string());
                    }
                    if let Ok(files) = list_project_files(&proj_dir).await {
                        if let Some(mut cur) = project.get_untracked() {
                            cur.files = files;
                            set_project.set(Some(cur));
                        }
                    }
                    set_chat_messages.update(|msgs| {
                        for m in msgs.iter_mut() {
                            for p in m.proposals.iter_mut() {
                                if p.id == proposal_id {
                                    p.decision = ProposalDecision::Applied;
                                }
                            }
                        }
                    });
                    set_status_banner.set(Some((
                        false,
                        format!(
                            "Applied approved edit to {file_path}{}.",
                            if rebuild_after { " and rebuilding PDF" } else { "" }
                        ),
                    )));
                    if rebuild_after {
                        run_compile_now();
                    }
                }
                Err(e) if e.starts_with("FILE_CHANGED_SINCE_PROPOSAL") => {
                    set_chat_messages.update(|msgs| {
                        for m in msgs.iter_mut() {
                            for p in m.proposals.iter_mut() {
                                if p.id == proposal_id {
                                    p.decision = ProposalDecision::Conflict(e.clone());
                                }
                            }
                        }
                    });
                }
                Err(e) => {
                    set_status_banner.set(Some((true, format!("Failed applying edit: {e}"))));
                }
            }
        });
    };

    let launch_ai_action = move |action: AiActionKind| {
        if !ai_enabled.get_untracked() {
            set_status_banner.set(Some((
                true,
                "AI Assistant is OFF. Click 'AI: OFF' in the top bar when you want to activate AI."
                    .to_string(),
            )));
            return;
        }
        let provider = ai_provider.get_untracked();
        let status = ai_status.get_untracked();
        if !status.connected {
            let msg = match provider {
                AiProviderKind::Ollama => {
                    "Ollama is offline. Start Ollama locally or switch to Gemini AI / OpenAI-Compatible in the top bar or Settings (editor, compiler, and export continue working offline)."
                        .to_string()
                }
                AiProviderKind::Gemini => status.error.unwrap_or_else(|| {
                    "Gemini AI is not configured. Open Settings to get a free API key or sign in with Google OAuth."
                        .to_string()
                }),
                AiProviderKind::OpenAiCompatible => status.error.unwrap_or_else(|| {
                    "OpenAI-compatible endpoint is unreachable. Check Base URL and API key in Settings."
                        .to_string()
                }),
            };
            set_status_banner.set(Some((true, msg)));
            return;
        }
        let model = selected_model.get_untracked();
        if model.is_empty() {
            set_status_banner.set(Some((
                true,
                format!("No model selected for {}.", provider.display_name()),
            )));
            return;
        }
        let sel = monaco_get_selection_info();
        let needs_selection = !matches!(
            action,
            AiActionKind::DraftAbstract | AiActionKind::DraftDiscussion
        );
        if needs_selection && sel.text.trim().is_empty() {
            set_status_banner.set(Some((
                true,
                "Select a passage in the editor first before invoking this AI action.".to_string(),
            )));
            return;
        }

        let req = AiRequest {
            provider,
            model,
            action,
            selected_text: sel.text,
            custom_instruction: if action == AiActionKind::CustomInstruction {
                Some(custom_instruction.get_untracked())
            } else {
                None
            },
            notes_or_results: if matches!(
                action,
                AiActionKind::DraftAbstract
                    | AiActionKind::DraftDiscussion
                    | AiActionKind::ReviewerRevision
            ) {
                Some(notes_input.get_untracked())
            } else {
                None
            },
            reviewer_comment: if action == AiActionKind::ReviewerRevision {
                Some(reviewer_comment.get_untracked())
            } else {
                None
            },
            file_path: active_file.get_untracked(),
            start_offset: Some(sel.start_offset),
            end_offset: Some(sel.end_offset),
        };

        set_ai_busy.set(true);
        set_ai_response.set(None);
        set_selection_review.set(None);
        spawn_local(async move {
            match run_ai_assist(&req).await {
                Ok(resp) => set_ai_response.set(Some(resp)),
                Err(e) => set_status_banner.set(Some((true, format!("AI request failed: {e}")))),
            }
            set_ai_busy.set(false);
        });
    };

    let accept_ai_edit = move |_| {
        let Some(resp) = ai_response.get_untracked() else {
            return;
        };
        let current_doc = monaco_get_content();
        let start = resp.start_offset.unwrap_or(0);
        let end = resp.end_offset.unwrap_or(0);
        let expected = resp.original_text.clone();
        let proposed = resp.proposed_text.clone();
        let resp_clone = resp.clone();

        spawn_local(async move {
            match verify_and_apply_ai_edit(&current_doc, start, end, &expected, &proposed).await {
                Ok(new_doc) => {
                    monaco_apply_content_preserving_undo(&new_doc);
                    set_ai_response.set(None);
                    set_selection_review.set(None);
                    set_status_banner.set(Some((false, "Applied AI edit to original selection.".to_string())));
                }
                Err(_) => {
                    // Selection changed while AI was working! Surface review card with affected text
                    let chars: Vec<char> = current_doc.chars().collect();
                    let clamped_start = start.min(chars.len());
                    let clamped_end = end.min(chars.len()).max(clamped_start);
                    let current_slice: String = chars[clamped_start..clamped_end].iter().collect();
                    set_selection_review.set(Some(SelectionChangedReview {
                        current_range_text: current_slice,
                        response: resp_clone,
                    }));
                }
            }
        });
    };

    // Global pointer move/up handlers for smooth split resizing
    let on_workspace_pointer_move = move |ev: web_sys::PointerEvent| {
        let Some(kind) = dragging_split.get_untracked() else {
            return;
        };
        let win_w = web_sys::window()
            .and_then(|w| w.inner_width().ok())
            .and_then(|v| v.as_f64())
            .unwrap_or(1400.0) as i32;
        let win_h = web_sys::window()
            .and_then(|w| w.inner_height().ok())
            .and_then(|v| v.as_f64())
            .unwrap_or(900.0) as i32;

        match kind {
            "tree" => set_tree_width.set(ev.client_x().clamp(160, 480)),
            "pdf" => set_pdf_width.set((win_w - ev.client_x()).clamp(260, 820)),
            "chat" => {
                let right_edge = win_w - pdf_width.get_untracked();
                set_chat_width.set((right_edge - ev.client_x()).clamp(260, 640));
            }
            "log" => set_log_height.set((win_h - ev.client_y() - 28).clamp(90, 460)),
            _ => {}
        }
    };

    let on_workspace_pointer_up = move |_: web_sys::PointerEvent| {
        set_dragging_split.set(None);
    };

    view! {
        <div class="app-shell">
            {move || dragging_split.get().map(|kind| {
                let cursor = if kind == "log" { "row-resize" } else { "col-resize" };
                view! {
                    <div
                        class="split-drag-overlay"
                        style:cursor=cursor
                        on:pointermove=on_workspace_pointer_move
                        on:pointerup=on_workspace_pointer_up
                        on:pointercancel=on_workspace_pointer_up
                    ></div>
                }
            })}
            // TOP TOOLBAR
            <header class="top-toolbar">
                <span class="app-title">
                    <img src="/icon.png" alt="" class="app-title-icon" />
                    <span>"LaTeX Manuscript Editor"</span>
                </span>
                <div class="toolbar-group">
                    <button
                        type="button"
                        on:click=move |_| {
                            set_template_modal_error.set(None);
                            if template_catalog.get_untracked().is_empty() {
                                spawn_local(async move {
                                    if let Ok(cat) = list_template_catalog().await {
                                        set_template_catalog.set(cat);
                                    }
                                });
                            }
                            if let Some(d) = new_proj_dialog_ref.get() {
                                let _ = d.show_modal();
                            }
                        }
                    >"Template Library"</button>
                    <button
                        type="button"
                        on:click=move |_| {
                            spawn_local(async move {
                                if let Ok(Some(zip_path)) = pick_zip_dialog().await {
                                    let base = get_default_projects_dir().await.unwrap_or_else(|_| "/tmp".to_string());
                                    let stem = zip_path
                                        .rsplit('/')
                                        .next()
                                        .unwrap_or("imported")
                                        .trim_end_matches(".zip");
                                    let target = format!("{base}/{}", sanitize_slug(stem));
                                    match import_project_zip(&zip_path, &target).await {
                                        Ok(summary) => {
                                            load_project_into_ui(summary);
                                            set_status_banner.set(Some((false, format!("Imported ZIP project into {target}"))));
                                        }
                                        Err(e) => set_status_banner.set(Some((true, format!("ZIP import rejected: {e}")))),
                                    }
                                }
                            });
                        }
                    >"Import ZIP"</button>
                    <button
                        type="button"
                        on:click=move |_| {
                            spawn_local(async move {
                                if let Ok(Some(dir)) = pick_folder_dialog().await {
                                    match open_project(&dir).await {
                                        Ok(summary) => load_project_into_ui(summary),
                                        Err(e) => set_status_banner.set(Some((true, format!("Open failed: {e}")))),
                                    }
                                }
                            });
                        }
                    >"Open Folder"</button>
                    <button
                        type="button"
                        disabled=move || project.get().is_none()
                        on:click=move |_| {
                            let Some(proj) = project.get_untracked() else { return; };
                            let default_name = format!("{}.zip", sanitize_slug(&proj.config.name));
                            spawn_local(async move {
                                flush_current_file().await;
                                if let Ok(Some(out_zip)) = save_zip_dialog(&default_name).await {
                                    match export_project_zip(&proj.root_dir, &out_zip).await {
                                        Ok(()) => set_status_banner.set(Some((false, format!("Exported source ZIP to {out_zip}")))),
                                        Err(e) => set_status_banner.set(Some((true, format!("Export ZIP failed: {e}")))),
                                    }
                                }
                            });
                        }
                    >"Export ZIP"</button>
                    <button
                        type="button"
                        disabled=move || project.get().is_none()
                        on:click=move |_| {
                            let Some(proj) = project.get_untracked() else { return; };
                            let default_name = format!("{}.pdf", sanitize_slug(&proj.config.name));
                            spawn_local(async move {
                                if let Ok(Some(out_pdf)) = save_pdf_dialog(&default_name).await {
                                    match export_compiled_pdf(&proj.root_dir, &out_pdf).await {
                                        Ok(()) => set_status_banner.set(Some((false, format!("Exported PDF to {out_pdf}")))),
                                        Err(e) => set_status_banner.set(Some((true, format!("Export PDF failed: {e}")))),
                                    }
                                }
                            });
                        }
                    >"Export PDF"</button>
                </div>

                <div class="toolbar-group">
                    <select
                        aria-label="TeX Engine"
                        disabled=move || project.get().is_none()
                        prop:value=move || {
                            project
                                .get()
                                .map(|p| p.config.engine.as_str().to_string())
                                .unwrap_or_else(|| "pdflatex".to_string())
                        }
                        on:change=move |ev| {
                            let val = event_target_value(&ev);
                            let Some(mut proj) = project.get_untracked() else { return; };
                            let engine = match val.as_str() {
                                "xelatex" => TexEngine::XeLaTeX,
                                "lualatex" => TexEngine::LuaLaTeX,
                                _ => TexEngine::PdfLaTeX,
                            };
                            let bib = proj.config.bib_backend;
                            let root = proj.root_dir.clone();
                            spawn_local(async move {
                                if let Ok(cfg) = set_compiler_options(&root, engine, bib).await {
                                    proj.config = cfg;
                                    set_project.set(Some(proj));
                                }
                            });
                        }
                    >
                        <option value="pdflatex">"pdfLaTeX"</option>
                        <option value="xelatex">"XeLaTeX"</option>
                        <option value="lualatex">"LuaLaTeX"</option>
                    </select>

                    <select
                        aria-label="Bibliography Backend"
                        disabled=move || project.get().is_none()
                        prop:value=move || {
                            project
                                .get()
                                .map(|p| p.config.bib_backend.as_str().to_string())
                                .unwrap_or_else(|| "biber".to_string())
                        }
                        on:change=move |ev| {
                            let val = event_target_value(&ev);
                            let Some(mut proj) = project.get_untracked() else { return; };
                            let bib = match val.as_str() {
                                "bibtex" => BibBackend::BibTeX,
                                _ => BibBackend::Biber,
                            };
                            let engine = proj.config.engine;
                            let root = proj.root_dir.clone();
                            spawn_local(async move {
                                if let Ok(cfg) = set_compiler_options(&root, engine, bib).await {
                                    proj.config = cfg;
                                    set_project.set(Some(proj));
                                }
                            });
                        }
                    >
                        <option value="biber">"Biber"</option>
                        <option value="bibtex">"BibTeX"</option>
                    </select>

                    <button
                        type="button"
                        class="primary"
                        disabled=move || project.get().is_none() || compiling.get()
                        on:click=trigger_compile
                    >
                        {move || if compiling.get() { "Compiling..." } else { "Compile PDF" }}
                    </button>
                </div>

                <div class="toolbar-group toolbar-spacer">
                    <button
                        type="button"
                        class=move || if ai_enabled.get() { "success" } else { "" }
                        title="Toggle AI Assistant active state"
                        on:click=move |_| {
                            let next = !ai_enabled.get_untracked();
                            set_ai_enabled.set(next);
                            if !next {
                                set_chat_open.set(false);
                            } else {
                                let prov = ai_provider.get_untracked();
                                let pref = selected_model.get_untracked();
                                refresh_ai_provider(prov, if pref.is_empty() { None } else { Some(pref) });
                            }
                            spawn_local(async move {
                                if let Ok(saved) = set_ai_enabled_cmd(next).await {
                                    set_settings.set(saved);
                                }
                            });
                        }
                    >
                        {move || if ai_enabled.get() { "AI: ON" } else { "AI: OFF" }}
                    </button>
                    {move || if ai_enabled.get() {
                        view! {
                            <button
                                type="button"
                                class=move || if chat_open.get() { "primary" } else { "" }
                                on:click=move |_| set_chat_open.update(|v| *v = !*v)
                            >"AI Chat"</button>
                        }.into_any()
                    } else {
                        view! { <span></span> }.into_any()
                    }}
                    <select
                        aria-label="AI Provider"
                        class="ai-provider-select"
                        prop:value=move || match ai_provider.get() {
                            AiProviderKind::Ollama => "ollama",
                            AiProviderKind::Gemini => "gemini",
                            AiProviderKind::OpenAiCompatible => "openai",
                        }
                        on:change=move |ev| {
                            let val = event_target_value(&ev);
                            let next_prov = match val.as_str() {
                                "gemini" => AiProviderKind::Gemini,
                                "openai" => AiProviderKind::OpenAiCompatible,
                                _ => AiProviderKind::Ollama,
                            };
                            set_ai_provider.set(next_prov);
                            let mut s = settings.get_untracked();
                            s.ai_provider = next_prov;
                            let preferred = match next_prov {
                                AiProviderKind::Ollama => s.selected_model.clone(),
                                AiProviderKind::Gemini => s
                                    .gemini_model
                                    .clone()
                                    .or_else(|| Some(DEFAULT_GEMINI_MODEL.to_string())),
                                AiProviderKind::OpenAiCompatible => s.openai_model.clone(),
                            };
                            spawn_local(async move {
                                if let Ok(saved) = save_settings(&s).await {
                                    set_settings.set(saved);
                                }
                                refresh_ai_provider(next_prov, preferred);
                            });
                        }
                    >
                        <option value="ollama">"Ollama (Local)"</option>
                        <option value="gemini">"Gemini AI"</option>
                        <option value="openai">"OpenAI-Compatible"</option>
                    </select>
                    <span class="status-pill" title=move || ai_status.get().error.unwrap_or_default()>
                        <span class=move || if ai_status.get().connected { "dot online" } else { "dot offline" }></span>
                        {move || {
                            let st = ai_status.get();
                            match ai_provider.get() {
                                AiProviderKind::Ollama => if st.connected { "Ollama Online" } else { "Ollama Offline" },
                                AiProviderKind::Gemini => if st.connected { "Gemini Ready" } else { "Gemini Setup Needed" },
                                AiProviderKind::OpenAiCompatible => if st.connected { "OpenAI API Ready" } else { "OpenAI API Offline" },
                            }
                        }}
                    </span>
                    <select
                        aria-label="AI Model"
                        class="ai-model-select"
                        disabled=move || ai_status.get().models.is_empty()
                        prop:value=move || selected_model.get()
                        on:change=move |ev| {
                            let m = event_target_value(&ev);
                            set_selected_model.set(m.clone());
                            let mut s = settings.get_untracked();
                            match ai_provider.get_untracked() {
                                AiProviderKind::Ollama => s.selected_model = Some(m),
                                AiProviderKind::Gemini => s.gemini_model = Some(m),
                                AiProviderKind::OpenAiCompatible => s.openai_model = Some(m),
                            }
                            spawn_local(async move {
                                if let Ok(saved) = save_settings(&s).await {
                                    set_settings.set(saved);
                                }
                            });
                        }
                    >
                        {move || {
                            let models = ai_status.get().models;
                            if models.is_empty() {
                                vec![view! { <option value="">"(No models)"</option> }.into_any()]
                            } else {
                                models
                                    .into_iter()
                                    .map(|m| {
                                        let label = m.clone();
                                        view! { <option value=m>{label}</option> }.into_any()
                                    })
                                    .collect()
                            }
                        }}
                    </select>
                    <button
                        type="button"
                        on:click=move |_| {
                            if let Some(d) = settings_dialog_ref.get() {
                                let _ = d.show_modal();
                            }
                        }
                    >"Settings"</button>
                </div>
            </header>

            // RESIZABLE 3-PANE WORKSPACE
            <main class="workspace-area">
                // LEFT: PROJECT FILE TREE
                <aside class="pane" style:inline-size=move || format!("{}px", tree_width.get()) style:flex-shrink="0">
                    <div class="pane-header">
                        <span>"Project Files"</span>
                        <div class="toolbar-group">
                            <button
                                type="button"
                                class="icon-btn"
                                disabled=move || project.get().is_none()
                                on:click=move |_| {
                                    set_new_file_is_dir.set(false);
                                    set_new_file_path.set("sections/new_section.tex".to_string());
                                    if let Some(d) = new_file_dialog_ref.get() {
                                        let _ = d.show_modal();
                                    }
                                }
                            >"+ File"</button>
                        </div>
                    </div>
                    <div class="file-tree-list">
                        {move || {
                            let Some(proj) = project.get() else {
                                return view! {
                                    <div class="pdf-empty">
                                        "Create a project from the generic journal template or import an existing LaTeX ZIP."
                                    </div>
                                }.into_any();
                            };
                            let main_rel = proj.config.main_file.clone();
                            let root_dir = proj.root_dir.clone();
                            let collapsed = collapsed_dirs.get();
                            let rows = build_hierarchical_rows(&proj.files, &collapsed);
                            view! {
                                <div>
                                    {rows.into_iter().map(|row| {
                                        let entry = row.entry;
                                        let depth = row.depth;
                                        let rel = entry.path.clone();
                                        let rel_click = rel.clone();
                                        let rel_toggle = rel.clone();
                                        let rel_main = rel.clone();
                                        let rel_ren = rel.clone();
                                        let rel_del = rel.clone();
                                        let root_click = root_dir.clone();
                                        let root_main = root_dir.clone();
                                        let root_del = root_dir.clone();
                                        let is_main = rel == main_rel;
                                        let is_tex = entry.kind == FileKind::Tex;
                                        let is_dir = entry.is_dir;
                                        let is_collapsed = collapsed.contains(&rel);
                                        let can_edit_text = !is_dir && entry.kind != FileKind::Figure && entry.kind != FileKind::Pdf;
                                        let (tag_label, tag_class) = match entry.kind {
                                            FileKind::Tex => ("tex", "tree-tag tex"),
                                            FileKind::Bib => ("bib", "tree-tag bib"),
                                            FileKind::StyleOrClass => ("cls", "tree-tag cls"),
                                            FileKind::Figure => ("fig", "tree-tag fig"),
                                            FileKind::Pdf => ("pdf", "tree-tag fig"),
                                            FileKind::Other => if is_dir { ("dir", "tree-tag dir") } else { ("txt", "tree-tag dir") },
                                        };
                                        let indent_px = 6 + depth * 14;

                                        view! {
                                            <div
                                                class=move || {
                                                    if is_dir {
                                                        "file-row folder-row"
                                                    } else if active_file.get().as_deref() == Some(rel.as_str()) {
                                                        "file-row active"
                                                    } else {
                                                        "file-row"
                                                    }
                                                }
                                                style:padding-inline-start=format!("{indent_px}px")
                                                on:click=move |_| {
                                                    if is_dir {
                                                        set_collapsed_dirs.update(|set| {
                                                            if !set.remove(&rel_toggle) {
                                                                set.insert(rel_toggle.clone());
                                                            }
                                                        });
                                                    } else if can_edit_text {
                                                        open_file_in_editor(root_click.clone(), rel_click.clone(), None);
                                                    }
                                                }
                                            >
                                                {if is_dir {
                                                    view! { <span class="tree-chevron">{if is_collapsed { "▸" } else { "▾" }}</span> }.into_any()
                                                } else {
                                                    view! { <span class="tree-chevron"></span> }.into_any()
                                                }}
                                                <span class=tag_class>{tag_label}</span>
                                                <span class="file-name" title=entry.path.clone()>{entry.name.clone()}</span>
                                                {if is_main {
                                                    view! { <span class="badge">"MAIN"</span> }.into_any()
                                                } else {
                                                    view! { <span></span> }.into_any()
                                                }}
                                                {if !is_dir {
                                                    view! {
                                                        <div class="file-actions">
                                                            {if is_tex && !is_main {
                                                                view! {
                                                                    <button
                                                                        type="button"
                                                                        class="icon-btn"
                                                                        title="Set as main .tex file"
                                                                        on:click=move |ev| {
                                                                            ev.stop_propagation();
                                                                            let r = root_main.clone();
                                                                            let p = rel_main.clone();
                                                                            spawn_local(async move {
                                                                                if let Ok(cfg) = set_main_file(&r, &p).await {
                                                                                    if let Some(mut cur) = project.get_untracked() {
                                                                                        cur.config = cfg;
                                                                                        set_project.set(Some(cur));
                                                                                    }
                                                                                }
                                                                            });
                                                                        }
                                                                    >"Main"</button>
                                                                }.into_any()
                                                            } else {
                                                                view! { <span></span> }.into_any()
                                                            }}
                                                            <button
                                                                type="button"
                                                                class="icon-btn"
                                                                title="Rename file"
                                                                on:click=move |ev| {
                                                                    ev.stop_propagation();
                                                                    set_rename_old_path.set(rel_ren.clone());
                                                                    set_rename_new_path.set(rel_ren.clone());
                                                                    if let Some(d) = rename_file_dialog_ref.get() {
                                                                        let _ = d.show_modal();
                                                                    }
                                                                }
                                                            >"Ren"</button>
                                                            {if !is_main {
                                                                view! {
                                                                    <button
                                                                        type="button"
                                                                        class="icon-btn"
                                                                        title="Delete file"
                                                                        on:click=move |ev| {
                                                                            ev.stop_propagation();
                                                                            let r = root_del.clone();
                                                                            let p = rel_del.clone();
                                                                            spawn_local(async move {
                                                                                if delete_project_file(&r, &p).await.is_ok() {
                                                                                    if let Ok(files) = list_project_files(&r).await {
                                                                                        if let Some(mut cur) = project.get_untracked() {
                                                                                            cur.files = files;
                                                                                            set_project.set(Some(cur));
                                                                                        }
                                                                                    }
                                                                                }
                                                                            });
                                                                        }
                                                                    >"Del"</button>
                                                                }.into_any()
                                                            } else {
                                                                view! { <span></span> }.into_any()
                                                            }}
                                                        </div>
                                                    }.into_any()
                                                } else {
                                                    view! { <span></span> }.into_any()
                                                }}
                                            </div>
                                        }
                                    }).collect_view()}
                                </div>
                            }.into_any()
                        }}
                    </div>
                </aside>

                <div
                    class="resizer-v"
                    on:pointerdown=move |_| set_dragging_split.set(Some("tree"))
                ></div>

                // CENTER: EDITOR + AI ASSISTANT + BUILD LOG
                <section class="center-pane">
                    <div class="pane-header">
                        <span>{move || active_file.get().unwrap_or_else(|| "No file selected".to_string())}</span>
                        <div class="toolbar-group">
                            <button type="button" class="icon-btn" on:click=move |_| monaco_trigger_undo()>"Undo"</button>
                            <button type="button" class="icon-btn" on:click=move |_| monaco_trigger_redo()>"Redo"</button>
                            <button type="button" class="icon-btn" on:click=move |_| monaco_trigger_find_replace()>"Find / Replace"</button>
                            <span class="badge muted">{move || save_status.get()}</span>
                        </div>
                    </div>

                    // AI Assistant Bar (shown only when AI is activated by user)
                    {move || if ai_enabled.get() {
                        view! {
                            <div class="ai-bar">
                                <span style="font-weight:600; color:var(--text-secondary);">"AI:"</span>
                                {move || selection_lines.get().map(|(s, e)| {
                                    view! { <span class="badge muted">{format!("L{s}-{e}")}</span> }
                                })}
                                <button type="button" disabled=move || ai_busy.get() on:click=move |_| launch_ai_action(AiActionKind::Proofread)>"Proofread"</button>
                                <button type="button" disabled=move || ai_busy.get() on:click=move |_| launch_ai_action(AiActionKind::ImproveClarity)>"Improve Clarity"</button>
                                <button type="button" disabled=move || ai_busy.get() on:click=move |_| launch_ai_action(AiActionKind::Shorten)>"Shorten"</button>
                                <button type="button" disabled=move || ai_busy.get() on:click=move |_| launch_ai_action(AiActionKind::SimpleAcademicEnglish)>"Simple English"</button>
                                <button type="button" disabled=move || ai_busy.get() on:click=move |_| launch_ai_action(AiActionKind::NotesToLatex)>"Notes -> LaTeX"</button>
                                <button type="button" disabled=move || ai_busy.get() on:click=move |_| launch_ai_action(AiActionKind::FixMath)>"Fix Math"</button>
                                <button type="button" disabled=move || ai_busy.get() on:click=move |_| launch_ai_action(AiActionKind::FormatTable)>"Format Table"</button>
                                <button type="button" disabled=move || ai_busy.get() on:click=move |_| launch_ai_action(AiActionKind::CheckCitations)>"Check Citations"</button>
                                <button
                                    type="button"
                                    on:click=move |_| {
                                        let cur = ai_drawer.get_untracked();
                                        set_ai_drawer.set(if cur == AiInputDrawer::CustomInstruction { AiInputDrawer::None } else { AiInputDrawer::CustomInstruction });
                                    }
                                >"Custom..."</button>
                                <button
                                    type="button"
                                    on:click=move |_| {
                                        let cur = ai_drawer.get_untracked();
                                        set_ai_drawer.set(if cur == AiInputDrawer::DraftSection { AiInputDrawer::None } else { AiInputDrawer::DraftSection });
                                    }
                                >"Draft Abstract/Discussion"</button>
                                <button
                                    type="button"
                                    on:click=move |_| {
                                        let cur = ai_drawer.get_untracked();
                                        set_ai_drawer.set(if cur == AiInputDrawer::ReviewerRevision { AiInputDrawer::None } else { AiInputDrawer::ReviewerRevision });
                                    }
                                >"Reviewer Revision"</button>
                            </div>
                        }.into_any()
                    } else {
                        view! { <div></div> }.into_any()
                    }}

                    // Status banner if present
                    {move || status_banner.get().map(|(is_err, msg)| {
                        view! {
                            <div class=if is_err { "error-banner" } else { "warning-banner" } style="margin:6px 10px 0;">
                                {msg}
                            </div>
                        }
                    })}

                    <div class="editor-and-diff">
                        <div id="monaco-editor-host" class="monaco-host"></div>

                        // AI Input Drawer / Diff Review Panel
                        {move || {
                            let drawer = ai_drawer.get();
                            let busy = ai_busy.get();
                            let resp_opt = ai_response.get();
                            let review_opt = selection_review.get();
                            if drawer == AiInputDrawer::None && !busy && resp_opt.is_none() && review_opt.is_none() {
                                return view! { <div></div> }.into_any();
                            }
                            view! {
                                <div class="ai-panel">
                                    {if drawer == AiInputDrawer::CustomInstruction {
                                        view! {
                                            <div class="ai-form-grid">
                                                <div class="row-inline">
                                                    <input
                                                        type="text"
                                                        style="flex:1;"
                                                        placeholder="Custom instruction for selected LaTeX text..."
                                                        prop:value=move || custom_instruction.get()
                                                        on:input=move |ev| set_custom_instruction.set(event_target_value(&ev))
                                                    />
                                                    <button type="button" class="primary" disabled=move || ai_busy.get() on:click=move |_| launch_ai_action(AiActionKind::CustomInstruction)>"Run Instruction"</button>
                                                </div>
                                            </div>
                                        }.into_any()
                                    } else if drawer == AiInputDrawer::DraftSection {
                                        view! {
                                            <div class="ai-form-grid">
                                                <div class="row-inline">
                                                    <select
                                                        on:change=move |ev| {
                                                            let v = event_target_value(&ev);
                                                            set_draft_target.set(if v == "discussion" { AiActionKind::DraftDiscussion } else { AiActionKind::DraftAbstract });
                                                        }
                                                    >
                                                        <option value="abstract">"Draft Abstract"</option>
                                                        <option value="discussion">"Draft Discussion"</option>
                                                    </select>
                                                    <button type="button" class="primary" disabled=move || ai_busy.get() on:click=move |_| launch_ai_action(draft_target.get_untracked())>"Generate Draft"</button>
                                                </div>
                                                <textarea
                                                    rows="3"
                                                    placeholder="Paste your empirical notes, metrics, and results here (AI will use only facts you supply)..."
                                                    prop:value=move || notes_input.get()
                                                    on:input=move |ev| set_notes_input.set(event_target_value(&ev))
                                                ></textarea>
                                            </div>
                                        }.into_any()
                                    } else if drawer == AiInputDrawer::ReviewerRevision {
                                        view! {
                                            <div class="ai-form-grid">
                                                <textarea
                                                    rows="2"
                                                    placeholder="Paste peer reviewer comment..."
                                                    prop:value=move || reviewer_comment.get()
                                                    on:input=move |ev| set_reviewer_comment.set(event_target_value(&ev))
                                                ></textarea>
                                                <textarea
                                                    rows="2"
                                                    placeholder="Optional extra notes/data for addressing the comment..."
                                                    prop:value=move || notes_input.get()
                                                    on:input=move |ev| set_notes_input.set(event_target_value(&ev))
                                                ></textarea>
                                                <div class="row-inline">
                                                    <span class="mono" style="color:var(--text-secondary);">
                                                        {move || format!("Selected chars: {}", selection_char_count.get())}
                                                    </span>
                                                    <button type="button" class="primary" disabled=move || ai_busy.get() on:click=move |_| launch_ai_action(AiActionKind::ReviewerRevision)>"Generate Edit + Reviewer Response"</button>
                                                </div>
                                            </div>
                                        }.into_any()
                                    } else {
                                        view! { <div></div> }.into_any()
                                    }}

                                    {if busy {
                                        view! { <div class="warning-banner">"Generating local AI proposal via Ollama..."</div> }.into_any()
                                    } else {
                                        view! { <div></div> }.into_any()
                                    }}

                                    {review_opt.map(|rev| {
                                        let force_resp = rev.response.clone();
                                        view! {
                                            <div class="warning-banner">
                                                <strong>"Selection Changed During AI Processing: "</strong>
                                                "The selected passage in your editor changed while the AI was working. Review the current text below before applying."
                                                <div class="mono" style="margin-top:6px;">
                                                    <div><strong>"Current editor text at selection range:"</strong></div>
                                                    <pre class="diff-box">{rev.current_range_text}</pre>
                                                    <div><strong>"Original snapshot sent to AI:"</strong></div>
                                                    <pre class="diff-box">{force_resp.original_text.clone()}</pre>
                                                </div>
                                                <div class="row-inline" style="margin-top:6px;">
                                                    <button
                                                        type="button"
                                                        class="danger"
                                                        on:click=move |_| {
                                                            let doc = monaco_get_content();
                                                            let start = force_resp.start_offset.unwrap_or(0);
                                                            let end = force_resp.end_offset.unwrap_or(0).min(doc.chars().count());
                                                            let chars: Vec<char> = doc.chars().collect();
                                                            let s = start.min(chars.len());
                                                            let e = end.max(s);
                                                            let prefix: String = chars[..s].iter().collect();
                                                            let suffix: String = chars[e..].iter().collect();
                                                            monaco_apply_content_preserving_undo(&format!("{prefix}{}{suffix}", force_resp.proposed_text));
                                                            set_selection_review.set(None);
                                                            set_ai_response.set(None);
                                                        }
                                                    >"Apply Anyway After Review"</button>
                                                    <button type="button" on:click=move |_| set_selection_review.set(None)>"Dismiss Warning"</button>
                                                </div>
                                            </div>
                                        }
                                    })}

                                    {resp_opt.map(|resp| {
                                        let proposed_copy = resp.proposed_text.clone();
                                        let rev_resp_opt = resp.reviewer_response.clone();
                                        let is_insert_only = resp.original_text.is_empty();
                                        view! {
                                            <div>
                                                <div class="row-inline" style="justify-content:space-between; margin-bottom:6px;">
                                                    <strong>{format!("AI Proposal ({} · {})", resp.action.label(), resp.model_used)}</strong>
                                                    <div class="toolbar-group">
                                                        {if is_insert_only {
                                                            let insert_txt = resp.proposed_text.clone();
                                                            view! {
                                                                <button
                                                                    type="button"
                                                                    class="success"
                                                                    on:click=move |_| {
                                                                        let doc = monaco_get_content();
                                                                        monaco_apply_content_preserving_undo(&format!("{doc}\n\n{insert_txt}"));
                                                                        set_ai_response.set(None);
                                                                    }
                                                                >"Insert at End"</button>
                                                            }.into_any()
                                                        } else {
                                                            view! {
                                                                <button type="button" class="success" on:click=accept_ai_edit>"Accept"</button>
                                                            }.into_any()
                                                        }}
                                                        <button
                                                            type="button"
                                                            on:click=move |_| copy_to_clipboard(proposed_copy.clone())
                                                        >"Copy"</button>
                                                        <button
                                                            type="button"
                                                            on:click=move |_| {
                                                                set_ai_response.set(None);
                                                                set_selection_review.set(None);
                                                            }
                                                        >"Reject"</button>
                                                    </div>
                                                </div>

                                                <div class="diff-box">
                                                    {resp.diff.into_iter().map(|seg| {
                                                        match seg.kind {
                                                            DiffKind::Equal => view! { <span>{seg.text}</span> }.into_any(),
                                                            DiffKind::Delete => view! { <span class="diff-del">{seg.text}</span> }.into_any(),
                                                            DiffKind::Insert => view! { <span class="diff-ins">{seg.text}</span> }.into_any(),
                                                        }
                                                    }).collect_view()}
                                                </div>

                                                {rev_resp_opt.map(|letter| {
                                                    let letter_copy = letter.clone();
                                                    view! {
                                                        <div style="margin-top:8px;">
                                                            <div class="row-inline" style="justify-content:space-between; margin-bottom:4px;">
                                                                <strong>"Separate Draft Response to Reviewer"</strong>
                                                                <button type="button" on:click=move |_| copy_to_clipboard(letter_copy.clone())>"Copy Response"</button>
                                                            </div>
                                                            <div class="diff-box">{letter}</div>
                                                        </div>
                                                    }
                                                })}
                                            </div>
                                        }
                                    })}
                                </div>
                            }.into_any()
                        }}
                    </div>

                    <div
                        class="resizer-h"
                        on:pointerdown=move |_| set_dragging_split.set(Some("log"))
                    ></div>

                    // BOTTOM: BUILD LOG & DIAGNOSTICS
                    <div class="log-drawer" style:block-size=move || format!("{}px", log_height.get())>
                        <div class="pane-header">
                            <div class="toolbar-group">
                                <span>"Build Diagnostics & Log"</span>
                                {move || compile_result.get().map(|r| {
                                    view! {
                                        <span class="badge muted">{format!("{} · {}ms · {}", if r.success { "OK" } else { "FAILED" }, r.duration_ms, r.isolation_mode)}</span>
                                    }
                                })}
                            </div>
                            <div class="toolbar-group">
                                {move || compile_result.get().filter(|r| !r.success || !r.diagnostics.is_empty()).map(|_| {
                                    let send_fix = send_chat_query.clone();
                                    view! {
                                        <button
                                            type="button"
                                            class="primary icon-btn"
                                            on:click=move |_| {
                                                set_chat_open.set(true);
                                                set_chat_attach_build.set(true);
                                                send_fix("Diagnose all LaTeX errors and warnings from the latest build and propose ONLY minimal line-level SEARCH/REPLACE patches (do not rewrite entire files).".to_string());
                                            }
                                        >"Ask AI to Fix All"</button>
                                    }
                                })}
                                <button type="button" class="icon-btn" on:click=move |_| set_log_tab_raw.set(false)>"Diagnostics"</button>
                                <button type="button" class="icon-btn" on:click=move |_| set_log_tab_raw.set(true)>"Raw Log"</button>
                            </div>
                        </div>
                        <div class="log-body">
                            {move || {
                                let Some(res) = compile_result.get() else {
                                    return view! { <div style="color:var(--text-secondary);">"Run Compile PDF to view diagnostics and build output."</div> }.into_any();
                                };
                                if log_tab_raw.get() {
                                    return view! { <pre class="raw-log">{res.raw_log}</pre> }.into_any();
                                }
                                if res.diagnostics.is_empty() {
                                    return view! { <div style="color:var(--success);">"No compiler errors or warnings."</div> }.into_any();
                                }
                                let root_opt = project.get().map(|p| p.root_dir);
                                view! {
                                    <div>
                                        {res.diagnostics.into_iter().map(|d| {
                                            let cat_label = match d.category {
                                                DiagnosticCategory::MissingPackage => "Missing Package",
                                                DiagnosticCategory::MissingFont => "Missing Font",
                                                DiagnosticCategory::ExternalToolRequired => "External Helper",
                                                DiagnosticCategory::Bibliography => "Bibliography",
                                                DiagnosticCategory::Syntax => "TeX Syntax",
                                                DiagnosticCategory::General => "Build",
                                            };
                                            let sev_color = match d.severity {
                                                DiagnosticSeverity::Error => "var(--danger)",
                                                DiagnosticSeverity::Warning => "var(--warning)",
                                                DiagnosticSeverity::Info => "var(--accent)",
                                            };
                                            let file_opt = d.file.clone();
                                            let line_opt = d.line;
                                            let root_for_click = root_opt.clone();
                                            let diag_loc = match (&d.file, d.line) {
                                                (Some(f), Some(ln)) => format!("{f}:{ln}"),
                                                (Some(f), None) => f.clone(),
                                                _ => "build log".to_string(),
                                            };
                                            let diag_msg = d.message.clone();
                                            let diag_hint = d.hint.clone().unwrap_or_default();
                                            let send_diag_fix = send_chat_query.clone();
                                            let is_fixable = matches!(
                                                d.severity,
                                                DiagnosticSeverity::Error | DiagnosticSeverity::Warning
                                            );
                                            view! {
                                                <div class="diag-item">
                                                    <div class="diag-top">
                                                        <span class="badge" style:background=sev_color>{cat_label}</span>
                                                        {file_opt.map(|f| {
                                                            let label = match line_opt {
                                                                Some(ln) => format!("{f}:{ln}"),
                                                                None => f.clone(),
                                                            };
                                                            view! {
                                                                <button
                                                                    type="button"
                                                                    class="diag-link mono"
                                                                    on:click=move |_| {
                                                                        if let Some(ref root) = root_for_click {
                                                                            open_file_in_editor(root.clone(), f.clone(), line_opt);
                                                                        }
                                                                    }
                                                                >{label}</button>
                                                            }
                                                        })}
                                                        <span style="flex:1;">{d.message}</span>
                                                        {if is_fixable {
                                                            view! {
                                                                <button
                                                                    type="button"
                                                                    class="icon-btn primary"
                                                                    on:click=move |_| {
                                                                        set_chat_open.set(true);
                                                                        set_chat_attach_build.set(true);
                                                                        let prompt = format!(
                                                                            "Fix ONLY this {cat_label} diagnostic at {diag_loc}: {diag_msg}{}{}",
                                                                            if diag_hint.is_empty() { String::new() } else { format!(" ({diag_hint})") },
                                                                            "\nPropose ONLY a minimal line-level SEARCH/REPLACE hunk for the affected lines — do not rewrite the entire file."
                                                                        );
                                                                        send_diag_fix(prompt);
                                                                    }
                                                                >"Fix with AI"</button>
                                                            }.into_any()
                                                        } else {
                                                            view! { <span></span> }.into_any()
                                                        }}
                                                    </div>
                                                    {d.hint.map(|h| view! { <div style="color:var(--text-secondary); font-size:12px;">{h}</div> })}
                                                </div>
                                            }
                                        }).collect_view()}
                                    </div>
                                }.into_any()
                            }}
                        </div>
                    </div>
                </section>

                // OPTIONAL AI CHAT WINDOW (only active when user enables AI & opens Chat)
                {move || if ai_enabled.get() && chat_open.get() {
                    let send_on_click = send_chat_query.clone();
                    let send_on_fix = send_chat_query.clone();
                    let send_on_math = send_chat_query.clone();
                    let send_on_cite = send_chat_query.clone();
                    let send_on_key = send_chat_query.clone();
                    view! {
                        <div
                            class="resizer-v"
                            on:pointerdown=move |_| set_dragging_split.set(Some("chat"))
                        ></div>
                        <aside class="pane chat-pane" style:inline-size=move || format!("{}px", chat_width.get()) style:flex-shrink="0">
                            <div class="pane-header">
                                <span>{move || format!("AI Chat ({})", ai_provider.get().display_name())}</span>
                                <div class="toolbar-group">
                                    <button type="button" class="icon-btn" on:click=move |_| set_chat_messages.set(Vec::new())>"Clear"</button>
                                    <button type="button" class="icon-btn" on:click=move |_| set_chat_open.set(false)>"x"</button>
                                </div>
                            </div>

                            <div class="chat-messages">
                                {move || {
                                    let msgs = chat_messages.get();
                                    if msgs.is_empty() {
                                        return view! {
                                            <div style="color:var(--text-secondary); line-height:1.5;">
                                                "Ask any question about your LaTeX files or compilation errors. When a fix requires changing a .tex/.bib/.cls file, I will show a diff and ask your permission before applying and rebuilding."
                                            </div>
                                        }.into_any();
                                    }
                                    msgs.into_iter().map(|msg| {
                                        let is_user = msg.role == ChatRole::User;
                                        let ctx_badge = msg.context_summary;
                                        view! {
                                            <div class=if is_user { "chat-msg user" } else { "chat-msg" }>
                                                <div class="row-inline" style="justify-content:space-between;">
                                                    <div class="chat-msg-role">{if is_user { "You" } else { "AI Co-Pilot" }}</div>
                                                    {if !ctx_badge.is_empty() {
                                                        view! { <span class="badge muted">{ctx_badge}</span> }.into_any()
                                                    } else {
                                                        view! { <span></span> }.into_any()
                                                    }}
                                                </div>
                                                <div class="chat-msg-body">{msg.content}</div>
                                                {msg.proposals.into_iter().map(|prop| {
                                                    let pid = prop.id;
                                                    let edit_apply = prop.edit.clone();
                                                    let edit_rebuild = prop.edit.clone();
                                                    view! {
                                                        <div class="edit-proposal-card">
                                                            <div class="row-inline" style="justify-content:space-between;">
                                                                <strong class="mono">{prop.edit.file_path.clone()}</strong>
                                                                <span class="badge muted">{prop.edit.summary.clone()}</span>
                                                            </div>
                                                            <div class="diff-box" style="max-block-size:170px;">
                                                                {prop.edit.diff.into_iter().map(|seg| {
                                                                    match seg.kind {
                                                                        DiffKind::Equal => view! { <span>{seg.text}</span> }.into_any(),
                                                                        DiffKind::Delete => view! { <span class="diff-del">{seg.text}</span> }.into_any(),
                                                                        DiffKind::Insert => view! { <span class="diff-ins">{seg.text}</span> }.into_any(),
                                                                    }
                                                                }).collect_view()}
                                                            </div>
                                                            {match prop.decision {
                                                                ProposalDecision::Pending => view! {
                                                                    <div class="row-inline">
                                                                        <button
                                                                            type="button"
                                                                            class="success"
                                                                            on:click=move |_| apply_chat_proposal(pid, edit_apply.clone(), false, false)
                                                                        >"Approve & Apply"</button>
                                                                        <button
                                                                            type="button"
                                                                            class="primary"
                                                                            on:click=move |_| apply_chat_proposal(pid, edit_rebuild.clone(), false, true)
                                                                        >"Approve, Apply & Rebuild PDF"</button>
                                                                        <button
                                                                            type="button"
                                                                            on:click=move |_| {
                                                                                set_chat_messages.update(|all| {
                                                                                    for m in all.iter_mut() {
                                                                                        for p in m.proposals.iter_mut() {
                                                                                            if p.id == pid {
                                                                                                p.decision = ProposalDecision::Rejected;
                                                                                            }
                                                                                        }
                                                                                    }
                                                                                });
                                                                            }
                                                                        >"Reject"</button>
                                                                    </div>
                                                                }.into_any(),
                                                                ProposalDecision::Applied => view! {
                                                                    <span class="badge" style="background:#15803d; justify-self:start;">"Approved & Applied"</span>
                                                                }.into_any(),
                                                                ProposalDecision::Rejected => view! {
                                                                    <span class="badge muted" style="justify-self:start;">"Rejected"</span>
                                                                }.into_any(),
                                                                ProposalDecision::Conflict(err) => view! {
                                                                    <div class="warning-banner">
                                                                        <div>{err}</div>
                                                                        <div style="margin-top:4px; font-size:12px;">
                                                                            "Ask AI in chat to generate a fresh targeted fix for the current file."
                                                                        </div>
                                                                        <div class="row-inline" style="margin-top:4px;">
                                                                            <button
                                                                                type="button"
                                                                                on:click=move |_| {
                                                                                    set_chat_messages.update(|all| {
                                                                                        for m in all.iter_mut() {
                                                                                            for p in m.proposals.iter_mut() {
                                                                                                if p.id == pid {
                                                                                                    p.decision = ProposalDecision::Rejected;
                                                                                                }
                                                                                            }
                                                                                        }
                                                                                    });
                                                                                }
                                                                            >"Dismiss"</button>
                                                                        </div>
                                                                    </div>
                                                                }.into_any(),
                                                            }}
                                                        </div>
                                                    }
                                                }).collect_view()}
                                            </div>
                                        }
                                    }).collect_view().into_any()
                                }}
                                {move || if chat_busy.get() {
                                    view! { <div class="warning-banner">"Thinking via active AI plugin..."</div> }.into_any()
                                } else {
                                    view! { <span></span> }.into_any()
                                }}
                            </div>

                            <div class="chat-composer">
                                <label class="row-inline" style="font-size:12px; color:var(--text-secondary);">
                                    <input
                                        type="checkbox"
                                        prop:checked=move || chat_attach_build.get()
                                        on:change=move |ev| set_chat_attach_build.set(event_target_checked(&ev))
                                    />
                                    "Attach latest build diagnostics & log"
                                </label>
                                <textarea
                                    rows="3"
                                    placeholder="Ask about LaTeX errors or request a manuscript fix (Ctrl+Enter to send)..."
                                    prop:value=move || chat_input.get()
                                    on:input=move |ev| set_chat_input.set(event_target_value(&ev))
                                    on:keydown=move |ev| {
                                        if ev.ctrl_key() && ev.key() == "Enter" {
                                            ev.prevent_default();
                                            send_on_key(chat_input.get_untracked());
                                        }
                                    }
                                ></textarea>
                                <div class="row-inline" style="justify-content:space-between;">
                                    <div class="toolbar-group">
                                        <button
                                            type="button"
                                            class="icon-btn"
                                            disabled=move || chat_busy.get() || compile_result.get().is_none()
                                            on:click=move |_| {
                                                send_on_fix("Diagnose my latest LaTeX build errors and propose ONLY minimal SEARCH/REPLACE line fixes to make it compile cleanly.".to_string());
                                            }
                                        >"Fix Build"</button>
                                        <button
                                            type="button"
                                            class="icon-btn"
                                            disabled=move || chat_busy.get() || project.get().is_none()
                                            on:click=move |_| {
                                                send_on_math("Check equations, math environments, and notation in the active file; propose minimal SEARCH/REPLACE fixes if any errors exist.".to_string());
                                            }
                                        >"Check Math"</button>
                                        <button
                                            type="button"
                                            class="icon-btn"
                                            disabled=move || chat_busy.get() || project.get().is_none()
                                            on:click=move |_| {
                                                send_on_cite("Audit \\cite, \\ref, and \\eqref keys in the active file against the paper's BibTeX keys and \\label list; propose minimal SEARCH/REPLACE fixes if any key is broken.".to_string());
                                            }
                                        >"Audit Citations"</button>
                                    </div>
                                    <button
                                        type="button"
                                        class="primary"
                                        disabled=move || chat_busy.get() || chat_input.get().trim().is_empty()
                                        on:click=move |_| send_on_click(chat_input.get_untracked())
                                    >"Send"</button>
                                </div>
                            </div>
                        </aside>
                    }.into_any()
                } else {
                    view! { <div></div> }.into_any()
                }}

                <div
                    class="resizer-v"
                    on:pointerdown=move |_| set_dragging_split.set(Some("pdf"))
                ></div>

                // RIGHT: PDF PREVIEW
                <aside class="pane" style:inline-size=move || format!("{}px", pdf_width.get()) style:flex-shrink="0">
                    <div class="pane-header">
                        <div class="toolbar-group">
                            <span>"PDF Preview"</span>
                            <span class="badge muted" title="Select text or double-click anywhere on the PDF to jump to the matching LaTeX source line">"Double-click / Select -> LaTeX"</span>
                            {move || if pdf_stale.get() {
                                view! { <span class="badge" style="background:#b45309;">"Last Successful PDF"</span> }.into_any()
                            } else {
                                view! { <span></span> }.into_any()
                            }}
                        </div>
                        <div class="toolbar-group">
                            <button
                                type="button"
                                class="icon-btn"
                                on:click=move |_| {
                                    let next = (pdf_zoom.get_untracked() - 0.15).max(0.5);
                                    set_pdf_zoom.set(next);
                                    spawn_local(async move {
                                        let _ = pdf_set_zoom(next, "pdf-preview-container").await;
                                    });
                                }
                            >"-"</button>
                            <span class="mono">{move || format!("{}%", (pdf_zoom.get() * 100.0).round() as i32)}</span>
                            <button
                                type="button"
                                class="icon-btn"
                                on:click=move |_| {
                                    let next = (pdf_zoom.get_untracked() + 0.15).min(2.5);
                                    set_pdf_zoom.set(next);
                                    spawn_local(async move {
                                        let _ = pdf_set_zoom(next, "pdf-preview-container").await;
                                    });
                                }
                            >"+"</button>
                        </div>
                    </div>
                    <div id="pdf-preview-container" class="pdf-scroll">
                        <div class="pdf-empty">"Open or create a project and click Compile PDF."</div>
                    </div>
                </aside>
            </main>

            // FOOTER STATUS BAR
            <footer class="status-bar">
                <span>
                    {move || match project.get() {
                        Some(p) => format!("Project: {} ({}) · Main: {}", p.config.name, p.root_dir, p.config.main_file),
                        None => "No active project".to_string(),
                    }}
                </span>
                <span>
                    {move || {
                        let s = settings.get();
                        let mode = match s.tex_mode {
                            TexDistributionMode::AppManaged => "App-managed TeX Live",
                            TexDistributionMode::SystemOs => "OS-managed TeX Live",
                        };
                        format!("{mode} · No shell-escape · Network isolated · Developed by Ravi@DIT")
                    }}
                </span>
            </footer>

            // OVERLEAF & ACADEMIC TEMPLATE LIBRARY MODAL
            <dialog node_ref=new_proj_dialog_ref class="dialog-wide" aria-labelledby="new-proj-title">
                <div class="dialog-header">
                    <h1 id="new-proj-title">"Overleaf & Academic Template Library"</h1>
                    <div class="toolbar-group">
                        <button
                            type="button"
                            on:click=move |_| {
                                let q = template_search.get_untracked();
                                let url = if q.trim().is_empty() {
                                    "https://www.overleaf.com/latex/templates".to_string()
                                } else {
                                    format!("https://www.overleaf.com/latex/templates?q={}", q.trim().replace(' ', "+"))
                                };
                                spawn_local(async move {
                                    let _ = open_external_url(&url).await;
                                });
                            }
                        >"Browse Overleaf Gallery ↗"</button>
                        <button type="button" on:click=move |_| { if let Some(d) = new_proj_dialog_ref.get() { d.close(); } }>"Close"</button>
                    </div>
                </div>
                <div class="dialog-body">
                    <div class="template-tabs">
                        <button
                            type="button"
                            class=move || if template_modal_tab.get() == "catalog" { "primary" } else { "" }
                            on:click=move |_| {
                                set_template_modal_error.set(None);
                                set_template_modal_tab.set("catalog".to_string());
                            }
                        >"Curated Overleaf Templates"</button>
                        <button
                            type="button"
                            class=move || if template_modal_tab.get() == "url" { "primary" } else { "" }
                            on:click=move |_| {
                                set_template_modal_error.set(None);
                                set_template_modal_tab.set("url".to_string());
                            }
                        >"Import Overleaf / GitHub / ZIP URL"</button>
                    </div>

                    {move || template_modal_error.get().map(|err| view! {
                        <div class="error-banner">{err}</div>
                    })}

                    {move || if template_modal_tab.get() == "catalog" {
                        let q = template_search.get().to_ascii_lowercase();
                        let cat_filter = template_category_filter.get();
                        let sel_id = selected_template_id.get();
                        let filtered: Vec<TemplateCatalogItem> = template_catalog
                            .get()
                            .into_iter()
                            .filter(|item| {
                                cat_filter.is_none_or(|c| c == item.category)
                                    && (q.is_empty()
                                        || item.title.to_ascii_lowercase().contains(&q)
                                        || item.venue.to_ascii_lowercase().contains(&q)
                                        || item.summary.to_ascii_lowercase().contains(&q)
                                        || item.document_class.to_ascii_lowercase().contains(&q)
                                        || item.tags.iter().any(|t| t.to_ascii_lowercase().contains(&q)))
                            })
                            .collect();

                        view! {
                            <div class="dialog-card">
                                <div class="row-inline">
                                    <input
                                        type="text"
                                        style="flex:1; min-inline-size:200px;"
                                        placeholder="Search Overleaf-matched templates (IEEE, Elsevier cas-sc, ACM, LNCS, Beamer, Thesis...)"
                                        prop:value=move || template_search.get()
                                        on:input=move |ev| set_template_search.set(event_target_value(&ev))
                                    />
                                    <button
                                        type="button"
                                        class=move || if template_category_filter.get().is_none() { "primary" } else { "" }
                                        on:click=move |_| set_template_category_filter.set(None)
                                    >"All"</button>
                                    {[
                                        TemplateCategory::Journal,
                                        TemplateCategory::Conference,
                                        TemplateCategory::Preprint,
                                        TemplateCategory::Thesis,
                                        TemplateCategory::Presentation,
                                        TemplateCategory::Cv,
                                    ].into_iter().map(|cat| {
                                        let label = cat.display_name();
                                        view! {
                                            <button
                                                type="button"
                                                class=move || if template_category_filter.get() == Some(cat) { "primary" } else { "" }
                                                on:click=move |_| set_template_category_filter.set(Some(cat))
                                            >{label}</button>
                                        }
                                    }).collect_view()}
                                </div>

                                <div class="template-grid">
                                    {filtered.into_iter().map(|item| {
                                        let id_select = item.id.clone();
                                        let card_class = if sel_id == item.id {
                                            "template-card selected"
                                        } else {
                                            "template-card"
                                        };
                                        let title_slug = sanitize_slug(&item.title);
                                        let ol_url = item.overleaf_url.clone();
                                        let class_badge = if item.class_installed {
                                            view! { <span class="badge badge-ok">"Ready Locally"</span> }.into_any()
                                        } else {
                                            view! { <span class="badge badge-warn">"Class Missing"</span> }.into_any()
                                        };
                                        view! {
                                            <div
                                                class=card_class
                                                on:click=move |_| {
                                                    set_selected_template_id.set(id_select.clone());
                                                    let slug = title_slug.clone();
                                                    spawn_local(async move {
                                                        if let Ok(base) = get_default_projects_dir().await {
                                                            set_new_proj_dir.set(format!("{base}/{slug}"));
                                                        }
                                                    });
                                                }
                                            >
                                                <div>
                                                    <div class="template-card-title">{item.title.clone()}</div>
                                                    <div class="template-card-meta">
                                                        {format!("{} · {} · {}", item.venue, item.document_class, item.bib_backend.display_name())}
                                                    </div>
                                                </div>
                                                <div class="template-card-summary">{item.summary.clone()}</div>
                                                <div class="row-inline" style="justify-content:space-between;">
                                                    {class_badge}
                                                    <button
                                                        type="button"
                                                        class="icon-btn"
                                                        on:click=move |ev| {
                                                            ev.stop_propagation();
                                                            let u = ol_url.clone();
                                                            spawn_local(async move {
                                                                let _ = open_external_url(&u).await;
                                                            });
                                                        }
                                                    >"Overleaf ↗"</button>
                                                </div>
                                            </div>
                                        }
                                    }).collect_view()}
                                </div>
                            </div>
                        }.into_any()
                    } else {
                        view! {
                            <div class="dialog-card">
                                <div class="form-row">
                                    <label>"Overleaf Template URL, Overleaf snip_uri, GitHub Repo URL, or Direct .zip URL"</label>
                                    <input
                                        type="text"
                                        placeholder="https://www.overleaf.com/latex/templates/... or https://github.com/owner/latex-template"
                                        prop:value=move || overleaf_url_input.get()
                                        on:input=move |ev| set_overleaf_url_input.set(event_target_value(&ev))
                                    />
                                </div>
                                <div class="muted">
                                    "Public Overleaf pages with upstream GitHub/CTAN ZIP links, GitHub/GitLab template repos, and direct .zip URLs import automatically. If an Overleaf-exclusive template prompts for login or browser verification, click \"Browse Overleaf Gallery ↗\", open the template -> Menu -> Source (.zip), then click below:"
                                </div>
                                <div class="row-inline">
                                    <button
                                        type="button"
                                        on:click=move |_| {
                                            let target_hint = new_proj_dir.get_untracked();
                                            spawn_local(async move {
                                                if let Ok(Some(zip_path)) = pick_zip_dialog().await {
                                                    let base = get_default_projects_dir().await.unwrap_or_else(|_| "/tmp".to_string());
                                                    let stem = zip_path
                                                        .rsplit('/')
                                                        .next()
                                                        .unwrap_or("overleaf_template")
                                                        .trim_end_matches(".zip");
                                                    let target = if target_hint.trim().is_empty() {
                                                        format!("{base}/{}", sanitize_slug(stem))
                                                    } else {
                                                        target_hint
                                                    };
                                                    match import_project_zip(&zip_path, &target).await {
                                                        Ok(summary) => {
                                                            if let Some(d) = new_proj_dialog_ref.get() {
                                                                d.close();
                                                            }
                                                            load_project_into_ui(summary);
                                                            set_status_banner.set(Some((false, format!("Imported Overleaf ZIP into {target}"))));
                                                        }
                                                        Err(e) => set_template_modal_error.set(Some(format!("ZIP import rejected: {e}"))),
                                                    }
                                                }
                                            });
                                        }
                                    >"Import Downloaded Overleaf ZIP..."</button>
                                </div>
                            </div>
                        }.into_any()
                    }}

                    <div class="form-row">
                        <label>"Manuscript Title"</label>
                        <input
                            type="text"
                            prop:value=move || new_proj_name.get()
                            on:input=move |ev| {
                                let name = event_target_value(&ev);
                                set_new_proj_name.set(name.clone());
                                let base = default_projects_dir.get_untracked();
                                if !base.is_empty() {
                                    set_new_proj_dir.set(format!("{base}/{}", sanitize_slug(&name)));
                                }
                            }
                        />
                    </div>
                    <div class="form-row">
                        <label>"Target Folder"</label>
                        <div class="row-inline">
                            <input
                                type="text"
                                style="flex:1;"
                                prop:value=move || new_proj_dir.get()
                                on:input=move |ev| set_new_proj_dir.set(event_target_value(&ev))
                            />
                            <button
                                type="button"
                                on:click=move |_| {
                                    spawn_local(async move {
                                        if let Ok(Some(dir)) = pick_folder_dialog().await {
                                            set_new_proj_dir.set(dir);
                                        }
                                    });
                                }
                            >"Browse..."</button>
                        </div>
                    </div>
                </div>
                <div class="dialog-footer">
                    <button type="button" on:click=move |_| { if let Some(d) = new_proj_dialog_ref.get() { d.close(); } }>"Cancel"</button>
                    {move || if template_modal_tab.get() == "catalog" {
                        view! {
                            <button
                                type="button"
                                class="primary"
                                on:click=move |_| {
                                    let tmpl_id = selected_template_id.get_untracked();
                                    let name = new_proj_name.get_untracked();
                                    let dir = new_proj_dir.get_untracked();
                                    set_template_modal_error.set(None);
                                    spawn_local(async move {
                                        match create_project_from_catalog(&tmpl_id, &dir, &name).await {
                                            Ok(summary) => {
                                                if let Some(d) = new_proj_dialog_ref.get() {
                                                    d.close();
                                                }
                                                load_project_into_ui(summary);
                                            }
                                            Err(e) => set_template_modal_error.set(Some(format!("Create failed: {e}"))),
                                        }
                                    });
                                }
                            >"Create from Selected Template"</button>
                        }.into_any()
                    } else {
                        view! {
                            <button
                                type="button"
                                class="primary"
                                disabled=move || template_import_busy.get()
                                on:click=move |_| {
                                    let url = overleaf_url_input.get_untracked();
                                    let dir = new_proj_dir.get_untracked();
                                    set_template_modal_error.set(None);
                                    set_template_import_busy.set(true);
                                    spawn_local(async move {
                                        let res = import_template_from_url(&url, &dir).await;
                                        set_template_import_busy.set(false);
                                        match res {
                                            Ok(summary) => {
                                                if let Some(d) = new_proj_dialog_ref.get() {
                                                    d.close();
                                                }
                                                load_project_into_ui(summary);
                                                set_status_banner.set(Some((false, format!("Imported remote template into {dir}"))));
                                            }
                                            Err(e) => set_template_modal_error.set(Some(e)),
                                        }
                                    });
                                }
                            >{move || if template_import_busy.get() { "Fetching & Importing..." } else { "Fetch & Import Template" }}</button>
                        }.into_any()
                    }}
                </div>
            </dialog>

            // NEW FILE MODAL
            <dialog node_ref=new_file_dialog_ref aria-labelledby="new-file-title">
                <div class="dialog-header">
                    <h1 id="new-file-title">"Create File in Project"</h1>
                    <button type="button" on:click=move |_| { if let Some(d) = new_file_dialog_ref.get() { d.close(); } }>"Close"</button>
                </div>
                <div class="dialog-body">
                    <div class="form-row">
                        <label>"Relative Path (e.g., sections/appendix.tex, styles/custom.sty, refs.bib)"</label>
                        <input
                            type="text"
                            autofocus
                            prop:value=move || new_file_path.get()
                            on:input=move |ev| set_new_file_path.set(event_target_value(&ev))
                        />
                    </div>
                </div>
                <div class="dialog-footer">
                    <button type="button" on:click=move |_| { if let Some(d) = new_file_dialog_ref.get() { d.close(); } }>"Cancel"</button>
                    <button
                        type="button"
                        class="primary"
                        on:click=move |_| {
                            let Some(proj) = project.get_untracked() else { return; };
                            let rel = new_file_path.get_untracked();
                            let is_dir = new_file_is_dir.get_untracked();
                            if let Some(d) = new_file_dialog_ref.get() { d.close(); }
                            spawn_local(async move {
                                if let Err(e) = create_project_file(&proj.root_dir, &rel, is_dir, "").await {
                                    set_status_banner.set(Some((true, format!("Create file failed: {e}"))));
                                    return;
                                }
                                if let Ok(files) = list_project_files(&proj.root_dir).await {
                                    if let Some(mut cur) = project.get_untracked() {
                                        cur.files = files;
                                        set_project.set(Some(cur));
                                    }
                                }
                                if !is_dir {
                                    open_file_in_editor(proj.root_dir, rel, None);
                                }
                            });
                        }
                    >"Create"</button>
                </div>
            </dialog>

            // RENAME FILE MODAL
            <dialog node_ref=rename_file_dialog_ref aria-labelledby="rename-file-title">
                <div class="dialog-header">
                    <h1 id="rename-file-title">"Rename File"</h1>
                    <button type="button" on:click=move |_| { if let Some(d) = rename_file_dialog_ref.get() { d.close(); } }>"Close"</button>
                </div>
                <div class="dialog-body">
                    <div class="form-row">
                        <label>{move || format!("New relative path for {}", rename_old_path.get())}</label>
                        <input
                            type="text"
                            autofocus
                            prop:value=move || rename_new_path.get()
                            on:input=move |ev| set_rename_new_path.set(event_target_value(&ev))
                        />
                    </div>
                </div>
                <div class="dialog-footer">
                    <button type="button" on:click=move |_| { if let Some(d) = rename_file_dialog_ref.get() { d.close(); } }>"Cancel"</button>
                    <button
                        type="button"
                        class="primary"
                        on:click=move |_| {
                            let Some(proj) = project.get_untracked() else { return; };
                            let old_rel = rename_old_path.get_untracked();
                            let new_rel = rename_new_path.get_untracked();
                            if let Some(d) = rename_file_dialog_ref.get() { d.close(); }
                            spawn_local(async move {
                                if let Err(e) = rename_project_file(&proj.root_dir, &old_rel, &new_rel).await {
                                    set_status_banner.set(Some((true, format!("Rename failed: {e}"))));
                                    return;
                                }
                                if let Ok(updated) = open_project(&proj.root_dir).await {
                                    set_project.set(Some(updated));
                                }
                                if active_file.get_untracked().as_deref() == Some(old_rel.as_str()) {
                                    set_active_file.set(Some(new_rel));
                                }
                            });
                        }
                    >"Rename"</button>
                </div>
            </dialog>

            // SETTINGS & WEEKLY PACKAGE UPDATER MODAL
            <dialog node_ref=settings_dialog_ref aria-labelledby="settings-title">
                <div class="dialog-header">
                    <div>
                        <h1 id="settings-title">"Settings: TeX Live, Weekly Updates & AI Plugins"</h1>
                        <div style="font-size:11.5px; color:var(--text-secondary); margin-top:2px;">
                            "LaTeX Manuscript Editor · Developed by Ravi@DIT"
                        </div>
                    </div>
                    <button type="button" on:click=move |_| { if let Some(d) = settings_dialog_ref.get() { d.close(); } }>"Close"</button>
                </div>
                <div class="dialog-body">
                    // TeX Distribution Card
                    <div class="dialog-card">
                        <strong>"TeX Live Distribution Mode"</strong>
                        <div class="row-inline">
                            <button
                                type="button"
                                class=move || if settings.get().tex_mode == TexDistributionMode::AppManaged { "primary" } else { "" }
                                on:click=move |_| {
                                    let mut s = settings.get_untracked();
                                    s.tex_mode = TexDistributionMode::AppManaged;
                                    spawn_local(async move {
                                        if let Ok(saved) = save_settings(&s).await {
                                            set_settings.set(saved);
                                        }
                                    });
                                }
                            >"App-Managed Per-User TeX Live"</button>
                            <button
                                type="button"
                                class=move || if settings.get().tex_mode == TexDistributionMode::SystemOs { "primary" } else { "" }
                                on:click=move |_| {
                                    let mut s = settings.get_untracked();
                                    s.tex_mode = TexDistributionMode::SystemOs;
                                    spawn_local(async move {
                                        if let Ok(saved) = save_settings(&s).await {
                                            set_settings.set(saved);
                                        }
                                    });
                                }
                            >"Existing OS-Managed TeX Live"</button>
                        </div>

                        {move || {
                            let s = settings.get();
                            let rep = tex_detection.get();
                            if s.tex_mode == TexDistributionMode::AppManaged {
                                view! {
                                    <div class="form-row" style="gap:8px;">
                                        <div class="form-row">
                                            <label>"Per-User TeX Live Directory (no sudo required)"</label>
                                            <input
                                                type="text"
                                                prop:value=move || managed_dir_input.get()
                                                on:input=move |ev| set_managed_dir_input.set(event_target_value(&ev))
                                            />
                                        </div>
                                        <div class="form-row">
                                            <label>"CTAN Repository URL"</label>
                                            <input
                                                type="text"
                                                prop:value=move || managed_repo_input.get()
                                                on:input=move |ev| set_managed_repo_input.set(event_target_value(&ev))
                                            />
                                        </div>
                                        <div class="row-inline">
                                            <button
                                                type="button"
                                                class="primary"
                                                on:click=move |_| {
                                                    let dir = managed_dir_input.get_untracked();
                                                    let repo = managed_repo_input.get_untracked();
                                                    spawn_local(async move {
                                                        match setup_app_managed_tex(Some(&dir), Some(&repo)).await {
                                                            Ok(updated) => set_settings.set(updated),
                                                            Err(e) => set_status_banner.set(Some((true, format!("Setup failed: {e}")))),
                                                        }
                                                    });
                                                }
                                            >"Setup Per-User TeX Live & Register Weekly Scheduler"</button>
                                            <span class="mono" style="color:var(--text-secondary);">
                                                {if s.app_managed_tex.installed { "Installed & Ready" } else { "Profile written; install-tl needed for offline tree" }}
                                            </span>
                                        </div>
                                    </div>
                                }.into_any()
                            } else {
                                view! {
                                    <div class="form-row" style="gap:6px;">
                                        <div class="mono">{format!("Detected Linux: {}", rep.detected_distro)}</div>
                                        <div class="mono">{format!("latexmk: {} | pdflatex: {} | xelatex: {} | lualatex: {} | biber: {}",
                                            rep.system_latexmk.as_deref().unwrap_or("missing"),
                                            rep.system_pdflatex.as_deref().unwrap_or("missing"),
                                            rep.system_xelatex.as_deref().unwrap_or("missing"),
                                            rep.system_lualatex.as_deref().unwrap_or("missing"),
                                            rep.system_biber.as_deref().unwrap_or("missing"),
                                        )}</div>
                                        <div class="warning-banner">{rep.os_update_instructions}</div>
                                    </div>
                                }.into_any()
                            }
                        }}
                    </div>

                    // Weekly Package Updates Card
                    <div class="dialog-card">
                        <strong>"Automatic Weekly Package Updates"</strong>
                        {move || settings.get().distribution_upgrade_notice.map(|notice| {
                            view! { <div class="warning-banner">{notice}</div> }
                        })}
                        {move || {
                            let s = settings.get();
                            view! {
                                <div class="mono" style="display:grid; gap:4px;">
                                    <div>{format!("Last successful update: {}", s.scheduler.last_successful_update.as_deref().unwrap_or("Never"))}</div>
                                    <div>{format!("Next scheduled update: {}", s.scheduler.next_scheduled_update.as_deref().unwrap_or("Not scheduled"))}</div>
                                    <div>{format!("Scheduler backend: {} (registered: {})", s.scheduler.scheduler_backend, s.scheduler.scheduler_registered)}</div>
                                </div>
                            }
                        }}
                        <div class="row-inline">
                            <label>"Interval (seconds, default 604800 = 7 days):"</label>
                            <input
                                type="number"
                                style="inline-size:130px;"
                                prop:value=move || interval_input.get()
                                on:input=move |ev| set_interval_input.set(event_target_value(&ev))
                            />
                            <button
                                type="button"
                                on:click=move |_| {
                                    let secs = interval_input.get_untracked().parse::<u64>().unwrap_or(604_800).max(1);
                                    spawn_local(async move {
                                        match register_scheduler(secs).await {
                                            Ok(updated) => set_settings.set(updated),
                                            Err(e) => set_status_banner.set(Some((true, format!("Scheduler error: {e}")))),
                                        }
                                    });
                                }
                            >"Apply Interval"</button>
                        </div>
                        <div class="row-inline">
                            <button
                                type="button"
                                class="primary"
                                disabled=move || updater_busy.get()
                                on:click=move |_| {
                                    set_updater_busy.set(true);
                                    spawn_local(async move {
                                        match check_updates_now().await {
                                            Ok(res) => set_settings.set(res.settings),
                                            Err(e) => set_status_banner.set(Some((true, format!("Update check error: {e}")))),
                                        }
                                        set_updater_busy.set(false);
                                    });
                                }
                            >{move || if updater_busy.get() { "Checking..." } else { "Check Now" }}</button>

                            <button
                                type="button"
                                on:click=move |_| {
                                    let next_paused = !settings.get_untracked().scheduler.paused;
                                    spawn_local(async move {
                                        if let Ok(updated) = toggle_pause_updates(next_paused).await {
                                            set_settings.set(updated);
                                        }
                                    });
                                }
                            >{move || if settings.get().scheduler.paused { "Resume Automatic Updates" } else { "Pause Automatic Updates" }}</button>
                        </div>

                        <div>
                            <strong>"Update Log"</strong>
                            <div class="diff-box" style="margin-top:4px; max-block-size:130px;">
                                {move || {
                                    let logs = settings.get().update_log;
                                    if logs.is_empty() {
                                        return view! { <div>"No update runs recorded yet."</div> }.into_any();
                                    }
                                    logs.into_iter().map(|entry| {
                                        let outcome = match entry.outcome {
                                            UpdateOutcome::Success => "SUCCESS",
                                            UpdateOutcome::NoUpdates => "UP-TO-DATE",
                                            UpdateOutcome::DeferredBuildRunning => "DEFERRED (BUILD RUNNING)",
                                            UpdateOutcome::Failed => "FAILED",
                                            UpdateOutcome::UpgradeRequired => "UPGRADE REQUIRED",
                                            UpdateOutcome::SkippedPaused => "PAUSED",
                                        };
                                        view! {
                                            <div style="margin-bottom:6px; border-bottom:1px solid var(--border); padding-bottom:4px;">
                                                <div><strong>{format!("[{outcome}] {} — {}", entry.timestamp, entry.summary)}</strong></div>
                                                {if !entry.details.is_empty() {
                                                    view! { <div style="color:var(--text-secondary);">{entry.details}</div> }.into_any()
                                                } else {
                                                    view! { <span></span> }.into_any()
                                                }}
                                            </div>
                                        }
                                    }).collect_view().into_any()
                                }}
                            </div>
                        </div>
                    </div>

                    // AI Plugins Settings Card (Ollama, Gemini AI, OpenAI-Compatible)
                    <div class="dialog-card">
                        <strong>"AI Assistant Plugins (Ollama, Gemini AI & OpenAI-Compatible)"</strong>
                        <div class="row-inline">
                            <button
                                type="button"
                                class=move || if ai_provider.get() == AiProviderKind::Ollama { "primary" } else { "" }
                                on:click=move |_| set_ai_provider.set(AiProviderKind::Ollama)
                            >"Ollama (Local)"</button>
                            <button
                                type="button"
                                class=move || if ai_provider.get() == AiProviderKind::Gemini { "primary" } else { "" }
                                on:click=move |_| set_ai_provider.set(AiProviderKind::Gemini)
                            >"Gemini AI"</button>
                            <button
                                type="button"
                                class=move || if ai_provider.get() == AiProviderKind::OpenAiCompatible { "primary" } else { "" }
                                on:click=move |_| set_ai_provider.set(AiProviderKind::OpenAiCompatible)
                            >"OpenAI-Compatible"</button>
                        </div>

                        {move || match ai_provider.get() {
                            AiProviderKind::Ollama => view! {
                                <div class="form-row">
                                    <label>"Ollama Server URL"</label>
                                    <input
                                        type="text"
                                        prop:value=move || ollama_url_input.get()
                                        on:input=move |ev| set_ollama_url_input.set(event_target_value(&ev))
                                    />
                                </div>
                            }.into_any(),
                            AiProviderKind::Gemini => view! {
                                <div class="form-row" style="gap:8px;">
                                    <div class="row-inline">
                                        <button
                                            type="button"
                                            class=move || if gemini_auth_mode.get() == GeminiAuthMode::ApiKey { "primary" } else { "" }
                                            on:click=move |_| set_gemini_auth_mode.set(GeminiAuthMode::ApiKey)
                                        >"API Key (Recommended)"</button>
                                        <button
                                            type="button"
                                            class=move || if gemini_auth_mode.get() == GeminiAuthMode::OAuthDesktop { "primary" } else { "" }
                                            on:click=move |_| set_gemini_auth_mode.set(GeminiAuthMode::OAuthDesktop)
                                        >"Sign in with Google (OAuth 2.0)"</button>
                                    </div>

                                    {move || if gemini_auth_mode.get() == GeminiAuthMode::ApiKey {
                                        view! {
                                            <div class="form-row">
                                                <label>"Gemini API Key (or set GEMINI_API_KEY env var)"</label>
                                                <div class="row-inline">
                                                    <input
                                                        type="password"
                                                        style="flex:1;"
                                                        placeholder="AIza... (from Google AI Studio)"
                                                        prop:value=move || gemini_key_input.get()
                                                        on:input=move |ev| set_gemini_key_input.set(event_target_value(&ev))
                                                    />
                                                    <button
                                                        type="button"
                                                        on:click=move |_| {
                                                            spawn_local(async move {
                                                                if let Err(e) = open_external_url("https://aistudio.google.com/apikey").await {
                                                                    set_status_banner.set(Some((true, e)));
                                                                }
                                                            });
                                                        }
                                                    >"Get Free API Key"</button>
                                                </div>
                                            </div>
                                        }.into_any()
                                    } else {
                                        let signed_in = !settings.get().gemini_oauth_access_token.is_empty();
                                        view! {
                                            <div class="form-row" style="gap:6px;">
                                                <label>"Google Cloud OAuth Desktop Client ID"</label>
                                                <div class="row-inline">
                                                    <input
                                                        type="text"
                                                        style="flex:1;"
                                                        placeholder="1234567890-abc.apps.googleusercontent.com"
                                                        prop:value=move || gemini_client_id_input.get()
                                                        on:input=move |ev| set_gemini_client_id_input.set(event_target_value(&ev))
                                                    />
                                                    <button
                                                        type="button"
                                                        on:click=move |_| {
                                                            spawn_local(async move {
                                                                if let Err(e) = open_external_url("https://console.cloud.google.com/apis/credentials").await {
                                                                    set_status_banner.set(Some((true, e)));
                                                                }
                                                            });
                                                        }
                                                    >"Create OAuth Client"</button>
                                                </div>
                                                <label>"OAuth Client Secret (if required by your Google Cloud client)"</label>
                                                <input
                                                    type="password"
                                                    placeholder="Optional for PKCE desktop clients"
                                                    prop:value=move || gemini_client_secret_input.get()
                                                    on:input=move |ev| set_gemini_client_secret_input.set(event_target_value(&ev))
                                                />
                                                <div class="row-inline">
                                                    <button
                                                        type="button"
                                                        class="primary"
                                                        disabled=move || oauth_busy.get()
                                                        on:click=move |_| {
                                                            let cid = gemini_client_id_input.get_untracked();
                                                            let csec = gemini_client_secret_input.get_untracked();
                                                            set_oauth_busy.set(true);
                                                            spawn_local(async move {
                                                                match start_gemini_oauth_login(&cid, &csec).await {
                                                                    Ok(updated) => {
                                                                        let pref = updated.gemini_model.clone().or_else(|| Some(DEFAULT_GEMINI_MODEL.to_string()));
                                                                        set_settings.set(updated);
                                                                        set_gemini_auth_mode.set(GeminiAuthMode::OAuthDesktop);
                                                                        refresh_ai_provider(AiProviderKind::Gemini, pref);
                                                                    }
                                                                    Err(e) => set_status_banner.set(Some((true, format!("Google OAuth failed: {e}")))),
                                                                }
                                                                set_oauth_busy.set(false);
                                                            });
                                                        }
                                                    >{move || if oauth_busy.get() { "Waiting for browser sign-in..." } else { "Sign in with Google" }}</button>
                                                    {if signed_in {
                                                        view! {
                                                            <button
                                                                type="button"
                                                                on:click=move |_| {
                                                                    spawn_local(async move {
                                                                        if let Ok(updated) = sign_out_gemini_oauth().await {
                                                                            set_settings.set(updated);
                                                                            refresh_ai_provider(AiProviderKind::Gemini, None);
                                                                        }
                                                                    });
                                                                }
                                                            >"Sign Out"</button>
                                                            <span class="mono" style="color:var(--success);">"Signed in via OAuth"</span>
                                                        }.into_any()
                                                    } else {
                                                        view! { <span></span> }.into_any()
                                                    }}
                                                </div>
                                            </div>
                                        }.into_any()
                                    }}

                                    <div class="form-row">
                                        <label>"Gemini API Base URL"</label>
                                        <input
                                            type="text"
                                            prop:value=move || gemini_url_input.get()
                                            on:input=move |ev| set_gemini_url_input.set(event_target_value(&ev))
                                        />
                                    </div>
                                </div>
                            }.into_any(),
                            AiProviderKind::OpenAiCompatible => view! {
                                <div class="form-row" style="gap:6px;">
                                    <label>"OpenAI-Compatible Base URL (LM Studio, vLLM, OpenAI, Groq, OpenRouter)"</label>
                                    <input
                                        type="text"
                                        placeholder="http://127.0.0.1:1234/v1"
                                        prop:value=move || openai_url_input.get()
                                        on:input=move |ev| set_openai_url_input.set(event_target_value(&ev))
                                    />
                                    <label>"API Key (leave blank for local keyless servers)"</label>
                                    <input
                                        type="password"
                                        placeholder="sk-... (optional)"
                                        prop:value=move || openai_key_input.get()
                                        on:input=move |ev| set_openai_key_input.set(event_target_value(&ev))
                                    />
                                </div>
                            }.into_any(),
                        }}

                        <div class="row-inline">
                            <button
                                type="button"
                                class="primary"
                                on:click=move |_| {
                                    let active_prov = ai_provider.get_untracked();
                                    let mut s = settings.get_untracked();
                                    s.ai_provider = active_prov;
                                    s.ollama_url = ollama_url_input.get_untracked();
                                    s.gemini_auth_mode = gemini_auth_mode.get_untracked();
                                    s.gemini_api_key = gemini_key_input.get_untracked();
                                    s.gemini_base_url = gemini_url_input.get_untracked();
                                    s.gemini_oauth_client_id = gemini_client_id_input.get_untracked();
                                    s.gemini_oauth_client_secret = gemini_client_secret_input.get_untracked();
                                    s.openai_base_url = openai_url_input.get_untracked();
                                    s.openai_api_key = openai_key_input.get_untracked();
                                    let preferred = match active_prov {
                                        AiProviderKind::Ollama => s.selected_model.clone(),
                                        AiProviderKind::Gemini => s
                                            .gemini_model
                                            .clone()
                                            .or_else(|| Some(DEFAULT_GEMINI_MODEL.to_string())),
                                        AiProviderKind::OpenAiCompatible => s.openai_model.clone(),
                                    };
                                    spawn_local(async move {
                                        if let Ok(saved) = save_settings(&s).await {
                                            set_settings.set(saved);
                                        }
                                        refresh_ai_provider(active_prov, preferred);
                                    });
                                }
                            >"Save & Test Active AI Plugin"</button>
                            <span class="mono" style="color:var(--text-secondary);">
                                {move || {
                                    let st = ai_status.get();
                                    if st.connected {
                                        format!("{} connected ({} models)", st.provider.display_name(), st.models.len())
                                    } else {
                                        st.error.unwrap_or_else(|| "Not connected".to_string())
                                    }
                                }}
                            </span>
                        </div>
                    </div>
                </div>
                <div class="dialog-footer">
                    <button type="button" class="primary" on:click=move |_| { if let Some(d) = settings_dialog_ref.get() { d.close(); } }>"Done"</button>
                </div>
            </dialog>
        </div>
    }
}
