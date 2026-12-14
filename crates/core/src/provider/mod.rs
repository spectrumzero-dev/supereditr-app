//! Model providers. Each one streams plain text deltas for a single system + user prompt.
//!
//! Providers are called over raw HTTP with a shared, connection-pooled client so a warmed
//! TLS/HTTP2 connection can be reused for the next request. Latency-sensitive defaults (thinking
//! off, low reasoning effort) are applied per provider and relaxed automatically when a model
//! rejects them.

mod anthropic;
mod apple;
mod cli;
mod gemini;
mod ollama;
mod openai;

pub use apple::{AppleStatus, helper_path as apple_helper_path};
pub use ollama::PullProgress;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The models Claude Code takes by name: it has no list to ask for.
const CLAUDE_CODE_MODELS: [&str; 3] = ["haiku", "sonnet", "opus"];

fn claude_code_models() -> Vec<String> {
    CLAUDE_CODE_MODELS.map(String::from).into()
}

// The authentication and option-retry error fixtures in tests/providers/http.rs are at most
// 110 bytes. Keep room for provider diagnostics and structured context before falling back to a
// short text preview. Statuses with dedicated errors need no body at all.
const HTTP_ERROR_BODY_LIMIT: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Anthropic,
    OpenAi,
    Gemini,
    Ollama,
    /// Any server that speaks the OpenAI Chat Completions API (LM Studio, OpenRouter, Groq…).
    OpenAiCompatible,
    /// Uses an installed Claude Code CLI and the subscription it is signed in with.
    ClaudeCli,
    /// Apple's on-device model (macOS 26+ with Apple Intelligence), through a bundled helper.
    AppleIntelligence,
}

impl ProviderKind {
    pub fn needs_key(self) -> bool {
        matches!(self, Self::Anthropic | Self::OpenAi | Self::Gemini)
    }

    /// Whether the offline checker goes over this AI's revision as a final pass. Apple's on-device
    /// model and local models can miss mistakes its rules catch ("should of"), and an
    /// OpenAI-compatible server may be running one. The cloud AIs catch those themselves, and read
    /// context the rules can't: a name the dictionary also lists as an acronym ("Sam", "SAM") stays
    /// a name.
    pub fn needs_final_pass(self) -> bool {
        matches!(self, Self::AppleIntelligence | Self::Ollama | Self::OpenAiCompatible)
    }

