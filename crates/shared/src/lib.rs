use serde::{Deserialize, Serialize};

pub const DEFAULT_WEEKLY_INTERVAL_SECONDS: u64 = 7 * 24 * 60 * 60; // 604,800s (7 days)
pub const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11434";
pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";
pub const DEFAULT_GEMINI_MODEL: &str = "gemini-2.5-flash";
pub const DEFAULT_GEMINI_OAUTH_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const DEFAULT_GEMINI_OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const DEFAULT_OPENAI_BASE_URL: &str = "http://127.0.0.1:1234/v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TexEngine {
    #[default]
    PdfLaTeX,
    XeLaTeX,
    LuaLaTeX,
}

impl TexEngine {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PdfLaTeX => "pdflatex",
            Self::XeLaTeX => "xelatex",
            Self::LuaLaTeX => "lualatex",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::PdfLaTeX => "pdfLaTeX",
            Self::XeLaTeX => "XeLaTeX",
            Self::LuaLaTeX => "LuaLaTeX",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BibBackend {
    #[default]
    Biber,
    BibTeX,
}

impl BibBackend {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Biber => "biber",
            Self::BibTeX => "bibtex",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Biber => "Biber (biblatex)",
            Self::BibTeX => "BibTeX",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectConfig {
    pub name: String,
    pub main_file: String,
    pub engine: TexEngine,
    pub bib_backend: BibBackend,
    pub last_good_pdf_rel: Option<String>,
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            name: "Untitled Manuscript".to_string(),
            main_file: "main.tex".to_string(),
            engine: TexEngine::PdfLaTeX,
            bib_backend: BibBackend::Biber,
            last_good_pdf_rel: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Tex,
    Bib,
    StyleOrClass,
    Figure,
    Pdf,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub kind: FileKind,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSummary {
    pub root_dir: String,
    pub config: ProjectConfig,
    pub files: Vec<FileEntry>,
    pub has_compiled_pdf: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticCategory {
    Syntax,
    MissingPackage,
    MissingFont,
    ExternalToolRequired,
    Bibliography,
    General,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Diagnostic {
    pub file: Option<String>,
    pub line: Option<u32>,
    pub severity: DiagnosticSeverity,
    pub category: DiagnosticCategory,
    pub message: String,
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompileResult {
    pub success: bool,
    pub engine: TexEngine,
    pub bib_backend: BibBackend,
    pub isolation_mode: String,
    pub shell_escape_enabled: bool,
    pub pdf_updated: bool,
    pub has_pdf: bool,
    pub diagnostics: Vec<Diagnostic>,
    pub raw_log: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AiProviderKind {
    #[default]
    Ollama,
    Gemini,
    OpenAiCompatible,
}

impl AiProviderKind {
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Ollama => "Ollama (Local)",
            Self::Gemini => "Gemini AI",
            Self::OpenAiCompatible => "OpenAI-Compatible",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GeminiAuthMode {
    #[default]
    ApiKey,
    OAuthDesktop,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AiProviderStatus {
    pub provider: AiProviderKind,
    pub connected: bool,
    pub endpoint: String,
    pub models: Vec<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OllamaStatus {
    pub connected: bool,
    pub base_url: String,
    pub models: Vec<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiActionKind {
    Proofread,
    ImproveClarity,
    Shorten,
    SimpleAcademicEnglish,
    NotesToLatex,
    CustomInstruction,
    DraftAbstract,
    DraftDiscussion,
    ReviewerRevision,
    FixMath,
    FormatTable,
    CheckCitations,
}

impl AiActionKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Proofread => "Proofread",
            Self::ImproveClarity => "Improve Clarity",
            Self::Shorten => "Shorten",
            Self::SimpleAcademicEnglish => "Simple Academic English",
            Self::NotesToLatex => "Notes -> LaTeX",
            Self::CustomInstruction => "Custom Instruction",
            Self::DraftAbstract => "Draft Abstract",
            Self::DraftDiscussion => "Draft Discussion",
            Self::ReviewerRevision => "Reviewer Revision",
            Self::FixMath => "Fix Math / Equations",
            Self::FormatTable => "Format LaTeX Table",
            Self::CheckCitations => "Check Citations & Labels",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiRequest {
    #[serde(default)]
    pub provider: AiProviderKind,
    pub model: String,
    pub action: AiActionKind,
    pub selected_text: String,
    pub custom_instruction: Option<String>,
    pub notes_or_results: Option<String>,
    pub reviewer_comment: Option<String>,
    pub file_path: Option<String>,
    pub start_offset: Option<usize>,
    pub end_offset: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffKind {
    Equal,
    Delete,
    Insert,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffSegment {
    pub kind: DiffKind,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiResponse {
    #[serde(default)]
    pub provider: AiProviderKind,
    pub action: AiActionKind,
    pub original_text: String,
    pub proposed_text: String,
    pub reviewer_response: Option<String>,
    pub diff: Vec<DiffSegment>,
    pub file_path: Option<String>,
    pub start_offset: Option<usize>,
    pub end_offset: Option<usize>,
    pub model_used: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectFileContext {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiChatTurn {
    pub role: ChatRole,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchHunk {
    pub search: String,
    pub replace: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposedFileEdit {
    pub file_path: String,
    pub summary: String,
    pub original_snapshot: String,
    pub proposed_content: String,
    #[serde(default)]
    pub hunks: Vec<PatchHunk>,
    pub diff: Vec<DiffSegment>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PaperOutlineSummary {
    #[serde(default)]
    pub sections: Vec<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub citation_keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiChatRequest {
    #[serde(default)]
    pub provider: AiProviderKind,
    pub model: String,
    pub user_query: String,
    #[serde(default)]
    pub history: Vec<AiChatTurn>,
    pub active_file: Option<String>,
    #[serde(default)]
    pub files_context: Vec<ProjectFileContext>,
    #[serde(default)]
    pub paper_outline: Option<PaperOutlineSummary>,
    #[serde(default)]
    pub compile_diagnostics: Vec<Diagnostic>,
    pub compile_log_tail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiChatResponse {
    pub reply: String,
    #[serde(default)]
    pub proposed_edits: Vec<ProposedFileEdit>,
    #[serde(default)]
    pub context_summary: String,
    #[serde(default)]
    pub provider: AiProviderKind,
    pub model_used: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TexDistributionMode {
    AppManaged,
    #[default]
    SystemOs,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppManagedTexConfig {
    pub install_dir: String,
    pub tlmgr_path: String,
    pub repository: String,
    pub installed: bool,
}

impl Default for AppManagedTexConfig {
    fn default() -> Self {
        Self {
            install_dir: String::new(),
            tlmgr_path: String::new(),
            repository: "https://mirror.ctan.org/systems/texlive/tlnet".to_string(),
            installed: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SystemOsTexConfig {
    pub bin_dir: String,
    pub detected_distro: String,
    pub update_instructions: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateOutcome {
    Success,
    NoUpdates,
    DeferredBuildRunning,
    Failed,
    UpgradeRequired,
    SkippedPaused,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateLogEntry {
    pub timestamp: String,
    pub outcome: UpdateOutcome,
    pub summary: String,
    pub details: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchedulerSettings {
    pub interval_seconds: u64,
    pub paused: bool,
    pub first_setup_at: Option<String>,
    pub last_successful_update: Option<String>,
    pub next_scheduled_update: Option<String>,
    pub retry_after: Option<String>,
    pub scheduler_backend: String,
    pub scheduler_registered: bool,
}

impl Default for SchedulerSettings {
    fn default() -> Self {
        Self {
            interval_seconds: DEFAULT_WEEKLY_INTERVAL_SECONDS,
            paused: false,
            first_setup_at: None,
            last_successful_update: None,
            next_scheduled_update: None,
            retry_after: None,
            scheduler_backend: "systemd-user".to_string(),
            scheduler_registered: false,
        }
    }
}

fn default_gemini_base_url() -> String {
    DEFAULT_GEMINI_BASE_URL.to_string()
}

fn default_gemini_oauth_auth_url() -> String {
    DEFAULT_GEMINI_OAUTH_AUTH_URL.to_string()
}

fn default_gemini_oauth_token_url() -> String {
    DEFAULT_GEMINI_OAUTH_TOKEN_URL.to_string()
}

fn default_openai_base_url() -> String {
    DEFAULT_OPENAI_BASE_URL.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub ai_enabled: bool,
    #[serde(default)]
    pub ai_provider: AiProviderKind,
    pub ollama_url: String,
    pub selected_model: Option<String>,
    #[serde(default)]
    pub gemini_auth_mode: GeminiAuthMode,
    #[serde(default)]
    pub gemini_api_key: String,
    #[serde(default = "default_gemini_base_url")]
    pub gemini_base_url: String,
    #[serde(default)]
    pub gemini_model: Option<String>,
    #[serde(default)]
    pub gemini_oauth_client_id: String,
    #[serde(default)]
    pub gemini_oauth_client_secret: String,
    #[serde(default)]
    pub gemini_oauth_access_token: String,
    #[serde(default)]
    pub gemini_oauth_refresh_token: String,
    #[serde(default)]
    pub gemini_oauth_expires_at: Option<String>,
    #[serde(default = "default_gemini_oauth_auth_url")]
    pub gemini_oauth_auth_url: String,
    #[serde(default = "default_gemini_oauth_token_url")]
    pub gemini_oauth_token_url: String,
    #[serde(default = "default_openai_base_url")]
    pub openai_base_url: String,
    #[serde(default)]
    pub openai_api_key: String,
    #[serde(default)]
    pub openai_model: Option<String>,
    pub tex_mode: TexDistributionMode,
    pub app_managed_tex: AppManagedTexConfig,
    pub system_os_tex: SystemOsTexConfig,
    pub scheduler: SchedulerSettings,
    pub distribution_upgrade_notice: Option<String>,
    pub update_log: Vec<UpdateLogEntry>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            ai_enabled: false,
            ai_provider: AiProviderKind::Ollama,
            ollama_url: DEFAULT_OLLAMA_URL.to_string(),
            selected_model: None,
            gemini_auth_mode: GeminiAuthMode::ApiKey,
            gemini_api_key: String::new(),
            gemini_base_url: DEFAULT_GEMINI_BASE_URL.to_string(),
            gemini_model: Some(DEFAULT_GEMINI_MODEL.to_string()),
            gemini_oauth_client_id: String::new(),
            gemini_oauth_client_secret: String::new(),
            gemini_oauth_access_token: String::new(),
            gemini_oauth_refresh_token: String::new(),
            gemini_oauth_expires_at: None,
            gemini_oauth_auth_url: DEFAULT_GEMINI_OAUTH_AUTH_URL.to_string(),
            gemini_oauth_token_url: DEFAULT_GEMINI_OAUTH_TOKEN_URL.to_string(),
            openai_base_url: DEFAULT_OPENAI_BASE_URL.to_string(),
            openai_api_key: String::new(),
            openai_model: None,
            tex_mode: TexDistributionMode::SystemOs,
            app_managed_tex: AppManagedTexConfig::default(),
            system_os_tex: SystemOsTexConfig::default(),
            scheduler: SchedulerSettings::default(),
            distribution_upgrade_notice: None,
            update_log: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TexDetectionReport {
    pub system_pdflatex: Option<String>,
    pub system_xelatex: Option<String>,
    pub system_lualatex: Option<String>,
    pub system_latexmk: Option<String>,
    pub system_biber: Option<String>,
    pub system_bibtex: Option<String>,
    pub system_tlmgr: Option<String>,
    pub detected_distro: String,
    pub os_update_instructions: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateRunResult {
    pub outcome: UpdateOutcome,
    pub summary: String,
    pub details: String,
    pub settings: AppSettings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TemplateCategory {
    General,
    Journal,
    Conference,
    Preprint,
    Thesis,
    Presentation,
    Cv,
}

impl TemplateCategory {
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Journal => "Journal",
            Self::Conference => "Conference",
            Self::Preprint => "Preprint",
            Self::Thesis => "Thesis",
            Self::Presentation => "Presentation",
            Self::Cv => "CV / Resume",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemplateCatalogItem {
    pub id: String,
    pub title: String,
    pub category: TemplateCategory,
    pub venue: String,
    pub summary: String,
    pub document_class: String,
    pub engine: TexEngine,
    pub bib_backend: BibBackend,
    pub overleaf_url: String,
    pub tags: Vec<String>,
    pub class_installed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PdfSyncTarget {
    pub file: String,
    pub line: u32,
    pub column: Option<u32>,
    pub matched_text: Option<String>,
    pub method: String,
}
