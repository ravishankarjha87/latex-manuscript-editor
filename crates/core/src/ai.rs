use crate::updater::{load_settings, save_settings, AppPaths};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use latex_manuscript_shared::{
    AiActionKind, AiChatRequest, AiChatResponse, AiProviderKind, AiProviderStatus, AiRequest,
    AiResponse, AppSettings, ChatRole, DiffKind, DiffSegment, GeminiAuthMode, OllamaStatus,
    PaperOutlineSummary, PatchHunk, ProjectFileContext, ProposedFileEdit, DEFAULT_GEMINI_BASE_URL,
    DEFAULT_GEMINI_MODEL, DEFAULT_GEMINI_OAUTH_AUTH_URL, DEFAULT_GEMINI_OAUTH_TOKEN_URL,
    DEFAULT_OLLAMA_URL, DEFAULT_OPENAI_BASE_URL,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use similar::{ChangeTag, TextDiff};
use std::env;
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

const GEMINI_OAUTH_SCOPE: &str = "https://www.googleapis.com/auth/generative-language";

#[derive(Debug, Error)]
pub enum AiError {
    #[error("AI provider is offline or unreachable at {url}: {reason}")]
    Offline { url: String, reason: String },
    #[error("No AI model selected or available.")]
    NoModelSelected,
    #[error("Gemini API key is missing. Add it in Settings or set GEMINI_API_KEY.")]
    MissingApiKey,
    #[error("Gemini Google OAuth sign-in is required or expired. Sign in via Settings.")]
    OAuthNotSignedIn,
    #[error("Gemini OAuth failed: {0}")]
    OAuthFailed(String),
    #[error("AI provider returned HTTP {status}: {body}")]
    ApiError { status: u16, body: String },
    #[error("AI provider returned an empty response.")]
    EmptyResponse,
    #[error("Selection changed while AI was generating (expected snapshot no longer matches editor text).")]
    SelectionChanged,
    #[error("HTTP/JSON error: {0}")]
    Http(#[from] reqwest::Error),
}

#[derive(Debug, Clone)]
pub struct AiPluginConfig {
    pub ollama_url: String,
    pub gemini_auth_mode: GeminiAuthMode,
    pub gemini_base_url: String,
    pub gemini_api_key: String,
    pub gemini_oauth_access_token: String,
    pub openai_base_url: String,
    pub openai_api_key: String,
}

impl Default for AiPluginConfig {
    fn default() -> Self {
        Self {
            ollama_url: DEFAULT_OLLAMA_URL.to_string(),
            gemini_auth_mode: GeminiAuthMode::ApiKey,
            gemini_base_url: DEFAULT_GEMINI_BASE_URL.to_string(),
            gemini_api_key: String::new(),
            gemini_oauth_access_token: String::new(),
            openai_base_url: DEFAULT_OPENAI_BASE_URL.to_string(),
            openai_api_key: String::new(),
        }
    }
}

impl AiPluginConfig {
    pub fn from_settings(s: &AppSettings) -> Self {
        Self {
            ollama_url: s.ollama_url.clone(),
            gemini_auth_mode: s.gemini_auth_mode,
            gemini_base_url: s.gemini_base_url.clone(),
            gemini_api_key: s.gemini_api_key.clone(),
            gemini_oauth_access_token: s.gemini_oauth_access_token.clone(),
            openai_base_url: s.openai_base_url.clone(),
            openai_api_key: s.openai_api_key.clone(),
        }
    }
}

pub fn resolve_gemini_api_key(configured: &str) -> String {
    let trimmed = configured.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    env::var("GEMINI_API_KEY")
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

pub fn default_gemini_models() -> Vec<String> {
    vec![
        DEFAULT_GEMINI_MODEL.to_string(),
        "gemini-2.5-pro".to_string(),
        "gemini-2.0-flash".to_string(),
    ]
}

#[derive(Debug, Deserialize)]
struct OllamaTagsResponse {
    #[serde(default)]
    models: Vec<OllamaModelInfo>,
}

#[derive(Debug, Deserialize)]
struct OllamaModelInfo {
    name: String,
}

#[derive(Debug, Serialize)]
struct OllamaGenerateRequest<'a> {
    model: &'a str,
    system: &'a str,
    prompt: &'a str,
    stream: bool,
    options: OllamaOptions,
}

#[derive(Debug, Serialize)]
struct OllamaOptions {
    temperature: f32,
}

#[derive(Debug, Deserialize)]
struct OllamaGenerateResponse {
    response: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiModelsResponse {
    #[serde(default)]
    models: Vec<GeminiModelEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiModelEntry {
    name: String,
    #[serde(default)]
    supported_generation_methods: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiGenerateRequest<'a> {
    system_instruction: GeminiContent<'a>,
    contents: Vec<GeminiRoleContent<'a>>,
    generation_config: GeminiGenerationConfig,
}

#[derive(Debug, Serialize)]
struct GeminiContent<'a> {
    parts: Vec<GeminiPart<'a>>,
}

#[derive(Debug, Serialize)]
struct GeminiRoleContent<'a> {
    role: &'a str,
    parts: Vec<GeminiPart<'a>>,
}

#[derive(Debug, Serialize)]
struct GeminiPart<'a> {
    text: &'a str,
}

#[derive(Debug, Serialize)]
struct GeminiGenerationConfig {
    temperature: f32,
}

#[derive(Debug, Deserialize)]
struct GeminiGenerateResponse {
    #[serde(default)]
    candidates: Vec<GeminiCandidate>,
}

#[derive(Debug, Deserialize)]
struct GeminiCandidate {
    content: Option<GeminiCandidateContent>,
}

#[derive(Debug, Deserialize)]
struct GeminiCandidateContent {
    #[serde(default)]
    parts: Vec<GeminiCandidatePart>,
}

#[derive(Debug, Deserialize)]
struct GeminiCandidatePart {
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OAuthTokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct OpenAiModelsResponse {
    #[serde(default)]
    data: Vec<OpenAiModelEntry>,
}

#[derive(Debug, Deserialize)]
struct OpenAiModelEntry {
    id: String,
}

#[derive(Debug, Serialize)]
struct OpenAiChatRequest<'a> {
    model: &'a str,
    messages: Vec<OpenAiMessage<'a>>,
    temperature: f32,
}

#[derive(Debug, Serialize)]
struct OpenAiMessage<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Debug, Deserialize)]
struct OpenAiChatResponse {
    #[serde(default)]
    choices: Vec<OpenAiChoice>,
}

#[derive(Debug, Deserialize)]
struct OpenAiChoice {
    message: Option<OpenAiChoiceMessage>,
}

#[derive(Debug, Deserialize)]
struct OpenAiChoiceMessage {
    content: Option<String>,
}

/// Generates a cryptographic PKCE `(code_verifier, code_challenge)` pair (`S256`).
pub fn generate_pkce_pair() -> Result<(String, String), AiError> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw)
        .map_err(|e| AiError::OAuthFailed(format!("RNG failure generating PKCE verifier: {e}")))?;
    let verifier = URL_SAFE_NO_PAD.encode(raw);
    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = URL_SAFE_NO_PAD.encode(digest);
    Ok((verifier, challenge))
}

fn generate_oauth_state() -> Result<String, AiError> {
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw)
        .map_err(|e| AiError::OAuthFailed(format!("RNG failure generating OAuth state: {e}")))?;
    Ok(URL_SAFE_NO_PAD.encode(raw))
}