    pub fn default_base_url(self) -> &'static str {
        match self {
            Self::Anthropic => "https://api.anthropic.com",
            Self::OpenAi => "https://api.openai.com/v1",
            Self::Gemini => "https://generativelanguage.googleapis.com",
            Self::Ollama => "http://127.0.0.1:11434",
            Self::OpenAiCompatible => "http://127.0.0.1:1234/v1",
            Self::ClaudeCli => "claude",
            // Empty means "the helper bundled next to SuperEditr".
            Self::AppleIntelligence => "",
        }
    }

    /// Fast, inexpensive defaults; the UI offers every model the account can list. Claude takes
    /// Sonnet, through an API key or Claude Code alike: it proofreads casual text more reliably than
    /// Haiku, which leaves a lowercase sentence start alone.
    pub fn default_model(self) -> &'static str {
        match self {
            Self::Anthropic => "claude-sonnet-5-5",
            Self::OpenAi => "gpt-6-luna",
            Self::Gemini => "gemini-3.5-flash-lite",
            Self::Ollama => "gemma3:4b",
            Self::OpenAiCompatible => "",
            Self::ClaudeCli => "sonnet",
            Self::AppleIntelligence => "system",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Anthropic => "Claude (Anthropic API)",
            Self::OpenAi => "OpenAI",
            Self::Gemini => "Google Gemini",
            Self::Ollama => "Ollama (local)",
            Self::OpenAiCompatible => "OpenAI-compatible server",
            Self::ClaudeCli => "Claude Code subscription",
            Self::AppleIntelligence => "Apple Intelligence (on this Mac)",
        }
    }

    /// The name the command-line tools take after `--provider`, which the eval also writes into its
    /// results files.
    pub fn short_name(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAi => "openai",
            Self::Gemini => "gemini",
            Self::Ollama => "ollama",
            Self::OpenAiCompatible => "compatible",
            Self::ClaudeCli => "claude-cli",
            Self::AppleIntelligence => "apple",
        }
    }

    /// The kind a command-line tool's `--provider` names: a [`short_name`](Self::short_name), or
    /// "claude", "google" or "lmstudio".
    pub fn from_short_name(name: &str) -> Option<Self> {
        const KINDS: [ProviderKind; 7] = [
            ProviderKind::Anthropic,
            ProviderKind::OpenAi,
            ProviderKind::Gemini,
            ProviderKind::Ollama,
            ProviderKind::OpenAiCompatible,
            ProviderKind::ClaudeCli,
            ProviderKind::AppleIntelligence,
        ];
        match name {
            "claude" => Some(Self::Anthropic),
            "google" => Some(Self::Gemini),
            "lmstudio" => Some(Self::OpenAiCompatible),
            _ => KINDS.into_iter().find(|kind| kind.short_name() == name),
        }
    }

    /// The environment variables the command-line tools read this AI's API key from, in order.
    pub fn env_key_names(self) -> &'static [&'static str] {
        match self {
            Self::Anthropic => &["ANTHROPIC_API_KEY"],
            Self::OpenAi => &["OPENAI_API_KEY"],
            Self::Gemini => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
            Self::OpenAiCompatible => &["OPENAI_COMPATIBLE_API_KEY"],
            _ => &[],
        }
    }

    /// The value of the first of [`env_key_names`](Self::env_key_names) that is set and not empty.
    pub fn env_key(self) -> Option<String> {
        self.env_key_names().iter().find_map(|n| std::env::var(n).ok().filter(|v| !v.is_empty()))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ProviderProfile {
    pub id: String,
    pub kind: ProviderKind,
    pub label: String,
    pub base_url: String,
    pub model: String,
    /// Extra JSON merged into each request body, for provider options SuperEditr does not model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional, type = "unknown"))]
    pub extra_body: Option<serde_json::Value>,
    /// Loaded from the OS keychain at runtime; never written to the settings file.
    #[serde(skip)]
    pub api_key: Option<String>,
}

impl ProviderProfile {
    pub fn new(kind: ProviderKind) -> Self {
        Self {
            id: format!("{kind:?}").to_lowercase(),
            kind,
            label: kind.display_name().to_string(),
            base_url: kind.default_base_url().to_string(),
            model: kind.default_model().to_string(),
            extra_body: None,
            api_key: None,
        }
    }

    /// The services that take an API key are reached only at their own published address. Their
    /// address isn't a setting, so one found in the settings file is replaced.
    pub fn pin_official_address(&mut self) {
        if self.kind.needs_key() {
            self.base_url = self.kind.default_base_url().to_string();
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url.trim_end_matches('/'), path)
    }
}

#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub system: String,
    pub user: String,
    pub max_tokens: u32,
    /// Asks for the edited text as a structured result instead of free text. Only Apple
    /// Intelligence supports it, and only for a retry: see `Engine::run`.
    pub guided: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("Add an API key for {0} in Settings.")]
    MissingKey(&'static str),
    #[error("The provider rejected the API key. Check it in Settings.")]
    Unauthorized,
    #[error("Rate limited by the provider. Try again in a moment.")]
    RateLimited,
    #[error("Model “{0}” was not found. Pick another model in Settings.")]
    ModelNotFound(String),
    #[error("{provider} returned HTTP {status}: {message}")]
    Http { provider: &'static str, status: u16, message: String },
    #[error("The model stopped at its length limit before finishing. Select less text and try again.")]
    Truncated,
    #[error("The response ended before the model finished. Try again.")]
    Incomplete,
    #[error("The download ended before Ollama confirmed it finished. Try again.")]
    IncompletePull,
    #[error("The model declined to edit this text. Try another model.")]
    Declined,
    #[error("Couldn’t reach the provider: {0}")]
    Network(String),
    #[error("Unexpected response from the provider: {0}")]
    Protocol(String),
    #[error(transparent)]
    FrameTooLarge(#[from] crate::sse::FrameTooLarge),
    #[error("{0}")]
    Process(String),
}

impl From<reqwest::Error> for ProviderError {
    fn from(error: reqwest::Error) -> Self {
        let message = if error.is_timeout() {
            "the request timed out".to_string()
        } else if error.is_connect() {
            "connection failed".to_string()
        } else {
            error.without_url().to_string()
        };
        Self::Network(message)
    }
}

/// Shared HTTP client plus per-model knowledge learned at runtime (for example, that a model
/// rejects `reasoning_effort: "none"`).
#[derive(Clone)]
pub struct Providers {
    client: reqwest::Client,
    learned: Arc<Mutex<HashMap<String, usize>>>,
    /// The resident Apple Intelligence helper, started on first use.
    apple: Arc<tokio::sync::Mutex<Option<Arc<apple::Helper>>>>,
}

impl Default for Providers {
    fn default() -> Self {
        Self::new()
    }
}

impl Providers {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(60))
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_keepalive(Duration::from_secs(30))
            .tcp_nodelay(true)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("SuperEditr/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("HTTP client configuration is valid");
        Self { client, learned: Arc::default(), apple: Arc::default() }
    }

    /// Streams a completion, calling `on_delta` with each text fragment, and returns the full text.
    pub async fn stream(
        &self,
        profile: &ProviderProfile,
        request: &ChatRequest,
        on_delta: &mut (dyn FnMut(&str) + Send),
    ) -> Result<String, ProviderError> {
        match profile.kind {
            ProviderKind::Anthropic => anthropic::stream(self, profile, request, on_delta).await,
            ProviderKind::OpenAi | ProviderKind::OpenAiCompatible => {
                openai::stream(self, profile, request, on_delta).await
            }
            ProviderKind::Gemini => gemini::stream(self, profile, request, on_delta).await,
            ProviderKind::Ollama => ollama::stream(self, profile, request, on_delta).await,
            ProviderKind::ClaudeCli => cli::stream_claude(profile, request, on_delta).await,
            ProviderKind::AppleIntelligence => apple::stream(self, profile, request, on_delta).await,
        }
    }

    pub async fn list_models(&self, profile: &ProviderProfile) -> Result<Vec<String>, ProviderError> {
        let mut models = match profile.kind {
            ProviderKind::Anthropic => anthropic::list_models(self, profile).await?,
            ProviderKind::OpenAi | ProviderKind::OpenAiCompatible => openai::list_models(self, profile).await?,
            ProviderKind::Gemini => gemini::list_models(self, profile).await?,
            ProviderKind::Ollama => ollama::list_models(self, profile).await?,
            ProviderKind::ClaudeCli => claude_code_models(),
            ProviderKind::AppleIntelligence => apple::list_models(self, profile).await?,
        };
        models.sort();
        models.dedup();
        Ok(models)
    }

    /// Whether an AI can answer reviews: its key is present and its server lists models within a
    /// few seconds, or for the Claude CLI, the program runs signed in. `Err` says what to fix.
    pub async fn check(&self, profile: &ProviderProfile) -> Result<Vec<String>, CheckProblem> {
        if profile.kind.needs_key() && profile.api_key.as_deref().is_none_or(|k| k.trim().is_empty()) {
            return Err(CheckProblem::NeedsKey);
        }
        if profile.kind == ProviderKind::ClaudeCli {
            // `--version` works signed out too; `auth status` reports whether reviews can run.
            let program = crate::detect::claude_program(&profile.base_url);
            let program = program.as_str();
            let ran = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                crate::process::output(program, &["auth", "status"]),
            )
            .await;
            let Ok(Ok(out)) = ran else { return Err(format!("Claude Code didn’t run at {program}").into()) };
            claude_auth_status(&out.stdout, program)?;
            return Ok(claude_code_models());
        }
        match tokio::time::timeout(std::time::Duration::from_secs(8), self.list_models(profile)).await {
            Ok(Ok(models)) if models.is_empty() => Err(if profile.kind == ProviderKind::Ollama {
                CheckProblem::NoModelsDownloaded
            } else {
                "This server lists no models".into()
            }),
            Ok(Ok(models)) => Ok(models),
            Ok(Err(e)) => Err(format!("Can’t connect: {}", e.to_string().trim_end_matches('.')).into()),
            Err(_) => Err("Can’t connect: no answer in 8 seconds".into()),
        }
    }

    /// Opens (or refreshes) a pooled connection so the next real request skips DNS, TCP, and
    /// TLS setup. Errors are irrelevant here; any response means the connection is warm.
    pub async fn warm(&self, profile: &ProviderProfile) {
        match profile.kind {
            ProviderKind::ClaudeCli => return,
            ProviderKind::AppleIntelligence => return apple::warm(self, profile).await,
            _ => {}
        }
        let _ = self.client.head(profile.url("/")).timeout(Duration::from_secs(3)).send().await;
    }

    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.client
    }

    fn learned_variant(&self, key: &str) -> usize {
        self.learned.lock().map(|m| m.get(key).copied().unwrap_or(0)).unwrap_or(0)
    }

    fn learn_variant(&self, key: &str, variant: usize) {
        if let Ok(mut m) = self.learned.lock() {
            m.insert(key.to_string(), variant);
        }
    }
}