/// Launches a loopback HTTP callback server and performs Google OAuth 2.0 PKCE login.
pub async fn start_gemini_oauth_login_with_launcher<F>(
    paths: &AppPaths,
    client_id: &str,
    client_secret: &str,
    auth_url: &str,
    token_url: &str,
    launch_browser: F,
) -> Result<AppSettings, AiError>
where
    F: FnOnce(&str) -> Result<(), String>,
{
    let cid = client_id.trim();
    if cid.is_empty() {
        return Err(AiError::OAuthFailed(
            "Enter a Google OAuth Desktop Client ID first (or use a free Gemini API key)."
                .to_string(),
        ));
    }

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| AiError::OAuthFailed(format!("Failed to bind loopback callback port: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| AiError::OAuthFailed(e.to_string()))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/oauth/callback");

    let (verifier, challenge) = generate_pkce_pair()?;
    let state = generate_oauth_state()?;

    let auth_base = if auth_url.trim().is_empty() {
        DEFAULT_GEMINI_OAUTH_AUTH_URL
    } else {
        auth_url.trim()
    };
    let mut parsed_auth = Url::parse(auth_base)
        .map_err(|e| AiError::OAuthFailed(format!("Invalid OAuth authorization URL: {e}")))?;
    parsed_auth
        .query_pairs_mut()
        .append_pair("client_id", cid)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", GEMINI_OAUTH_SCOPE)
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent")
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state);

    launch_browser(parsed_auth.as_str()).map_err(AiError::OAuthFailed)?;

    let accept_res = tokio::select! {
        res = tokio::time::timeout(Duration::from_secs(180), listener.accept()) => res,
        _ = crate::wait_for_app_shutdown() => {
            return Err(AiError::OAuthFailed("Sign-in cancelled because the application is closing.".to_string()));
        }
    };
    let (mut stream, _) = accept_res
        .map_err(|_| AiError::OAuthFailed("Timed out waiting for browser OAuth callback.".to_string()))?
        .map_err(|e| AiError::OAuthFailed(format!("Callback accept error: {e}")))?;

    let mut buf = [0u8; 4096];
    let n = stream
        .read(&mut buf)
        .await
        .map_err(|e| AiError::OAuthFailed(format!("Failed reading callback request: {e}")))?;
    let req_line = String::from_utf8_lossy(&buf[..n])
        .lines()
        .next()
        .unwrap_or("")
        .to_string();
    let path_and_query = req_line.split_whitespace().nth(1).unwrap_or("/");
    let callback_url = Url::parse(&format!("http://127.0.0.1:{port}{path_and_query}"))
        .map_err(|e| AiError::OAuthFailed(format!("Malformed callback URL: {e}")))?;

    let mut code_opt = None;
    let mut state_opt = None;
    let mut err_opt = None;
    for (k, v) in callback_url.query_pairs() {
        match k.as_ref() {
            "code" => code_opt = Some(v.into_owned()),
            "state" => state_opt = Some(v.into_owned()),
            "error" => err_opt = Some(v.into_owned()),
            _ => {}
        }
    }

    let (html_status, html_body) = if err_opt.is_some()
        || code_opt.is_none()
        || state_opt.as_deref() != Some(state.as_str())
    {
        (
            "400 Bad Request",
            "<html><body><h2>Sign-in could not be completed.</h2><p>You can close this tab and return to LaTeX Manuscript Editor.</p></body></html>",
        )
    } else {
        (
            "200 OK",
            "<html><body><h2>Google sign-in successful!</h2><p>You may close this tab and return to LaTeX Manuscript Editor.</p></body></html>",
        )
    };
    let http_reply = format!(
        "HTTP/1.1 {html_status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html_body}",
        html_body.len()
    );
    let _ = stream.write_all(http_reply.as_bytes()).await;

    if let Some(err) = err_opt {
        return Err(AiError::OAuthFailed(format!("Google returned error '{err}'")));
    }
    if state_opt.as_deref() != Some(state.as_str()) {
        return Err(AiError::OAuthFailed("OAuth CSRF state mismatch.".to_string()));
    }
    let code = code_opt.ok_or_else(|| AiError::OAuthFailed("Missing authorization code.".to_string()))?;

    let tok_endpoint = if token_url.trim().is_empty() {
        DEFAULT_GEMINI_OAUTH_TOKEN_URL
    } else {
        token_url.trim()
    };

    let client = crate::shared_http_client()?;
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("client_id", cid),
        ("redirect_uri", &redirect_uri),
        ("code_verifier", &verifier),
    ];
    let csec = client_secret.trim();
    if !csec.is_empty() {
        form.push(("client_secret", csec));
    }

    let tok_resp = client
        .post(tok_endpoint)
        .timeout(Duration::from_secs(20))
        .form(&form)
        .send()
        .await?;
    if !tok_resp.status().is_success() {
        let status = tok_resp.status().as_u16();
        let body = tok_resp.text().await.unwrap_or_default();
        return Err(AiError::ApiError { status, body });
    }
    let tokens: OAuthTokenResponse = tok_resp.json().await?;

    let mut settings = load_settings(paths)
        .map_err(|e| AiError::OAuthFailed(format!("Failed loading settings: {e}")))?;
    settings.ai_provider = AiProviderKind::Gemini;
    settings.gemini_auth_mode = GeminiAuthMode::OAuthDesktop;
    settings.gemini_oauth_client_id = cid.to_string();
    settings.gemini_oauth_client_secret = csec.to_string();
    settings.gemini_oauth_auth_url = auth_base.to_string();
    settings.gemini_oauth_token_url = tok_endpoint.to_string();
    settings.gemini_oauth_access_token = tokens.access_token;
    if let Some(ref rt) = tokens.refresh_token {
        settings.gemini_oauth_refresh_token = rt.clone();
    }
    settings.gemini_oauth_expires_at = tokens
        .expires_in
        .map(|secs| (Utc::now() + ChronoDuration::seconds(secs)).to_rfc3339());
    if settings.gemini_model.is_none() {
        settings.gemini_model = Some(DEFAULT_GEMINI_MODEL.to_string());
    }
    save_settings(paths, &settings)
        .map_err(|e| AiError::OAuthFailed(format!("Failed saving settings: {e}")))?;

    Ok(settings)
}

pub async fn start_gemini_oauth_login(
    paths: &AppPaths,
    client_id: &str,
    client_secret: &str,
) -> Result<AppSettings, AiError> {
    let settings = load_settings(paths)
        .map_err(|e| AiError::OAuthFailed(format!("Failed loading settings: {e}")))?;
    start_gemini_oauth_login_with_launcher(
        paths,
        client_id,
        client_secret,
        &settings.gemini_oauth_auth_url,
        &settings.gemini_oauth_token_url,
        |url| crate::open_url_in_browser(url),
    )
    .await
}

/// Ensures a valid Gemini OAuth access token, refreshing via `refresh_token` if needed.
pub async fn ensure_valid_gemini_oauth_token(
    paths_opt: Option<&AppPaths>,
    settings: &mut AppSettings,
) -> Result<String, AiError> {
    let has_access = !settings.gemini_oauth_access_token.trim().is_empty();
    let is_expired = settings
        .gemini_oauth_expires_at
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc) <= Utc::now() + ChronoDuration::seconds(60))
        .unwrap_or(false);

    if has_access && !is_expired {
        return Ok(settings.gemini_oauth_access_token.clone());
    }

    if settings.gemini_oauth_refresh_token.trim().is_empty()
        || settings.gemini_oauth_client_id.trim().is_empty()
    {
        if has_access && !is_expired {
            return Ok(settings.gemini_oauth_access_token.clone());
        }
        return Err(AiError::OAuthNotSignedIn);
    }

    let tok_endpoint = if settings.gemini_oauth_token_url.trim().is_empty() {
        DEFAULT_GEMINI_OAUTH_TOKEN_URL
    } else {
        settings.gemini_oauth_token_url.trim()
    };
    let client = crate::shared_http_client()?;
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", settings.gemini_oauth_refresh_token.trim()),
        ("client_id", settings.gemini_oauth_client_id.trim()),
    ];
    let csec = settings.gemini_oauth_client_secret.trim();
    if !csec.is_empty() {
        form.push(("client_secret", csec));
    }

    let resp = client
        .post(tok_endpoint)
        .timeout(Duration::from_secs(20))
        .form(&form)
        .send()
        .await?;
    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        return Err(AiError::ApiError { status, body });
    }
    let tokens: OAuthTokenResponse = resp.json().await?;
    settings.gemini_oauth_access_token = tokens.access_token.clone();
    if let Some(rt) = tokens.refresh_token {
        settings.gemini_oauth_refresh_token = rt;
    }
    settings.gemini_oauth_expires_at = tokens
        .expires_in
        .map(|secs| (Utc::now() + ChronoDuration::seconds(secs)).to_rfc3339());

    if let Some(paths) = paths_opt {
        let _ = save_settings(paths, settings);
    }
    Ok(tokens.access_token)
}