/// Converts a non-success HTTP response into a typed error.
async fn http_error(provider: &'static str, model: &str, response: reqwest::Response) -> ProviderError {
    let status = response.status().as_u16();
    match status {
        401 | 403 => ProviderError::Unauthorized,
        429 => ProviderError::RateLimited,
        404 => ProviderError::ModelNotFound(model.to_string()),
        _ => {
            let message = http_error_message(response, HTTP_ERROR_BODY_LIMIT).await;
            ProviderError::Http { provider, status, message }
        }
    }
}

async fn http_error_message(mut response: reqwest::Response, limit: usize) -> String {
    let mut prefix = Vec::new();
    while prefix.len() < limit {
        let Ok(Some(chunk)) = response.chunk().await else { break };
        let take = chunk.len().min(limit - prefix.len());
        prefix.extend_from_slice(&chunk[..take]);
    }

    // Decode only the captured bytes, with the same charset and BOM handling as reqwest.
    let mut excerpt = http::Response::new(prefix);
    let content_type = reqwest::header::CONTENT_TYPE;
    if let Some(value) = response.headers().get(&content_type) {
        excerpt.headers_mut().insert(content_type, value.clone());
    }
    drop(response);
    let body = reqwest::Response::from(excerpt).text().await.unwrap_or_default();
    serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .or_else(|| v.pointer("/error"))
                .or_else(|| v.pointer("/message"))
                .and_then(|m| m.as_str().map(str::to_string))
        })
        .unwrap_or_else(|| body.chars().take(300).collect())
}