/// Checks whether Ollama is running at `base_url` and returns installed compatible models.
pub async fn check_ollama_status(base_url: &str) -> OllamaStatus {
    let trimmed = base_url.trim_end_matches('/');
    let client = match crate::shared_http_client() {
        Ok(c) => c,
        Err(e) => {
            return OllamaStatus {
                connected: false,
                base_url: trimmed.to_string(),
                models: Vec::new(),
                error: Some(e.to_string()),
            }
        }
    };

    let url = format!("{trimmed}/api/tags");
    match client.get(&url).timeout(Duration::from_secs(3)).send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<OllamaTagsResponse>().await {
            Ok(tags) => OllamaStatus {
                connected: true,
                base_url: trimmed.to_string(),
                models: tags.models.into_iter().map(|m| m.name).collect(),
                error: None,
            },
            Err(e) => OllamaStatus {
                connected: false,
                base_url: trimmed.to_string(),
                models: Vec::new(),
                error: Some(format!("Failed to parse Ollama /api/tags response: {e}")),
            },
        },
        Ok(resp) => OllamaStatus {
            connected: false,
            base_url: trimmed.to_string(),
            models: Vec::new(),
            error: Some(format!("Ollama HTTP {}", resp.status())),
        },
        Err(e) => OllamaStatus {
            connected: false,
            base_url: trimmed.to_string(),
            models: Vec::new(),
            error: Some(format!("Ollama offline ({e})")),
        },
    }
}

/// Checks Gemini API availability and lists compatible `generateContent` models
/// using either API key (`x-goog-api-key`) or OAuth 2.0 Bearer token.
pub async fn check_gemini_status_with_auth(
    base_url: &str,
    auth_mode: GeminiAuthMode,
    api_key: &str,
    oauth_access_token: &str,
) -> AiProviderStatus {
    let trimmed = if base_url.trim().is_empty() {
        DEFAULT_GEMINI_BASE_URL
    } else {
        base_url.trim().trim_end_matches('/')
    };

    let (use_bearer, credential) = match auth_mode {
        GeminiAuthMode::ApiKey => (false, resolve_gemini_api_key(api_key)),
        GeminiAuthMode::OAuthDesktop => (true, oauth_access_token.trim().to_string()),
    };

    if credential.is_empty() {
        let msg = match auth_mode {
            GeminiAuthMode::ApiKey => {
                "Enter a Gemini API key in Settings (click Get Free API Key) or set GEMINI_API_KEY."
            }
            GeminiAuthMode::OAuthDesktop => {
                "Sign in with Google (OAuth) in Settings or switch to API Key mode."
            }
        };
        return AiProviderStatus {
            provider: AiProviderKind::Gemini,
            connected: false,
            endpoint: trimmed.to_string(),
            models: default_gemini_models(),
            error: Some(msg.to_string()),
        };
    }

    let client = match crate::shared_http_client() {
        Ok(c) => c,
        Err(e) => {
            return AiProviderStatus {
                provider: AiProviderKind::Gemini,
                connected: false,
                endpoint: trimmed.to_string(),
                models: default_gemini_models(),
                error: Some(e.to_string()),
            }
        }
    };

    let url = format!("{trimmed}/v1beta/models");
    let req_builder = if use_bearer {
        client
            .get(&url)
            .timeout(Duration::from_secs(5))
            .bearer_auth(&credential)
    } else {
        client
            .get(&url)
            .timeout(Duration::from_secs(5))
            .header("x-goog-api-key", &credential)
    };

    match req_builder.send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<GeminiModelsResponse>().await {
            Ok(parsed) => {
                let mut models: Vec<String> = parsed
                    .models
                    .into_iter()
                    .filter(|m| {
                        m.supported_generation_methods.is_empty()
                            || m.supported_generation_methods
                                .iter()
                                .any(|method| method == "generateContent")
                    })
                    .map(|m| m.name.strip_prefix("models/").unwrap_or(&m.name).to_string())
                    .filter(|name| name.contains("gemini"))
                    .collect();
                if models.is_empty() {
                    models = default_gemini_models();
                }
                AiProviderStatus {
                    provider: AiProviderKind::Gemini,
                    connected: true,
                    endpoint: trimmed.to_string(),
                    models,
                    error: None,
                }
            }
            Err(e) => AiProviderStatus {
                provider: AiProviderKind::Gemini,
                connected: false,
                endpoint: trimmed.to_string(),
                models: default_gemini_models(),
                error: Some(format!("Failed to parse Gemini models response: {e}")),
            },
        },
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            AiProviderStatus {
                provider: AiProviderKind::Gemini,
                connected: false,
                endpoint: trimmed.to_string(),
                models: default_gemini_models(),
                error: Some(format!("Gemini HTTP {status}: {body}")),
            }
        }
        Err(e) => AiProviderStatus {
            provider: AiProviderKind::Gemini,
            connected: false,
            endpoint: trimmed.to_string(),
            models: default_gemini_models(),
            error: Some(format!("Gemini unreachable ({e})")),
        },
    }
}

pub async fn check_gemini_status(base_url: &str, api_key: &str) -> AiProviderStatus {
    check_gemini_status_with_auth(base_url, GeminiAuthMode::ApiKey, api_key, "").await
}

/// Checks an OpenAI-compatible API endpoint (`GET /models`) such as LM Studio, Groq, OpenRouter, or OpenAI.
pub async fn check_openai_status(base_url: &str, api_key: &str) -> AiProviderStatus {
    let trimmed = if base_url.trim().is_empty() {
        DEFAULT_OPENAI_BASE_URL
    } else {
        base_url.trim().trim_end_matches('/')
    };
    let client = match crate::shared_http_client() {
        Ok(c) => c,
        Err(e) => {
            return AiProviderStatus {
                provider: AiProviderKind::OpenAiCompatible,
                connected: false,
                endpoint: trimmed.to_string(),
                models: Vec::new(),
                error: Some(e.to_string()),
            }
        }
    };

    let url = format!("{trimmed}/models");
    let mut rb = client.get(&url).timeout(Duration::from_secs(4));
    if !api_key.trim().is_empty() {
        rb = rb.bearer_auth(api_key.trim());
    }

    match rb.send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<OpenAiModelsResponse>().await {
            Ok(parsed) => AiProviderStatus {
                provider: AiProviderKind::OpenAiCompatible,
                connected: true,
                endpoint: trimmed.to_string(),
                models: parsed.data.into_iter().map(|m| m.id).collect(),
                error: None,
            },
            Err(e) => AiProviderStatus {
                provider: AiProviderKind::OpenAiCompatible,
                connected: false,
                endpoint: trimmed.to_string(),
                models: Vec::new(),
                error: Some(format!("Failed to parse /models response: {e}")),
            },
        },
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            AiProviderStatus {
                provider: AiProviderKind::OpenAiCompatible,
                connected: false,
                endpoint: trimmed.to_string(),
                models: Vec::new(),
                error: Some(format!("OpenAI-compatible HTTP {status}: {body}")),
            }
        }
        Err(e) => AiProviderStatus {
            provider: AiProviderKind::OpenAiCompatible,
            connected: false,
            endpoint: trimmed.to_string(),
            models: Vec::new(),
            error: Some(format!("Endpoint offline ({e})")),
        },
    }
}

/// Unified status check across Ollama, Gemini, and OpenAI-compatible AI plugins.
pub async fn check_ai_provider_status(
    provider: AiProviderKind,
    cfg: &AiPluginConfig,
) -> AiProviderStatus {
    match provider {
        AiProviderKind::Ollama => {
            let st = check_ollama_status(&cfg.ollama_url).await;
            AiProviderStatus {
                provider: AiProviderKind::Ollama,
                connected: st.connected,
                endpoint: st.base_url,
                models: st.models,
                error: st.error,
            }
        }
        AiProviderKind::Gemini => {
            check_gemini_status_with_auth(
                &cfg.gemini_base_url,
                cfg.gemini_auth_mode,
                &cfg.gemini_api_key,
                &cfg.gemini_oauth_access_token,
            )
            .await
        }
        AiProviderKind::OpenAiCompatible => {
            check_openai_status(&cfg.openai_base_url, &cfg.openai_api_key).await
        }
    }
}