/// True when a 400 response complains about one of the optional latency parameters, which
/// means the request should be retried with the next, more conservative variant.
fn rejects_option(error: &ProviderError, needles: &[&str]) -> bool {
    match error {
        ProviderError::Http { status: 400 | 422, message, .. } => {
            let lower = message.to_lowercase();
            needles.iter().any(|n| lower.contains(n))
        }
        _ => false,
    }
}

fn merge_extra(body: &mut serde_json::Value, extra: &Option<serde_json::Value>) {
    if let (Some(serde_json::Value::Object(extra)), serde_json::Value::Object(target)) = (extra, body) {
        for (key, value) in extra {
            target.insert(key.clone(), value.clone());
        }
    }
}

/// Picks the preferred model from an account's model list, falling back to the default.
pub fn preferred_model(kind: ProviderKind, available: &[String]) -> String {
    let preferences: &[&str] = match kind {
        ProviderKind::Anthropic => &["claude-sonnet-5-5", "claude-haiku-5-5", "claude-haiku-4-5"],
        ProviderKind::OpenAi => &["gpt-6-luna", "gpt-5-mini", "gpt-4.1-mini", "gpt-4o-mini"],
        ProviderKind::Gemini => return newest_gemini(available).unwrap_or_else(|| kind.default_model().to_string()),
        ProviderKind::Ollama => &["gemma3:4b", "qwen3:4b", "llama3.2:3b", "gemma3", "qwen3", "llama3.2", "mistral"],
        ProviderKind::ClaudeCli => &["sonnet"],
        _ => &[],
    };
    for preference in preferences {
        if let Some(found) =
            available.iter().find(|m| m.as_str() == *preference || m.starts_with(&format!("{preference}:")))
        {
            return found.clone();
        }
    }
    available.first().cloned().unwrap_or_else(|| kind.default_model().to_string())
}