pub fn build_system_prompt(action: AiActionKind) -> &'static str {
    const ACADEMIC_GUARDRAILS: &str = "\
You are an academic LaTeX manuscript assistant for a PhD researcher.
STRICT RULES:
1. Preserve ALL LaTeX commands, citation keys (\\cite, \\citep, \\citet, \\autocite, etc.), \\label, \\ref, \\eqref, \\autoref, \\cref, mathematical formulas, numerical results, units, and domain terminology verbatim unless asked to convert notes into LaTeX.
2. NEVER invent citations, BibTeX keys, DOIs, datasets, p-values, sample sizes, or empirical findings.
3. If a claim requires a citation that is not supplied in the input, insert `% TODO: add supporting citation` immediately after the claim.
4. Return clean LaTeX prose without markdown wrappers or commentary unless explicitly requested below.";

    match action {
        AiActionKind::ReviewerRevision => {
            "You are an academic LaTeX manuscript assistant helping a PhD researcher address peer review.\n\
STRICT RULES:\n\
1. Preserve ALL LaTeX commands, citation keys, labels, cross-references, equations, numerical results, units, and research terminology.\n\
2. NEVER invent citations, DOIs, datasets, or empirical findings. Use `% TODO: add supporting citation` when a citation is needed.\n\
3. Output EXACTLY two sections using these exact markers:\n\
===PROPOSED_EDIT===\n\
<revised LaTeX manuscript passage only>\n\
===REVIEWER_RESPONSE===\n\
<polite, point-by-point draft response to the reviewer explaining what was revised>"
        }
        AiActionKind::DraftAbstract | AiActionKind::DraftDiscussion => {
            "You are an academic LaTeX manuscript assistant drafting scholarly sections strictly from researcher-supplied notes and results.\n\
STRICT RULES:\n\
1. Use ONLY facts, numbers, and methods present in the user's notes/results.\n\
2. Preserve all LaTeX citation keys, labels, equations, units, and terminology.\n\
3. NEVER invent citations, DOIs, datasets, or findings. Insert `% TODO: add supporting citation` where a citation is needed.\n\
4. Return ONLY the LaTeX text ready to paste into the manuscript."
        }
        _ => ACADEMIC_GUARDRAILS,
    }
}

pub fn build_user_prompt(req: &AiRequest) -> String {
    match req.action {
        AiActionKind::Proofread => format!(
            "Proofread the following LaTeX passage for grammar, spelling, punctuation, and academic register while keeping meaning and LaTeX markup intact. Return ONLY the revised LaTeX text.\n\n{}",
            req.selected_text
        ),
        AiActionKind::ImproveClarity => format!(
            "Improve the clarity and scholarly flow of the following LaTeX passage without altering technical claims, numbers, citations, or labels. Return ONLY the revised LaTeX text.\n\n{}",
            req.selected_text
        ),
        AiActionKind::Shorten => format!(
            "Shorten and tighten the following LaTeX passage while preserving every numerical result, citation, label, equation, and core scientific point. Return ONLY the revised LaTeX text.\n\n{}",
            req.selected_text
        ),
        AiActionKind::SimpleAcademicEnglish => format!(
            "Rewrite the following LaTeX passage in clear, simple academic English suitable for an international peer-reviewed journal, preserving all LaTeX commands and technical terms. Return ONLY the revised LaTeX text.\n\n{}",
            req.selected_text
        ),
        AiActionKind::NotesToLatex => format!(
            "Convert the following research notes into polished academic LaTeX prose (preserving any supplied numbers/citations and adding `% TODO: add supporting citation` where evidence needs a citation). Return ONLY the LaTeX text.\n\n{}",
            req.selected_text
        ),
        AiActionKind::CustomInstruction => format!(
            "Follow this instruction: {}\n\nApply it to the following LaTeX passage and return ONLY the revised LaTeX text:\n\n{}",
            req.custom_instruction.as_deref().unwrap_or("Revise carefully."),
            req.selected_text
        ),
        AiActionKind::DraftAbstract => format!(
            "Draft a concise, structured academic abstract in LaTeX from these notes and results (use ONLY supplied findings; add `% TODO: add supporting citation` if a background citation is needed):\n\n{}\n\n{}",
            req.notes_or_results.as_deref().unwrap_or(""),
            req.selected_text
        ),
        AiActionKind::DraftDiscussion => format!(
            "Draft an academic Discussion passage in LaTeX from these notes and results (do not invent findings or citations; use `% TODO: add supporting citation` where needed):\n\n{}\n\n{}",
            req.notes_or_results.as_deref().unwrap_or(""),
            req.selected_text
        ),
        AiActionKind::ReviewerRevision => format!(
            "Reviewer comment:\n{}\n\nOriginal manuscript passage:\n{}\n\nAdditional researcher notes (if any):\n{}",
            req.reviewer_comment.as_deref().unwrap_or("(none provided)"),
            req.selected_text,
            req.notes_or_results.as_deref().unwrap_or("(none)")
        ),
        AiActionKind::FixMath => format!(
            "Check, balance, and fix LaTeX mathematical notation, delimiters, equation/align environments, and physical units in this selection while preserving all symbols, numbers, and labels. Return ONLY the corrected LaTeX text.\n\n{}",
            req.selected_text
        ),
        AiActionKind::FormatTable => format!(
            "Convert or clean up the following data/text into a publication-ready LaTeX table using `booktabs` (`\\toprule`, `\\midrule`, `\\bottomrule`) and proper column alignment, preserving every supplied number and unit. Return ONLY the LaTeX table.\n\n{}",
            req.selected_text
        ),
        AiActionKind::CheckCitations => format!(
            "Review citations and cross-references (`\\cite`, `\\ref`, `\\eqref`) in the following LaTeX passage. Keep all existing keys and labels intact, fix LaTeX citation/reference syntax errors if any, and insert `% TODO: add supporting citation` where an unsupported claim needs a reference. Return ONLY the revised LaTeX text.\n\n{}",
            req.selected_text
        ),
    }
}

pub fn strip_markdown_fences(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("```") {
        let mut lines: Vec<&str> = trimmed.lines().collect();
        if !lines.is_empty() && lines[0].starts_with("```") {
            lines.remove(0);
        }
        if !lines.is_empty() && lines.last().map(|l| l.trim() == "```").unwrap_or(false) {
            lines.pop();
        }
        return lines.join("\n").trim().to_string();
    }
    trimmed.to_string()
}

pub fn parse_ai_output(action: AiActionKind, raw_output: &str) -> (String, Option<String>) {
    if action == AiActionKind::ReviewerRevision {
        let cleaned = strip_markdown_fences(raw_output);
        if let Some(edit_idx) = cleaned.find("===PROPOSED_EDIT===") {
            let after_edit = &cleaned[edit_idx + "===PROPOSED_EDIT===".len()..];
            if let Some(resp_idx) = after_edit.find("===REVIEWER_RESPONSE===") {
                let edit = after_edit[..resp_idx].trim().to_string();
                let resp = after_edit[resp_idx + "===REVIEWER_RESPONSE===".len()..]
                    .trim()
                    .to_string();
                return (strip_markdown_fences(&edit), Some(resp));
            }
        }
        // Fallback if model omitted markers
        return (
            cleaned.clone(),
            Some("Revision drafted. Please review and customize your response letter.".to_string()),
        );
    }

    (strip_markdown_fences(raw_output), None)
}

/// Computes a fine-grained word-and-whitespace diff between `original` and `proposed`.
pub fn compute_word_diff(original: &str, proposed: &str) -> Vec<DiffSegment> {
    let diff = TextDiff::from_words(original, proposed);
    collect_diff_segments(diff.iter_all_changes())
}

/// Computes a line-by-line diff suitable for reviewing whole-file proposed edits.
pub fn compute_line_diff(original: &str, proposed: &str) -> Vec<DiffSegment> {
    let diff = TextDiff::from_lines(original, proposed);
    collect_diff_segments(diff.iter_all_changes())
}

fn collect_diff_segments<'a>(
    changes: impl Iterator<Item = similar::Change<&'a str>>,
) -> Vec<DiffSegment> {
    let mut segments: Vec<DiffSegment> = Vec::new();
    for change in changes {
        let kind = match change.tag() {
            ChangeTag::Equal => DiffKind::Equal,
            ChangeTag::Delete => DiffKind::Delete,
            ChangeTag::Insert => DiffKind::Insert,
        };
        let text = change.value().to_string();
        if let Some(last) = segments.last_mut() {
            if last.kind == kind {
                last.text.push_str(&text);
                continue;
            }
        }
        segments.push(DiffSegment { kind, text });
    }
    segments
}