/// Newest stable "flash-lite" model, else newest "flash": the fastest Gemini tiers.
fn newest_gemini(available: &[String]) -> Option<String> {
    let version = |m: &str| -> Vec<u32> {
        m.trim_start_matches("gemini-")
            .split('-')
            .next()
            .unwrap_or("")
            .split('.')
            .filter_map(|p| p.parse().ok())
            .collect()
    };
    let usable = |m: &&String| !["preview", "exp", "image", "tts", "live", "audio"].iter().any(|x| m.contains(x));
    for tier in ["-flash-lite", "-flash"] {
        if let Some(best) =
            available.iter().filter(usable).filter(|m| m.ends_with(tier)).max_by(|a, b| version(a).cmp(&version(b)))
        {
            return Some(best.clone());
        }
    }
    None
}

/// Why an AI can't answer reviews yet (`Providers::check`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckProblem {
    /// Claude Code runs but isn't signed in to a Claude account. The settings UI words this, and
    /// may offer to start the sign-in, so it has a code of its own.
    ClaudeSignIn,
    /// The AI takes an API key and none is saved.
    NeedsKey,
    /// Ollama answers but has no models downloaded.
    NoModelsDownloaded,
    /// Anything else, in words the user can act on.
    Other(String),
}

/// A problem the settings UI recognizes, to label it and maybe offer a fix, sent with its words
/// (`ProviderCheck` in the app). Serialized as its snake_case name, such as `"claude_sign_in"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum CheckCode {
    /// Claude Code isn't signed in.
    ClaudeSignIn,
    /// No API key is saved.
    NeedsKey,
    /// The server answers, but the saved model isn't one it offers.
    ChooseModel,
    /// Ollama has no models downloaded.
    NoModels,
}

impl CheckProblem {
    /// The code of a problem the settings UI recognizes.
    pub fn check_code(&self) -> Option<CheckCode> {
        match self {
            Self::ClaudeSignIn => Some(CheckCode::ClaudeSignIn),
            Self::NeedsKey => Some(CheckCode::NeedsKey),
            Self::NoModelsDownloaded => Some(CheckCode::NoModels),
            Self::Other(_) => None,
        }
    }
}

impl std::fmt::Display for CheckProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ClaudeSignIn => f.write_str("Sign in to Claude Code: run `claude` in Terminal and use /login"),
            Self::NeedsKey => f.write_str("Add an API key"),
            Self::NoModelsDownloaded => f.write_str("No models downloaded yet: download one below"),
            Self::Other(message) => f.write_str(message),
        }
    }
}

impl From<String> for CheckProblem {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl From<&str> for CheckProblem {
    fn from(message: &str) -> Self {
        Self::Other(message.into())
    }
}

/// What `claude auth status` printed (JSON with `loggedIn`): signed in, signed out, or no answer.
fn claude_auth_status(stdout: &[u8], program: &str) -> Result<(), CheckProblem> {
    let status: serde_json::Value = serde_json::from_slice(stdout).unwrap_or_default();
    match status["loggedIn"].as_bool() {
        Some(true) => Ok(()),
        Some(false) => Err(CheckProblem::ClaudeSignIn),
        None => Err(format!("Claude Code at {program} didn’t report whether it’s signed in").into()),
    }
}

/// Starts Claude Code's own sign-in to a Claude account (`auth login --claudeai`) for the program a
/// profile runs, in a console window of its own that the user sees: Claude Code opens the browser
/// for the sign-in, and the console stays for a code it may ask to have pasted back. Doesn't wait.
#[cfg(windows)]
pub fn start_claude_sign_in(saved: &str) -> std::io::Result<()> {
    let program = crate::detect::claude_program(saved);
    crate::process::spawn_in_console(&program, &["auth", "login", "--claudeai"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn http_error_message_reads_only_the_budget_across_chunks() {
        use futures_util::{StreamExt, stream};

        let chunks = stream::iter([Ok::<_, std::io::Error>(b"Caf\xc3".to_vec()), Ok(b"\xa9 au lait".to_vec())]);
        let chunks = chunks.chain(stream::once(async { panic!("read beyond the diagnostic budget") }));
        let response = reqwest::Response::from(http::Response::new(reqwest::Body::wrap_stream(chunks)));
        assert_eq!(http_error_message(response, 5).await, "Café");
    }

    #[tokio::test]
    async fn http_error_message_keeps_structured_diagnostics_and_text_charset() {
        let json = r#"{"error":{"message":"Unknown thinking level"}}"#;
        let response = http::Response::builder().status(400).body(json).unwrap().into();
        assert_eq!(http_error_message(response, json.len()).await, "Unknown thinking level");

        let response = http::Response::builder()
            .header("content-type", "text/plain; charset=iso-8859-1")
            .body(b"Caf\xe9".to_vec())
            .unwrap()
            .into();
        assert_eq!(http_error_message(response, 8).await, "Café");
    }

    #[tokio::test(start_paused = true)]
    async fn http_error_dedicated_statuses_skip_the_body() {
        for status in [401, 403, 404, 429] {
            let unread = futures_util::stream::pending::<Result<Vec<u8>, std::io::Error>>();
            let body = reqwest::Body::wrap_stream(unread);
            let response = http::Response::builder().status(status).body(body).unwrap().into();
            let error = tokio::time::timeout(Duration::from_secs(1), http_error("Server", "quill", response))
                .await
                .expect("read body for a dedicated HTTP status");
            match (status, error) {
                (401 | 403, ProviderError::Unauthorized) | (429, ProviderError::RateLimited) => {}
                (404, ProviderError::ModelNotFound(model)) => assert_eq!(model, "quill"),
                other => panic!("unexpected error mapping: {other:?}"),
            }
        }
    }

    #[test]
    fn claude_auth_status_maps_to_a_problem_the_ui_words() {
        assert_eq!(claude_auth_status(br#"{"loggedIn": true, "authMethod": "claude.ai"}"#, "claude"), Ok(()));
        let signed_out = claude_auth_status(br#"{"loggedIn": false}"#, "claude").unwrap_err();
        assert_eq!(signed_out, CheckProblem::ClaudeSignIn);
        assert_eq!(signed_out.check_code(), Some(CheckCode::ClaudeSignIn));
        let silent = claude_auth_status(b"not json", "claude").unwrap_err();
        assert_eq!(silent.check_code(), None, "no code: its words are shown as they are");
        assert!(silent.to_string().contains("didn’t report"));
        assert_eq!(CheckProblem::from("Add an API key").check_code(), None);
    }

    #[test]
    fn check_codes_are_serialized_as_their_names() {
        let names = [
            (CheckCode::ClaudeSignIn, "claude_sign_in"),
            (CheckCode::NeedsKey, "needs_key"),
            (CheckCode::ChooseModel, "choose_model"),
            (CheckCode::NoModels, "no_models"),
        ];
        for (code, name) in names {
            assert_eq!(serde_json::to_value(code).unwrap(), name);
        }
        assert_eq!(CheckProblem::NeedsKey.check_code(), Some(CheckCode::NeedsKey));
        assert_eq!(CheckProblem::NeedsKey.to_string(), "Add an API key");
        assert_eq!(CheckProblem::NoModelsDownloaded.check_code(), Some(CheckCode::NoModels));
    }

    /// A stand-in for Claude Code whose `auth status` reports signed in once `signed-in` exists in
    /// its folder, as the real one does once its sign-in finishes.
    fn fake_signing_in_claude(dir: &std::path::Path) -> std::path::PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        #[cfg(windows)]
        {
            let program = dir.join("claude.cmd");
            std::fs::write(
                &program,
                "@echo off\r\nif exist \"%~dp0signed-in\" (echo {\"loggedIn\": true}) else (echo {\"loggedIn\": false})\r\n",
            )
            .unwrap();
            program
        }
        #[cfg(unix)]
        {
            use std::io::Write;
            let program = dir.join("claude");
            let script = "#!/bin/sh\nif [ -e \"$(dirname \"$0\")/signed-in\" ]; then echo '{\"loggedIn\": true}'; else echo '{\"loggedIn\": false}'; fi\n";
            // A child process writes the script: a file this process has open for writing is also
            // open, for a moment, in a child another test's thread starts just then, and Linux
            // refuses to run a file that is open for writing ("Text file busy").
            let mut shell = std::process::Command::new("/bin/sh")
                .args(["-c", r#"cat > "$0" && chmod 755 "$0""#])
                .arg(&program)
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            shell.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
            assert!(shell.wait().unwrap().success());
            program
        }
    }

    #[cfg(any(windows, unix))]
    #[tokio::test]
    async fn a_claude_sign_in_shows_up_on_the_next_check() {
        let dir = std::env::temp_dir().join(format!("supereditr-claude-sign-in-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let program = fake_signing_in_claude(&dir);
        let mut profile = ProviderProfile::new(ProviderKind::ClaudeCli);
        profile.base_url = program.display().to_string();
        let providers = Providers::new();
        assert_eq!(providers.check(&profile).await, Err(CheckProblem::ClaudeSignIn));
        std::fs::write(dir.join("signed-in"), "").unwrap();
        assert!(providers.check(&profile).await.is_ok(), "signed in, as the settings poll would see it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn picks_newest_fast_gemini() {
        let models: Vec<String> = [
            "gemini-2.5-flash-lite",
            "gemini-3.5-flash-lite",
            "gemini-3.1-flash-lite-image",
            "gemini-3.8-flash",
            "gemini-4-argon",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(preferred_model(ProviderKind::Gemini, &models), "gemini-3.5-flash-lite");
        let flash_only: Vec<String> =
            ["gemini-3.7-flash", "gemini-3.8-flash", "gemini-3-flash-preview"].iter().map(|s| s.to_string()).collect();
        assert_eq!(preferred_model(ProviderKind::Gemini, &flash_only), "gemini-3.8-flash");
    }

    #[test]
    fn preferred_model_falls_back_in_order() {
        let models = vec!["gpt-4o".to_string(), "gpt-4o-mini".to_string()];
        assert_eq!(preferred_model(ProviderKind::OpenAi, &models), "gpt-4o-mini");
        assert_eq!(preferred_model(ProviderKind::Ollama, &["llama3.2:3b".into()]), "llama3.2:3b");
        assert_eq!(preferred_model(ProviderKind::Gemini, &[]), "gemini-3.5-flash-lite");
        let claude_code = claude_code_models();
        assert_eq!(preferred_model(ProviderKind::ClaudeCli, &claude_code), "sonnet");
        assert_eq!(ProviderKind::ClaudeCli.default_model(), "sonnet");
        let api = ["claude-haiku-5-5".to_string(), "claude-sonnet-5-5".to_string()];
        assert_eq!(preferred_model(ProviderKind::Anthropic, &api), "claude-sonnet-5-5");
        assert_eq!(preferred_model(ProviderKind::Anthropic, &["claude-haiku-5-5".into()]), "claude-haiku-5-5");
    }

    #[test]
    fn short_names_round_trip() {
        let names = [
            (ProviderKind::Anthropic, "anthropic"),
            (ProviderKind::OpenAi, "openai"),
            (ProviderKind::Gemini, "gemini"),
            (ProviderKind::Ollama, "ollama"),
            (ProviderKind::OpenAiCompatible, "compatible"),
            (ProviderKind::ClaudeCli, "claude-cli"),
            (ProviderKind::AppleIntelligence, "apple"),
        ];
        for (kind, name) in names {
            assert_eq!(kind.short_name(), name);
            assert_eq!(ProviderKind::from_short_name(name), Some(kind));
        }
        assert_eq!(ProviderKind::from_short_name("claude"), Some(ProviderKind::Anthropic));
        assert_eq!(ProviderKind::from_short_name("google"), Some(ProviderKind::Gemini));
        assert_eq!(ProviderKind::from_short_name("lmstudio"), Some(ProviderKind::OpenAiCompatible));
        assert_eq!(ProviderKind::from_short_name("quillpoint"), None);
        assert_eq!(ProviderKind::Gemini.env_key_names(), ["GEMINI_API_KEY", "GOOGLE_API_KEY"]);
        assert!(ProviderKind::Ollama.env_key_names().is_empty());
    }

    #[test]
    fn profile_never_serializes_key() {
        let mut profile = ProviderProfile::new(ProviderKind::Anthropic);
        profile.api_key = Some("secret".into());
        let json = serde_json::to_string(&profile).unwrap();
        assert!(!json.contains("secret"));
    }
}