/// Shared transport calling Ollama, Gemini (API Key or OAuth Bearer), or OpenAI-compatible APIs.
async fn call_provider_messages(
    cfg: &AiPluginConfig,
    provider: AiProviderKind,
    model: &str,
    system: &str,
    messages: &[(ChatRole, String)],
) -> Result<String, AiError> {
    let client = crate::shared_http_client()?;
    let req_timeout = Duration::from_secs(120);

    match provider {
        AiProviderKind::Ollama => {
            let trimmed = cfg.ollama_url.trim_end_matches('/');
            let prompt = if messages.len() == 1 && messages[0].0 == ChatRole::User {
                messages[0].1.clone()
            } else {
                messages
                    .iter()
                    .map(|(role, text)| match role {
                        ChatRole::User => format!("USER:\n{text}"),
                        ChatRole::Assistant => format!("ASSISTANT:\n{text}"),
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n")
            };
            let payload = OllamaGenerateRequest {
                model,
                system,
                prompt: &prompt,
                stream: false,
                options: OllamaOptions { temperature: 0.2 },
            };
            let url = format!("{trimmed}/api/generate");
            let resp = client
                .post(&url)
                .timeout(req_timeout)
                .json(&payload)
                .send()
                .await
                .map_err(|e| {
                AiError::Offline {
                    url: trimmed.to_string(),
                    reason: e.to_string(),
                }
            })?;
            if !resp.status().is_success() {
                let status = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                return Err(AiError::ApiError { status, body });
            }
            let gen_resp: OllamaGenerateResponse = resp.json().await?;
            Ok(gen_resp.response)
        }
        AiProviderKind::Gemini => {
            let (use_bearer, credential) = match cfg.gemini_auth_mode {
                GeminiAuthMode::ApiKey => {
                    let k = resolve_gemini_api_key(&cfg.gemini_api_key);
                    if k.is_empty() {
                        return Err(AiError::MissingApiKey);
                    }
                    (false, k)
                }
                GeminiAuthMode::OAuthDesktop => {
                    let tok = cfg.gemini_oauth_access_token.trim().to_string();
                    if tok.is_empty() {
                        return Err(AiError::OAuthNotSignedIn);
                    }
                    (true, tok)
                }
            };
            let base = if cfg.gemini_base_url.trim().is_empty() {
                DEFAULT_GEMINI_BASE_URL
            } else {
                cfg.gemini_base_url.trim().trim_end_matches('/')
            };
            let model_id = model.trim().strip_prefix("models/").unwrap_or(model.trim());
            let url = format!("{base}/v1beta/models/{model_id}:generateContent");
            let contents = messages
                .iter()
                .map(|(role, text)| GeminiRoleContent {
                    role: match role {
                        ChatRole::User => "user",
                        ChatRole::Assistant => "model",
                    },
                    parts: vec![GeminiPart { text: text.as_str() }],
                })
                .collect();
            let payload = GeminiGenerateRequest {
                system_instruction: GeminiContent {
                    parts: vec![GeminiPart { text: system }],
                },
                contents,
                generation_config: GeminiGenerationConfig { temperature: 0.2 },
            };
            let rb = client.post(&url).timeout(req_timeout).json(&payload);
            let rb = if use_bearer {
                rb.bearer_auth(&credential)
            } else {
                rb.header("x-goog-api-key", &credential)
            };
            let resp = rb.send().await.map_err(|e| AiError::Offline {
                url: base.to_string(),
                reason: e.to_string(),
            })?;
            if !resp.status().is_success() {
                let status = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                return Err(AiError::ApiError { status, body });
            }
            let gen_resp: GeminiGenerateResponse = resp.json().await?;
            let text = gen_resp
                .candidates
                .into_iter()
                .filter_map(|c| c.content)
                .flat_map(|c| c.parts)
                .filter_map(|p| p.text)
                .collect::<Vec<_>>()
                .join("\n");
            if text.trim().is_empty() {
                return Err(AiError::EmptyResponse);
            }
            Ok(text)
        }
        AiProviderKind::OpenAiCompatible => {
            let base = if cfg.openai_base_url.trim().is_empty() {
                DEFAULT_OPENAI_BASE_URL
            } else {
                cfg.openai_base_url.trim().trim_end_matches('/')
            };
            let url = format!("{base}/chat/completions");
            let mut api_msgs = vec![OpenAiMessage {
                role: "system",
                content: system,
            }];
            for (role, text) in messages {
                api_msgs.push(OpenAiMessage {
                    role: match role {
                        ChatRole::User => "user",
                        ChatRole::Assistant => "assistant",
                    },
                    content: text.as_str(),
                });
            }
            let payload = OpenAiChatRequest {
                model,
                messages: api_msgs,
                temperature: 0.2,
            };
            let mut rb = client.post(&url).timeout(req_timeout).json(&payload);
            if !cfg.openai_api_key.trim().is_empty() {
                rb = rb.bearer_auth(cfg.openai_api_key.trim());
            }
            let resp = rb.send().await.map_err(|e| AiError::Offline {
                url: base.to_string(),
                reason: e.to_string(),
            })?;
            if !resp.status().is_success() {
                let status = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                return Err(AiError::ApiError { status, body });
            }
            let chat_resp: OpenAiChatResponse = resp.json().await?;
            let text = chat_resp
                .choices
                .into_iter()
                .filter_map(|c| c.message)
                .filter_map(|m| m.content)
                .collect::<Vec<_>>()
                .join("\n");
            if text.trim().is_empty() {
                return Err(AiError::EmptyResponse);
            }
            Ok(text)
        }
    }
}

/// Sends an academic assistance request to the configured AI provider plugin.
pub async fn run_ai_assist_with_plugin(
    cfg: &AiPluginConfig,
    req: &AiRequest,
) -> Result<AiResponse, AiError> {
    if req.model.trim().is_empty() {
        return Err(AiError::NoModelSelected);
    }

    let system = build_system_prompt(req.action);
    let prompt = build_user_prompt(req);
    let raw_output = call_provider_messages(
        cfg,
        req.provider,
        &req.model,
        system,
        &[(ChatRole::User, prompt)],
    )
    .await?;

    let (proposed_text, reviewer_response) = parse_ai_output(req.action, &raw_output);
    let diff = compute_word_diff(&req.selected_text, &proposed_text);

    Ok(AiResponse {
        provider: req.provider,
        action: req.action,
        original_text: req.selected_text.clone(),
        proposed_text,
        reviewer_response,
        diff,
        file_path: req.file_path.clone(),
        start_offset: req.start_offset,
        end_offset: req.end_offset,
        model_used: req.model.clone(),
    })
}

fn build_chat_system_prompt() -> &'static str {
    "You are an expert LaTeX & academic manuscript troubleshooting assistant embedded inside a LaTeX editor.\n\
CAPABILITIES & STRICT RULES:\n\
1. Help the researcher resolve LaTeX compilation errors, warnings, missing package/font issues, BibTeX/Biber errors, equation/figure formatting, and manuscript revisions.\n\
2. Preserve existing citation keys, \\label, \\ref, \\eqref, equations, numbers, units, and scientific meaning. Never invent citations (`% TODO: add supporting citation` if needed).\n\
3. NEVER rewrite or output an entire file. Only update the exact required LaTeX lines/snippet using targeted SEARCH/REPLACE hunks inside this EXACT format (the editor will show the hunk diff and ask the user for permission before applying):\n\
===FILE_EDIT: relative/path/to/file.tex===\n\
===SUMMARY: one-line summary of the targeted fix===\n\
===SEARCH===\n\
<exact minimal 1-6 lines from the existing file to replace>\n\
===REPLACE===\n\
<exact replacement lines only>\n\
===END_FILE_EDIT===\n\
4. You may include multiple ===SEARCH=== ... ===REPLACE=== pairs inside one ===FILE_EDIT=== block (for example, adding a package in the preamble and fixing a command lower in the same file). Keep every ===SEARCH=== block exact and unique so unrelated lines stay untouched."
}

/// Extracts structural manuscript context (section headings, `\label`s, and `.bib` keys)
/// across all project files so the AI co-pilot has whole-paper awareness.
pub fn extract_paper_outline(files: &[ProjectFileContext]) -> PaperOutlineSummary {
    let sec_re = Regex::new(r"\\(?:chapter|section|subsection|subsubsection)\*?\{([^}]+)\}").unwrap();
    let lbl_re = Regex::new(r"\\label\{([^}]+)\}").unwrap();
    let bib_re = Regex::new(r"(?m)^@[a-zA-Z]+\s*\{\s*([^,\s]+)\s*,").unwrap();

    let mut sections = Vec::new();
    let mut labels = Vec::new();
    let mut citation_keys = Vec::new();

    for f in files {
        let lower = f.path.to_ascii_lowercase();
        if lower.ends_with(".bib") {
            for cap in bib_re.captures_iter(&f.content) {
                let key = cap[1].trim().to_string();
                if !citation_keys.contains(&key) {
                    citation_keys.push(key);
                }
            }
        } else if lower.ends_with(".tex") || lower.ends_with(".ltx") {
            for cap in sec_re.captures_iter(&f.content) {
                let sec = format!("{}: {}", f.path, cap[1].trim());
                if !sections.contains(&sec) {
                    sections.push(sec);
                }
            }
            for cap in lbl_re.captures_iter(&f.content) {
                let lbl = cap[1].trim().to_string();
                if !labels.contains(&lbl) {
                    labels.push(lbl);
                }
            }
        }
    }

    PaperOutlineSummary {
        sections,
        labels,
        citation_keys,
    }
}

fn build_chat_context_turn(req: &AiChatRequest, outline: &PaperOutlineSummary) -> String {
    let mut parts = Vec::new();
    if let Some(ref active) = req.active_file {
        parts.push(format!("Active editor file: {active}"));
    }
    if !outline.sections.is_empty() || !outline.labels.is_empty() || !outline.citation_keys.is_empty() {
        let mut idx_lines = Vec::new();
        if !outline.sections.is_empty() {
            idx_lines.push(format!("Sections: {}", outline.sections.join(" | ")));
        }
        if !outline.labels.is_empty() {
            idx_lines.push(format!("Available \\label keys: {}", outline.labels.join(", ")));
        }
        if !outline.citation_keys.is_empty() {
            idx_lines.push(format!("Available BibTeX keys: {}", outline.citation_keys.join(", ")));
        }
        parts.push(format!("Whole-paper structural index:\n{}", idx_lines.join("\n")));
    }
    if !req.compile_diagnostics.is_empty() {
        let mut diag_lines = Vec::new();
        for d in &req.compile_diagnostics {
            let loc = match (&d.file, d.line) {
                (Some(f), Some(l)) => format!("{f}:{l}"),
                (Some(f), None) => f.clone(),
                _ => "general".to_string(),
            };
            let hint = d
                .hint
                .as_deref()
                .map(|h| format!(" (Hint: {h})"))
                .unwrap_or_default();
            diag_lines.push(format!("- [{:?}] {loc}: {}{hint}", d.category, d.message));

            // Include numbered snippet around the failing line for surgical line-level fixes
            if let (Some(f), Some(ln)) = (&d.file, d.line) {
                if let Some(ctx) = find_context_file(&req.files_context, f) {
                    let all_lines: Vec<&str> = ctx.content.lines().collect();
                    let target_idx = (ln as usize).saturating_sub(1);
                    if target_idx < all_lines.len() {
                        let lo = target_idx.saturating_sub(5);
                        let hi = (target_idx + 6).min(all_lines.len());
                        let snippet = (lo..hi)
                            .map(|i| format!("  {:>4}: {}", i + 1, all_lines[i]))
                            .collect::<Vec<_>>()
                            .join("\n");
                        diag_lines.push(format!("  Context around {f}:{ln}:\n{snippet}"));
                    }
                }
            }
        }
        parts.push(format!("Latest build diagnostics:\n{}", diag_lines.join("\n")));
    }
    if let Some(ref tail) = req.compile_log_tail {
        if !tail.trim().is_empty() {
            parts.push(format!("Compiler log excerpt:\n{tail}"));
        }
    }
    if !req.files_context.is_empty() {
        let mut ctx_str = String::from("Project files:\n");
        for f in &req.files_context {
            ctx_str.push_str(&format!(
                "--- BEGIN FILE: {} ---\n{}\n--- END FILE: {} ---\n",
                f.path, f.content, f.path
            ));
        }
        parts.push(ctx_str);
    }
    parts.push(format!("Researcher request:\n{}", req.user_query));
    parts.join("\n\n")
}

/// Finds a unique contiguous line span in `content` matching `search` after trimming
/// leading/trailing whitespace on each line, returning the exact byte range `(start, end)`.
fn find_trimmed_line_span(content: &str, search: &str) -> Result<(usize, usize), String> {
    let search_lines: Vec<&str> = search
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if search_lines.is_empty() {
        return Err("HUNK_NOT_FOUND: Empty search lines.".to_string());
    }

    // Track exact byte offsets of each non-empty trimmed line in `content`
    let mut doc_lines: Vec<(usize, usize, &str)> = Vec::new();
    let mut offset = 0usize;
    for raw_line in content.split_inclusive('\n') {
        let len = raw_line.len();
        let trimmed = raw_line.trim();
        if !trimmed.is_empty() {
            doc_lines.push((offset, offset + len, trimmed));
        }
        offset += len;
    }
    if offset < content.len() {
        let tail = &content[offset..];
        let trimmed = tail.trim();
        if !trimmed.is_empty() {
            doc_lines.push((offset, content.len(), trimmed));
        }
    }

    let win = search_lines.len();
    if doc_lines.len() < win {
        return Err("HUNK_NOT_FOUND: Target lines were not found in file.".to_string());
    }

    let mut matches = Vec::new();
    for i in 0..=doc_lines.len() - win {
        if (0..win).all(|j| doc_lines[i + j].2 == search_lines[j]) {
            let start_byte = doc_lines[i].0;
            let end_byte = doc_lines[i + win - 1].1;
            matches.push((start_byte, end_byte));
        }
    }

    match matches.len() {
        0 => Err("HUNK_NOT_FOUND: Target lines were not found in file.".to_string()),
        1 => Ok(matches[0]),
        n => Err(format!(
            "AMBIGUOUS_HUNK: Target lines matched {n} locations in file."
        )),
    }
}

fn is_placeholder_snippet(replace: &str) -> bool {
    let lower = replace.to_ascii_lowercase();
    lower.contains("... existing")
        || lower.contains("... rest of")
        || lower.contains("unchanged code")
        || lower.contains("omitted for brevity")
}

/// Applies targeted `PatchHunk` search/replace blocks cleanly to `current_content`,
/// ensuring only the required lines are updated and every match is unambiguous.
pub fn apply_patch_hunks(current_content: &str, hunks: &[PatchHunk]) -> Result<String, String> {
    if hunks.is_empty() {
        return Err("No targeted patch hunks provided.".to_string());
    }
    let orig_lines = current_content.lines().count();
    let mut updated = current_content.to_string();
    for (idx, hunk) in hunks.iter().enumerate() {
        let norm_search = hunk.search.replace("\r\n", "\n");
        let norm_replace = hunk.replace.replace("\r\n", "\n");
        if norm_search.trim().is_empty() {
            if updated.is_empty() {
                updated = norm_replace;
                continue;
            }
            return Err(format!("Hunk #{} has an empty SEARCH block.", idx + 1));
        }

        let search_lines = norm_search.lines().count();
        let replace_lines = norm_replace.lines().count();
        if search_lines > 3 && is_placeholder_snippet(&norm_replace) {
            return Err(format!(
                "DATA_LOSS_GUARD: Hunk #{} contains placeholder omission text instead of exact LaTeX lines.",
                idx + 1
            ));
        }
        if orig_lines > 6 && search_lines * 2 > orig_lines && replace_lines * 2 < search_lines {
            return Err(format!(
                "DATA_LOSS_GUARD: Hunk #{} targets {search_lines} of {orig_lines} lines and shrinks to {replace_lines} lines.",
                idx + 1
            ));
        }

        let match_count = updated.matches(&norm_search).count();
        if match_count == 1 {
            updated = updated.replacen(&norm_search, &norm_replace, 1);
            continue;
        }
        if match_count > 1 {
            return Err(format!(
                "AMBIGUOUS_HUNK: Target snippet for hunk #{} matched {match_count} locations; cannot safely auto-patch without more context.",
                idx + 1
            ));
        }

        // Exact match failed (e.g. indentation/trailing newline difference) -> try unique trimmed-line span
        let (start_b, end_b) = find_trimmed_line_span(&updated, &norm_search)?;
        let replacement_with_nl = if updated[start_b..end_b].ends_with('\n') && !norm_replace.ends_with('\n') {
            format!("{norm_replace}\n")
        } else {
            norm_replace
        };
        updated = format!(
            "{}{}{}",
            &updated[..start_b],
            replacement_with_nl,
            &updated[end_b..]
        );
    }

    let new_lines = updated.lines().count();
    if orig_lines > 6 && new_lines * 2 < orig_lines {
        return Err(format!(
            "DATA_LOSS_GUARD: Patch would reduce file from {orig_lines} lines to {new_lines} lines; blocked to protect your manuscript."
        ));
    }

    Ok(updated)
}

fn parse_search_replace_hunks(body_content: &str) -> Vec<PatchHunk> {
    let mut hunks = Vec::new();
    let mut pos = 0;
    while let Some(s_rel) = body_content[pos..].find("===SEARCH===") {
        let s_start = pos + s_rel + "===SEARCH===".len();
        let Some(r_rel) = body_content[s_start..].find("===REPLACE===") else {
            break;
        };
        let r_start = s_start + r_rel + "===REPLACE===".len();
        let next_s_rel = body_content[r_start..].find("===SEARCH===");
        let r_end = match next_s_rel {
            Some(off) => r_start + off,
            None => body_content.len(),
        };

        let search = strip_markdown_fences(&body_content[s_start..s_start + r_rel]);
        let replace = strip_markdown_fences(&body_content[r_start..r_end]);
        hunks.push(PatchHunk { search, replace });
        pos = r_end;
    }
    hunks
}

fn normalize_ctx_path(raw: &str) -> String {
    raw.trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim_matches('`')
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_string()
}

fn find_context_file<'a>(
    files_context: &'a [ProjectFileContext],
    file_path: &str,
) -> Option<&'a ProjectFileContext> {
    let norm = normalize_ctx_path(file_path);
    if let Some(exact) = files_context
        .iter()
        .find(|f| normalize_ctx_path(&f.path) == norm)
    {
        return Some(exact);
    }
    // Fallback: unique basename match if model omitted directory prefix
    let base = norm.rsplit('/').next().unwrap_or(&norm);
    let matches: Vec<&ProjectFileContext> = files_context
        .iter()
        .filter(|f| normalize_ctx_path(&f.path).rsplit('/').next() == Some(base))
        .collect();
    if matches.len() == 1 {
        Some(matches[0])
    } else {
        None
    }
}

fn build_hunks_diff(hunks: &[PatchHunk]) -> Vec<DiffSegment> {
    let mut out = Vec::new();
    for (idx, h) in hunks.iter().enumerate() {
        if idx > 0 {
            out.push(DiffSegment {
                kind: DiffKind::Equal,
                text: "\n---\n".to_string(),
            });
        }
        let s = if h.search.ends_with('\n') || h.search.is_empty() {
            h.search.clone()
        } else {
            format!("{}\n", h.search)
        };
        let r = if h.replace.ends_with('\n') || h.replace.is_empty() {
            h.replace.clone()
        } else {
            format!("{}\n", h.replace)
        };
        out.extend(compute_line_diff(&s, &r));
    }
    out
}

/// Extracts structured `===FILE_EDIT: path===` proposals from an AI chat reply and returns
/// `(clean_reply_prose, proposed_edits)` using targeted line-level hunks.
pub fn parse_chat_file_edits(
    raw_output: &str,
    files_context: &[ProjectFileContext],
) -> (String, Vec<ProposedFileEdit>) {
    let mut clean_reply = String::new();
    let mut edits = Vec::new();
    let mut cursor = 0;

    while let Some(start_rel) = raw_output[cursor..].find("===FILE_EDIT:") {
        let start = cursor + start_rel;
        clean_reply.push_str(&raw_output[cursor..start]);

        let after_marker = &raw_output[start + "===FILE_EDIT:".len()..];
        let Some(header_end_rel) = after_marker.find("===") else {
            clean_reply.push_str(&raw_output[start..]);
            cursor = raw_output.len();
            break;
        };
        let file_path = after_marker[..header_end_rel].trim().to_string();
        let body_start = start + "===FILE_EDIT:".len() + header_end_rel + "===".len();

        let Some(end_rel) = raw_output[body_start..].find("===END_FILE_EDIT===") else {
            clean_reply.push_str(&raw_output[start..]);
            cursor = raw_output.len();
            break;
        };
        let body = raw_output[body_start..body_start + end_rel].trim();
        cursor = body_start + end_rel + "===END_FILE_EDIT===".len();

        let (summary, body_content) = if let Some(sum_idx) = body.find("===SUMMARY:") {
            let after_sum = &body[sum_idx + "===SUMMARY:".len()..];
            if let Some(sum_end) = after_sum.find("===") {
                let sum_text = after_sum[..sum_end].trim().to_string();
                let rest = after_sum[sum_end + "===".len()..].trim();
                (sum_text, rest)
            } else {
                ("Proposed LaTeX line fix".to_string(), body)
            }
        } else {
            ("Proposed LaTeX line fix".to_string(), body)
        };

        let matched_ctx = find_context_file(files_context, &file_path);
        let resolved_path = matched_ctx
            .map(|f| normalize_ctx_path(&f.path))
            .unwrap_or_else(|| normalize_ctx_path(&file_path));
        let orig = matched_ctx.map(|f| f.content.clone()).unwrap_or_default();

        let mut hunks = parse_search_replace_hunks(body_content);
        let proposed_content = if !hunks.is_empty() {
            match apply_patch_hunks(&orig, &hunks) {
                Ok(patched) => patched,
                Err(err) => {
                    clean_reply.push_str(&format!(
                        "\n\n[Could not build safe targeted patch for `{resolved_path}`: {err}]\n"
                    ));
                    continue;
                }
            }
        } else {
            let cleaned_full = strip_markdown_fences(body_content);
            if !orig.is_empty() {
                // Strictly require explicit ===SEARCH=== / ===REPLACE=== hunks for existing files
                // so a partial suggestion can never overwrite an entire .tex file.
                clean_reply.push_str(&format!(
                    "\n\n[Skipped auto-patch for `{resolved_path}` because the AI omitted ===SEARCH===/===REPLACE===. Suggested code:\n```latex\n{cleaned_full}\n```]\n"
                ));
                continue;
            }
            hunks = vec![PatchHunk {
                search: String::new(),
                replace: cleaned_full.clone(),
            }];
            cleaned_full
        };

        let diff = if !hunks.is_empty() {
            build_hunks_diff(&hunks)
        } else {
            compute_line_diff(&orig, &proposed_content)
        };

        edits.push(ProposedFileEdit {
            file_path: resolved_path,
            summary,
            original_snapshot: orig,
            proposed_content,
            hunks,
            diff,
        });
    }

    if cursor < raw_output.len() {
        clean_reply.push_str(&raw_output[cursor..]);
    }

    let reply = clean_reply.trim().to_string();
    let final_reply = if reply.is_empty() && !edits.is_empty() {
        "I prepared a targeted LaTeX edit below. Review the changed lines and approve to apply and rebuild."
            .to_string()
    } else {
        reply
    };

    (final_reply, edits)
}

/// Runs an interactive LaTeX troubleshooting/authoring chat turn with the active AI plugin.
pub async fn run_ai_chat_with_plugin(
    cfg: &AiPluginConfig,
    req: &AiChatRequest,
) -> Result<AiChatResponse, AiError> {
    if req.model.trim().is_empty() {
        return Err(AiError::NoModelSelected);
    }

    let outline = req
        .paper_outline
        .clone()
        .unwrap_or_else(|| extract_paper_outline(&req.files_context));
    let context_summary = format!(
        "{} files · {} BibTeX keys · {} labels",
        req.files_context.len(),
        outline.citation_keys.len(),
        outline.labels.len()
    );

    let system = build_chat_system_prompt();
    let mut messages: Vec<(ChatRole, String)> = req
        .history
        .iter()
        .map(|t| (t.role, t.content.clone()))
        .collect();
    messages.push((ChatRole::User, build_chat_context_turn(req, &outline)));

    let raw_output =
        call_provider_messages(cfg, req.provider, &req.model, system, &messages).await?;
    let (reply, proposed_edits) = parse_chat_file_edits(&raw_output, &req.files_context);

    Ok(AiChatResponse {
        reply,
        proposed_edits,
        context_summary,
        provider: req.provider,
        model_used: req.model.clone(),
    })
}

/// Sends an academic assistance request to the local Ollama instance.
pub async fn run_ai_assist(base_url: &str, req: &AiRequest) -> Result<AiResponse, AiError> {
    let cfg = AiPluginConfig {
        ollama_url: base_url.to_string(),
        ..Default::default()
    };
    run_ai_assist_with_plugin(&cfg, req).await
}

/// Safely applies an accepted edit ONLY if the target selection range still matches
/// the original snapshot captured before AI processing.
pub fn apply_edit_if_selection_unchanged(
    current_document: &str,
    start_char_offset: usize,
    end_char_offset: usize,
    expected_original: &str,
    replacement: &str,
) -> Result<String, AiError> {
    let chars: Vec<char> = current_document.chars().collect();
    if start_char_offset > end_char_offset || end_char_offset > chars.len() {
        return Err(AiError::SelectionChanged);
    }
    let current_slice: String = chars[start_char_offset..end_char_offset].iter().collect();
    if current_slice != expected_original {
        return Err(AiError::SelectionChanged);
    }

    let prefix: String = chars[..start_char_offset].iter().collect();
    let suffix: String = chars[end_char_offset..].iter().collect();
    Ok(format!("{prefix}{replacement}{suffix}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_diff_and_selection_guard_work() {
        let orig = "The solver converges quickly \\cite{knuth1984texbook} with error 0.03.";
        let prop = "The solver converges rapidly \\cite{knuth1984texbook} with error 0.03.";
        let diff = compute_word_diff(orig, prop);
        assert!(diff.iter().any(|s| s.kind == DiffKind::Delete && s.text.contains("quickly")));
        assert!(diff.iter().any(|s| s.kind == DiffKind::Insert && s.text.contains("rapidly")));

        let doc = format!("Intro.\n{orig}\nConclusion.");
        let start = "Intro.\n".chars().count();
        let end = start + orig.chars().count();

        // Unchanged -> applies cleanly
        let updated = apply_edit_if_selection_unchanged(&doc, start, end, orig, prop).unwrap();
        assert!(updated.contains("converges rapidly"));

        // Modified while AI worked -> rejected cleanly for user review
        let modified_doc = doc.replace("0.03", "0.05");
        let err = apply_edit_if_selection_unchanged(&modified_doc, start, end, orig, prop);
        assert!(matches!(err, Err(AiError::SelectionChanged)));
    }

    #[test]
    fn reviewer_revision_parser_splits_edit_and_response() {
        let raw = "```latex\n===PROPOSED_EDIT===\nUpdated text \\eqref{eq:1}.\n===REVIEWER_RESPONSE===\nWe thank the reviewer and updated Equation 1.\n```";
        let (edit, resp) = parse_ai_output(AiActionKind::ReviewerRevision, raw);
        assert_eq!(edit, "Updated text \\eqref{eq:1}.");
        assert_eq!(
            resp.as_deref(),
            Some("We thank the reviewer and updated Equation 1.")
        );
    }

    #[tokio::test]
    async fn gemini_plugin_reports_missing_key_cleanly() {
        let st = check_gemini_status(DEFAULT_GEMINI_BASE_URL, "").await;
        // Only assert disconnected when GEMINI_API_KEY is not set in test env
        if std::env::var("GEMINI_API_KEY").unwrap_or_default().trim().is_empty() {
            assert!(!st.connected);
            assert!(st.error.is_some());
            assert!(!st.models.is_empty());
        }
    }

    #[test]
    fn pkce_pair_generates_valid_s256_challenge() {
        let (verifier, challenge) = generate_pkce_pair().unwrap();
        assert!(verifier.len() >= 43);
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        assert_eq!(challenge, expected);
    }

    #[test]
    fn chat_file_edit_parser_extracts_full_and_search_replace_blocks() {
        let ctx = vec![ProjectFileContext {
            path: "sections/intro.tex".to_string(),
            content: "\\section{Intro}\nBad \\badmacro here.\n".to_string(),
        }];
        let raw = "The macro \\badmacro is undefined.\n\n\
===FILE_EDIT: sections/intro.tex===\n\
===SUMMARY: Replace undefined \\badmacro with valid text===\n\
===SEARCH===\nBad \\badmacro here.\n===REPLACE===\nClean text here.\n\
===END_FILE_EDIT===";
        let (reply, edits) = parse_chat_file_edits(raw, &ctx);
        assert!(reply.contains("undefined"));
        assert!(!reply.contains("===FILE_EDIT"));
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].file_path, "sections/intro.tex");
        assert_eq!(edits[0].hunks.len(), 1);
        assert!(edits[0].proposed_content.contains("Clean text here."));
        assert!(edits[0].diff.iter().any(|d| d.kind == DiffKind::Insert));
    }

    #[test]
    fn targeted_patch_hunks_preserve_unrelated_lines_and_reject_ambiguous_matches() {
        let doc = "\\documentclass{article}\n\\begin{document}\nParagraph A.\n\\badcmd\nParagraph B.\n\\end{document}\n";
        let hunks = vec![
            PatchHunk {
                search: "\\documentclass{article}".to_string(),
                replace: "\\documentclass{article}\n\\usepackage{amsmath}".to_string(),
            },
            PatchHunk {
                search: "\\badcmd".to_string(),
                replace: "\\goodcmd".to_string(),
            },
        ];

        // Even if Paragraph A was concurrently edited by user, targeted hunks apply cleanly
        let user_edited = doc.replace("Paragraph A.", "Paragraph A (edited by author).");
        let patched = apply_patch_hunks(&user_edited, &hunks).unwrap();
        assert!(patched.contains("\\usepackage{amsmath}"));
        assert!(patched.contains("\\goodcmd"));
        assert!(patched.contains("Paragraph A (edited by author)."));

        // Ambiguous match must be rejected
        let dup_doc = "foo\nfoo\n";
        let dup_err = apply_patch_hunks(
            dup_doc,
            &[PatchHunk {
                search: "foo".to_string(),
                replace: "bar".to_string(),
            }],
        );
        assert!(dup_err.unwrap_err().contains("AMBIGUOUS_HUNK"));
    }

    #[test]
    fn refuses_snippet_overwrite_without_search_and_supports_trimmed_line_hunks() {
        let full_doc = "\\documentclass{article}\n\\begin{document}\n  \\badmacro{x}\n\\section{Results}\nData.\n\\end{document}\n";
        let ctx = vec![ProjectFileContext {
            path: "main.tex".to_string(),
            content: full_doc.to_string(),
        }];

        // Case 1: Model forgets ===SEARCH=== and outputs only a 1-line snippet -> must NOT replace full file!
        let snippet_only = "===FILE_EDIT: main.tex===\n===SUMMARY: Fix===\n\\goodmacro{x}\n===END_FILE_EDIT===";
        let (reply1, edits1) = parse_chat_file_edits(snippet_only, &ctx);
        assert!(edits1.is_empty());
        assert!(reply1.contains("omitted ===SEARCH==="));

        // Case 2: Model uses ./main.tex and slightly different indentation in ===SEARCH=== -> matches uniquely & preserves rest!
        let hunk_reply = "===FILE_EDIT: ./main.tex===\n===SUMMARY: Fix macro===\n===SEARCH===\n\\badmacro{x}\n===REPLACE===\n  \\goodmacro{x}\n===END_FILE_EDIT===";
        let (_, edits2) = parse_chat_file_edits(hunk_reply, &ctx);
        assert_eq!(edits2.len(), 1);
        assert_eq!(edits2[0].file_path, "main.tex");
        assert!(edits2[0].proposed_content.contains("\\documentclass{article}"));
        assert!(edits2[0].proposed_content.contains("\\goodmacro{x}"));
        assert!(edits2[0].proposed_content.contains("\\section{Results}"));

        // Case 3: Data-loss guard blocks destructive hunk wiping >50% of lines or using placeholders
        let big_doc = (1..=20)
            .map(|i| format!("Line {i} of manuscript."))
            .collect::<Vec<_>>()
            .join("\n");
        let destructive = apply_patch_hunks(
            &big_doc,
            &[PatchHunk {
                search: big_doc.clone(),
                replace: "Only 2 lines.\nData gone.".to_string(),
            }],
        );
        assert!(destructive.unwrap_err().contains("DATA_LOSS_GUARD"));

        let placeholder = apply_patch_hunks(
            &big_doc,
            &[PatchHunk {
                search: "Line 1 of manuscript.\nLine 2 of manuscript.\nLine 3 of manuscript.\nLine 4 of manuscript.".to_string(),
                replace: "Line 1 fixed.\n% ... existing code ...".to_string(),
            }],
        );
        assert!(placeholder.unwrap_err().contains("DATA_LOSS_GUARD"));
    }

    #[test]
    fn paper_outline_extracts_sections_labels_and_bibtex_keys() {
        let files = vec![
            ProjectFileContext {
                path: "sections/methods.tex".to_string(),
                content: "\\section{Methods}\n\\label{sec:methods}\n\\begin{equation}\\label{eq:one} a=b\\end{equation}".to_string(),
            },
            ProjectFileContext {
                path: "bibliography/references.bib".to_string(),
                content: "@book{knuth1984texbook,\n  title={The TeXbook}\n}\n@article{einstein1905,\n  year={1905}\n}".to_string(),
            },
        ];
        let outline = extract_paper_outline(&files);
        assert_eq!(outline.sections, vec!["sections/methods.tex: Methods"]);
        assert_eq!(outline.labels, vec!["sec:methods", "eq:one"]);
        assert_eq!(outline.citation_keys, vec!["knuth1984texbook", "einstein1905"]);
    }
}
